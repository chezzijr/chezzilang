//! An inline-int key found in a map or a set, and the length of a list, by plain loads (`feature = "jit"`).
//! A child of `jit.rs`: it lowers ops on [`Lower`].
//!
//! The search is `Table::candidates` (`vm/map_data.rs`) for one key: the hash of an int
//! (`Vm::scalar_hash`), the first slot and tag (`map_data::place`), then a linear probe. It gives up, and
//! the helper answers, for any other key, a key that is not there, and an entry with the same hash and
//! another key word. So a new key, a growth and a fault keep one implementation, and no `eq` can run here.
//! No address outlives its op (see `vm/jit_access.rs`).

use super::*;
use crate::base::builtin_method::{ListMethod, MapMethod, SetMethod};
use crate::base::method_table::{MethodEntry, MethodId, MethodRow, NativeArm};
use crate::base::op::{Origin, VID_SOME};
use crate::vm::items::Items;
use crate::vm::jit_layout::TableLayout;
use crate::vm::map_data::{IndexSlot, POS_BITS, POS_MASK, SPREAD, TAG_BITS};
use crate::vm::rvec::RVec;
use cranelift_codegen::ir::Value as Word;

/// A call of a builtin method that plain loads answer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lookup {
    /// A search of a map or a set.
    Contains,
    /// A search of a map.
    Get,
    /// The length of a list.
    Len,
}

/// What `method` with `argc` arguments is, when the receiver is a builtin collection.
pub(super) fn lookup_of(program: &Program, method: MethodId, argc: usize) -> Option<Lookup> {
    let on = |row| program.methods.fixed(row, method);
    if DIRECT && argc == 0 {
        let len = MethodEntry::Native(NativeArm::List(ListMethod::Len));
        return (on(MethodRow::List) == len).then_some(Lookup::Len);
    }
    if !DIRECT || argc != 1 {
        return None;
    }
    if on(MethodRow::Map) == MethodEntry::Native(NativeArm::Map(MapMethod::Get)) {
        return Some(Lookup::Get);
    }
    let map = NativeArm::Map(MapMethod::Contains);
    let set = NativeArm::Set(SetMethod::Contains);
    (on(MethodRow::Map) == MethodEntry::Native(map)
        && on(MethodRow::Set) == MethodEntry::Native(set))
    .then_some(Lookup::Contains)
}

/// Whether `op` is a call of `len`, which loads the length when the receiver is a list. The run goes on after
/// it, also when a user type has a `len`: a list in the same program keeps its plain load.
pub(super) fn is_len(program: &Program, op: &Op) -> bool {
    let Op::CallMethod { method, argc, .. } = op else {
        return false;
    };
    lookup_of(program, *method, *argc) == Some(Lookup::Len)
}

impl Lower<'_, '_> {
    /// The entry of the inline int `key` in the table at `addr`: its address and its last word (a map's
    /// value). `absent` when no entry has the key, `slow` when the search gives up.
    pub(super) fn find_int(
        &mut self,
        addr: Word,
        t: &TableLayout,
        key: Word,
        absent: Block,
        slow: Block,
    ) -> (Word, Word) {
        let (n, not_int) = self.int_operand(key);
        if let Some(not_int) = not_int {
            self.slow_if(not_int, slow);
        }
        let float = self.bcx.ins().fcvt_from_sint(types::F64, n);
        let hash = (self.bcx.ins()).bitcast(types::I64, MemFlagsData::new(), float);
        // The entries first, as `Table::candidates` reads them.
        let (entries, len) = self.block_and_len((addr, t.entries), slow);
        let (index, cap) = self.block_and_len((addr, t.index), slow);
        // `map_data::place`: `cap` is a power of two, and a shift takes its count mod 64.
        let spread = self.bcx.ins().iconst(types::I64, SPREAD as i64);
        let x = self.bcx.ins().imul(hash, spread);
        let bits = self.bcx.ins().ctz(cap);
        let back = self.bcx.ins().ineg(bits);
        let first = self.bcx.ins().ushr(x, back);
        let tag = self.bcx.ins().ishl(x, bits);
        let tag = self.bcx.ins().ushr_imm_u(tag, i64::from(64 - TAG_BITS));

        let probe = self.bcx.create_block();
        let i = self.bcx.append_block_param(probe, types::I64);
        // At most one turn of a racy table.
        let left = self.bcx.append_block_param(probe, types::I64);
        let next = self.cold_block();
        self.bcx.ins().jump(probe, &[barg(first), barg(cap)]);

        self.bcx.switch_to_block(next);
        let left_now = self.bcx.ins().iadd_imm_s(left, -1);
        let full = self.bcx.ins().icmp_imm_s(IntCC::Equal, left_now, 0);
        self.slow_if(full, slow);
        let mask = self.bcx.ins().iadd_imm_s(cap, -1);
        let after = self.bcx.ins().iadd_imm_s(i, 1);
        let after = self.bcx.ins().band(after, mask);
        self.bcx.ins().jump(probe, &[barg(after), barg(left_now)]);

        self.bcx.switch_to_block(probe);
        let at = self.bcx.ins().ishl_imm_u(i, 3);
        let at = self.bcx.ins().iadd(index, at);
        let slot = self.load(types::I64, (at, RVec::<IndexSlot>::DATA as i32));
        let empty = self.bcx.ins().icmp_imm_s(IntCC::Equal, slot, 0);
        self.slow_if(empty, absent);
        let got = self.bcx.ins().ushr_imm_u(slot, i64::from(POS_BITS));
        let other = self.bcx.ins().icmp(IntCC::NotEqual, got, tag);
        self.slow_if(other, next);
        let pos = self.bcx.ins().band_imm_s(slot, POS_MASK as i64);
        let pos = self.bcx.ins().iadd_imm_s(pos, -1);
        // A racing cleanup can swap in a shorter block between the two loads.
        let past = IntCC::UnsignedGreaterThanOrEqual;
        let past = self.bcx.ins().icmp(past, pos, len);
        self.slow_if(past, next);
        let at = self.bcx.ins().imul_imm_s(pos, i64::from(t.stride));
        let entry = self.bcx.ins().iadd(entries, at);
        let stored = self.load(types::I64, (entry, t.hash));
        let other = self.bcx.ins().icmp(IntCC::NotEqual, stored, hash);
        self.slow_if(other, next);
        // Two big ints can share a hash, so another key word asks the helper. The last word is read
        // before the mark, as `Numbered`'s load does.
        let stored = self.load(types::I64, (entry, t.key));
        let other = self.bcx.ins().icmp(IntCC::NotEqual, stored, key);
        self.slow_if(other, slow);
        let last = self.load(types::I64, (entry, t.last));
        let num = self.load(types::I64, (entry, t.num));
        let removed = self.bcx.ins().icmp_imm_s(IntCC::SignedLessThan, num, 0);
        self.slow_if(removed, slow);
        (entry, last)
    }

    /// Go on in a new block when `tag` is not `want`: gives that block, with the builder in the block of
    /// an object of kind `want`.
    pub(super) fn split_kind(&mut self, tag: Word, want: u8) -> Block {
        let (hit, other) = (self.bcx.create_block(), self.bcx.create_block());
        let same = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, tag, i64::from(want));
        self.bcx.ins().brif(same, hit, &[], other, &[]);
        self.bcx.switch_to_block(hit);
        other
    }

    /// Search `table` for `key`: a hit jumps to `done` with `True`. The builder is left in the block of a
    /// value that is neither a map nor a set, which goes to `slow`.
    fn contains_arms(&mut self, table: Word, key: Word, done: Block, slow: Block) {
        let (addr, tag) = self.any_object(table, slow);
        let layout = self.layout;
        for t in [&layout.map, &layout.set] {
            let other = self.split_kind(tag, t.tag);
            self.find_int(addr, t, key, slow, slow);
            let yes = self
                .bcx
                .ins()
                .iconst(types::I64, Value::bool(true).to_bits() as i64);
            let base = barg(self.slot_base);
            self.bcx.ins().jump(done, &[barg(yes), base]);
            self.bcx.switch_to_block(other);
        }
        self.bcx.ins().jump(slow, &[]);
    }

    /// `x in c`.
    pub(super) fn lower_contains(&mut self, ip: usize, span: crate::lexer::Span) {
        let container = self.pop();
        let needle = self.pop();
        let done = self.value_and_base_block();
        if DIRECT {
            let slow = self.cold_block();
            self.contains_arms(container, needle, done, slow);
            self.bcx.switch_to_block(slow);
        }
        let out = self.out_slot();
        let operands = [needle, container];
        self.call_index(self.helpers.contains, &operands, Some(out), ip, span);
        let word = self.load(types::I64, (out, 0));
        self.finish_value(word, done);
    }

    /// The length of the list `recv`, or `slow` for any other value.
    fn list_len(&mut self, recv: Word, slow: Block) -> Word {
        let addr = self.object(recv, self.layout.list_tag, slow);
        let (packed, done) = (self.cold_block(), self.bcx.create_block());
        self.bcx.append_block_param(done, types::I64);
        let (block, len) = self.list_block(addr);
        let none = self.bcx.ins().icmp_imm_s(IntCC::Equal, len, 0);
        self.slow_if(none, packed);
        self.bcx.ins().jump(done, &[barg(len)]);
        // A packed list keeps its count in the word after the header (`vm/items.rs`). A word block has its
        // first slot there, and the block of an empty list a spare word, so the load is in bounds.
        self.bcx.switch_to_block(packed);
        let layout = self.list_layout(block);
        let words = i64::from(Items::WORDS);
        let words = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, layout, words);
        let count = self.load(types::I64, (block, Items::COUNT as i32));
        let count = self.bcx.ins().select(words, len, count);
        self.bcx.ins().jump(done, &[barg(count)]);
        self.bcx.switch_to_block(done);
        let len = self.bcx.block_params(done)[0];
        encode_int(self.bcx, len)
    }

    /// `m.get(k)`, `m.contains(k)`, `s.contains(x)`, `xs.len()`: plain loads, and a call of the method's
    /// helper for any other receiver or key. `false`, with nothing done, for every other method.
    pub(super) fn lower_lookup_method(
        &mut self,
        method: MethodId,
        argc: usize,
        ic: u32,
        ip: usize,
        span: crate::lexer::Span,
    ) -> bool {
        let Some(lookup) = lookup_of(self.program, method, argc) else {
            return false;
        };
        let operands = self.pop_words(argc + 1);
        let recv = operands[0];
        if self.makes_virtual() {
            self.lower_virtual_get((recv, operands[1]), (method, ic), ip, span);
            return true;
        }
        let done = self.value_and_base_block();
        let slow = self.cold_block();
        match lookup {
            Lookup::Contains => self.contains_arms(recv, operands[1], done, slow),
            Lookup::Get => {
                let layout = self.layout;
                let addr = self.object(recv, layout.map.tag, slow);
                let (_, value) = self.find_int(addr, &layout.map, operands[1], slow, slow);
                self.vst.push(value);
                self.lower_new_enum(("Some", VID_SOME), 1, Origin::None, ip, span);
                let some = self.pop();
                let base = barg(self.slot_base);
                self.bcx.ins().jump(done, &[barg(some), base]);
            }
            Lookup::Len => {
                let len = self.list_len(recv, slow);
                let base = barg(self.slot_base);
                self.bcx.ins().jump(done, &[barg(len), base]);
            }
        }
        self.bcx.switch_to_block(slow);
        if self.inline.is_some() {
            // Of these calls, an inlined body has `len` only (`body_effect`).
            let id = self.bcx.ins().iconst(types::I64, i64::from(method.0));
            let word = self.call_out(self.helpers.body_len, &[recv, id], ip);
            self.slot_base = self.derive_slot_base();
            self.finish_value(word, done);
            return true;
        }
        let below = mem::take(&mut self.vst);
        for &word in below.iter().chain(&operands) {
            self.push_word(word);
        }
        let word = self.call_method(method, argc, None, ic, ip, span);
        self.take_back(below);
        self.finish_value(word, done);
        // After a `get` that is read at once ([`read_at_once`]) and a `len` the block goes on.
        self.rejoin(ip, None);
        true
    }
}
