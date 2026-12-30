//! Struct fields, list items, lengths, module globals and enum payloads read and written by plain loads and
//! stores
//! (`feature = "jit"`). A child of `jit.rs`: it lowers ops on [`Lower`].
//!
//! Each access tests the object's kind, then the struct type or the list bounds. A failed test calls the
//! helper, which runs the interpreter's one implementation, so each fault has one source. No address
//! outlives its op: a list can grow, and the collector can run, at any later safepoint.
//!
//! A `Value` slot is loaded with Acquire and stored with Release (`vm/rvec.rs`). On x86-64 a plain move is
//! both. Another target keeps the helpers, and the interpreter's `match` ([`DIRECT`]): Cranelift has no
//! Release store.

use super::*;
use crate::base::op::TID_NONE;
use crate::vm::field_index::arm_matches;
use crate::vm::heap::{Fields, ITER_DONE};
use crate::vm::heap_slab::{SEG_MIN, SEG_OF_CLZ, Segment, Slot};
use crate::vm::items::Items;
use crate::vm::module_data::ModuleData;
use crate::vm::ref_table::RefTable;
use crate::vm::rvec::RVec;
use cranelift_codegen::ir::Value as Word;
use std::mem::offset_of;
use std::sync::atomic::AtomicU32;

pub(in crate::vm) const DIRECT: bool = cfg!(target_arch = "x86_64");

/// The struct types one field access tests before it calls the helper.
const FIELD_WAYS: usize = METHOD_WAYS;

/// Bytes of a `Value` slot.
const SLOT: i32 = size_of::<Value>() as i32;

const _: () = assert!(size_of::<Slot>().is_multiple_of(1 << Value::OBJ_SHIFT));

/// Field `idx` of struct type `tid`.
struct FieldPlace {
    tid: u32,
    idx: usize,
    /// The type keeps its fields inside the object.
    inline: bool,
}

/// `base + at`.
type Place = (Word, i32);

/// Item `i` of the list block `block`, in the two layouts that hold it in memory (`vm/items.rs`).
struct ListItem {
    block: Word,
    i: Word,
    /// Where the code for a list of `bool` goes.
    bytes: Block,
}

impl Lower<'_, '_> {
    pub(super) fn load(&mut self, ty: cranelift_codegen::ir::Type, (base, at): Place) -> Word {
        self.bcx.ins().load(ty, MemFlagsData::trusted(), base, at)
    }

    pub(super) fn store(&mut self, word: Word, (base, at): Place) {
        self.bcx
            .ins()
            .store(MemFlagsData::trusted(), word, base, at);
    }

    /// Go to `slow` when `test` holds.
    pub(super) fn slow_if(&mut self, test: Word, slow: Block) {
        let next = self.bcx.create_block();
        self.bcx.ins().brif(test, slow, &[], next, &[]);
        self.bcx.switch_to_block(next);
    }

    /// [`slow_if`](Lower::slow_if) in a cold block: the next block is cold too, so that the usual path keeps
    /// no jump around it.
    fn slow_if_cold(&mut self, test: Word, slow: Block) {
        self.slow_if(test, slow);
        let next = self.bcx.current_block().expect("the next block");
        self.bcx.set_cold_block(next);
    }

    pub(super) fn cold_block(&mut self) -> Block {
        let block = self.bcx.create_block();
        self.bcx.set_cold_block(block);
        block
    }

    /// The address of a live object, from its reference `slot << OBJ_SHIFT`: `heap_slab::locate`'s math.
    /// The shift takes `OBJ_SHIFT` off the leading zeros, and the scale off the slot's size.
    fn slot_addr(&mut self, word: Word) -> Word {
        let segs = self.load(types::I64, (self.vm, offset_of!(Vm, jit_run.segs) as i32));
        let min = (SEG_MIN << Value::OBJ_SHIFT) as i64;
        let ins = self.bcx.ins();
        let used = ins.bor_imm_s(word, min);
        let zeros = self.bcx.ins().clz(used);
        let entry = size_of::<Segment>();
        let back = self.bcx.ins().imul_imm_s(zeros, entry as i64);
        let table = self.bcx.ins().isub(segs, back);
        let last = (SEG_OF_CLZ - Value::OBJ_SHIFT) as i32 * entry as i32;
        let seg = self.load(types::I64, (table, last));
        // `word * SCALE` as one shift and one add.
        const SCALE: usize = size_of::<Slot>() >> Value::OBJ_SHIFT;
        const { assert!((SCALE - 1).is_power_of_two()) };
        let most = (self.bcx.ins()).ishl_imm_u(word, i64::from((SCALE - 1).ilog2()));
        let at = self.bcx.ins().iadd(word, most);
        self.bcx.ins().iadd(seg, at)
    }

    /// The address and the tag of the object that `word` refers to, or `slow` for any other value.
    pub(super) fn any_object(&mut self, word: Word, slow: Block) -> (Word, Word) {
        let (mask, obj) = Value::OBJ;
        let low = self.bcx.ins().band_imm_s(word, mask as i64);
        let not_obj = self.bcx.ins().icmp_imm_s(IntCC::NotEqual, low, obj as i64);
        self.slow_if(not_obj, slow);
        let addr = self.slot_addr(word);
        let tag = self.load(types::I8, (addr, 0));
        (addr, tag)
    }

    /// The address of the object of kind `tag` that `word` refers to, or `slow` for any other value.
    pub(super) fn object(&mut self, word: Word, tag: u8, slow: Block) -> Word {
        let (addr, got) = self.any_object(word, slow);
        let other = self
            .bcx
            .ins()
            .icmp_imm_u(IntCC::NotEqual, got, i64::from(tag));
        self.slow_if(other, slow);
        addr
    }

    /// The struct types that declare field `name`, or none when a site with them would test too many. A
    /// write leaves out a field with a C width: its store checks the range (`Vm::field_fits`).
    fn field_places(&self, name: &str, write: bool) -> Vec<FieldPlace> {
        if !DIRECT {
            return Vec::new();
        }
        let widths = &self.program.struct_widths;
        let mut places: Vec<FieldPlace> = (self.program.structs.values())
            .filter(|def| def.tid != TID_NONE)
            .filter_map(|def| {
                let idx = def.fields.iter().position(|f| f == name)?;
                let width = widths.get(def.tid as usize).and_then(|w| w.get(idx));
                (!write || width.is_none_or(Option::is_none)).then_some(FieldPlace {
                    tid: def.tid,
                    idx,
                    inline: def.fields.len() <= Fields::INLINE_MAX,
                })
            })
            .collect();
        if places.len() > FIELD_WAYS {
            return Vec::new();
        }
        places.sort_unstable_by_key(|p| p.tid);
        places
    }

    /// Run `access` on the place of the field in the struct `obj`, one arm per type of `places`; each arm
    /// goes to `done`. The builder is left in the block of every other value.
    fn field_arms(
        &mut self,
        obj: Word,
        places: &[FieldPlace],
        done: Block,
        access: impl Fn(&mut Self, Place) -> Option<Word>,
    ) {
        if places.is_empty() {
            return;
        }
        let slow = self.cold_block();
        let addr = self.object(obj, self.layout.struct_tag, slow);
        let tid = self.load(types::I32, (addr, self.layout.struct_tid));
        for p in places {
            let hit = self.bcx.create_block();
            let next = self.bcx.create_block();
            let same = self
                .bcx
                .ins()
                .icmp_imm_u(IntCC::Equal, tid, i64::from(p.tid));
            self.bcx.ins().brif(same, hit, &[], next, &[]);
            self.bcx.switch_to_block(hit);
            let at = p.idx as i32 * SLOT;
            let place = if p.inline {
                (addr, self.layout.struct_inline + at)
            } else {
                let block = self.rvec_block((addr, self.layout.struct_spill));
                (block, RVec::<Value>::DATA as i32 + at)
            };
            let args: Vec<_> = access(self, place).map(barg).into_iter().collect();
            self.bcx.ins().jump(done, &args);
            self.bcx.switch_to_block(next);
        }
        self.bcx.ins().jump(slow, &[]);
        self.bcx.switch_to_block(slow);
    }

    pub(super) fn lower_get_field(&mut self, name: &str, ic: u32, ip: usize) {
        if self.get_virtual_field(name) {
            return;
        }
        let obj = self.pop();
        let done = self.bcx.create_block();
        self.bcx.append_block_param(done, types::I64);
        let places = self.field_places(name, false);
        self.field_arms(obj, &places, done, |l, place| {
            Some(l.load(types::I64, place))
        });
        let ic = self.bcx.ins().iconst(types::I64, i64::from(ic));
        let (ptr, len) = self.name_const(name);
        let word = self.call_out(self.helpers.get_field, &[obj, ic, ptr, len], ip);
        self.bcx.ins().jump(done, &[barg(word)]);
        self.bcx.switch_to_block(done);
        self.vst.push(self.bcx.block_params(done)[0]);
    }

    pub(super) fn lower_set_field(&mut self, name: &str, ic: u32, ip: usize) {
        if self.set_virtual_field(name) {
            return;
        }
        let val = self.pop();
        let obj = self.pop();
        let done = self.bcx.create_block();
        let places = self.field_places(name, true);
        self.field_arms(obj, &places, done, |l, place| {
            l.store(val, place);
            None
        });
        let f = declare(self.module, self.bcx, self.helpers.set_field);
        let ic = self.bcx.ins().iconst(types::I64, i64::from(ic));
        let (ptr, len) = self.name_const(name);
        let call = self.bcx.ins().call(f, &[self.vm, obj, val, ic, ptr, len]);
        let status = self.bcx.inst_results(call)[0];
        let bad = self
            .bcx
            .ins()
            .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
        self.guard(bad, ip);
        self.bcx.ins().jump(done, &[]);
        self.bcx.switch_to_block(done);
    }

    /// The block of the `RVec` at `place`; null when the vec never held an element.
    fn rvec_block(&mut self, (base, at): Place) -> Word {
        self.load(types::I64, (base, at + RVec::<Value>::BLOCK as i32))
    }

    /// The block of the `RVec` at `place` and its length; `slow` for a vec with no block.
    pub(super) fn block_and_len(&mut self, place: Place, slow: Block) -> (Word, Word) {
        let block = self.rvec_block(place);
        let none = self.bcx.ins().icmp_imm_s(IntCC::Equal, block, 0);
        self.slow_if(none, slow);
        let len = self.load(types::I64, (block, RVec::<Value>::LEN as i32));
        (block, len)
    }

    /// The block of the list at `addr` and the `len` in its header: 0 for a list with no items and for a
    /// packed one. A list always has a block (`vm/items.rs`).
    pub(super) fn list_block(&mut self, addr: Word) -> (Word, Word) {
        let at = self.layout.list_items + Items::BLOCK as i32;
        let block = self.load(types::I64, (addr, at));
        let len = self.load(types::I64, (block, RVec::<Value>::LEN as i32));
        (block, len)
    }

    /// The layout number of the list block `block`.
    pub(super) fn list_layout(&mut self, block: Word) -> Word {
        let cap = self.load(types::I64, (block, Items::LAYOUT as i32));
        (self.bcx.ins()).ushr_imm_u(cap, i64::from(Items::LAYOUT_SHIFT))
    }

    /// Item `key` of the list at `addr`; `slow` for a list of units and for anything but an inline int in
    /// `0..len`. The builder is left in the block of a list of words. A packed block has a `len` of 0, so
    /// it fails the bounds test of a word list, and only then is the layout read.
    fn list_item(&mut self, addr: Word, key: Word, slow: Block) -> ListItem {
        let (block, len) = self.list_block(addr);
        let (i, not_int) = self.int_operand(key);
        if let Some(not_int) = not_int {
            self.slow_if(not_int, slow);
        }
        // Unsigned: a negative index is past every length.
        let out = IntCC::UnsignedGreaterThanOrEqual;
        let out = self.bcx.ins().icmp(out, i, len);
        let packed = self.cold_block();
        self.slow_if(out, packed);
        let words = self.bcx.current_block().expect("a word list's block");
        self.bcx.switch_to_block(packed);
        self.byte_block(block, slow);
        let count = self.load(types::I64, (block, Items::COUNT as i32));
        let out = IntCC::UnsignedGreaterThanOrEqual;
        let out = self.bcx.ins().icmp(out, i, count);
        self.slow_if_cold(out, slow);
        let bytes = self.bcx.current_block().expect("a byte list's block");
        self.bcx.switch_to_block(words);
        ListItem { block, i, bytes }
    }

    /// The slot of item `i` in the word block `block`.
    fn word_at(&mut self, block: Word, i: Word) -> Place {
        let at = self.bcx.ins().imul_imm_s(i, i64::from(SLOT));
        (self.bcx.ins().iadd(block, at), RVec::<Value>::DATA as i32)
    }

    /// Item `i` of the byte block `block`.
    fn byte_at(&mut self, block: Word, i: Word) -> Place {
        (self.bcx.ins().iadd(block, i), Items::FIRST_BYTE as i32)
    }

    /// Go to `slow` when the list block `block` does not hold one byte per item.
    fn byte_block(&mut self, block: Word, slow: Block) {
        let layout = self.list_layout(block);
        let other = (self.bcx.ins()).icmp_imm_u(IntCC::NotEqual, layout, i64::from(Items::BYTES));
        self.slow_if_cold(other, slow);
    }

    /// The `bool` in the byte at `place`, as a `Value` word; `slow` for a value in the side table.
    fn load_bool(&mut self, place: Place, slow: Block) -> Word {
        let byte = self.load(types::I8, place);
        let other = self
            .bcx
            .ins()
            .icmp_imm_u(IntCC::UnsignedGreaterThan, byte, 1);
        self.slow_if_cold(other, slow);
        self.bool_word(byte)
    }

    /// The block where the ways of an op meet: its value, and the slot base, which a helper can move.
    pub(super) fn value_and_base_block(&mut self) -> Block {
        let done = self.bcx.create_block();
        self.bcx.append_block_param(done, types::I64);
        self.bcx.append_block_param(done, types::I64);
        done
    }

    /// Go to `done` ([`Lower::value_and_base_block`]) with `word`, and push the value there.
    pub(super) fn finish_value(&mut self, word: Word, done: Block) {
        let base = barg(self.slot_base);
        self.bcx.ins().jump(done, &[barg(word), base]);
        self.bcx.switch_to_block(done);
        self.vst.push(self.bcx.block_params(done)[0]);
        self.slot_base = self.bcx.block_params(done)[1];
    }

    /// The object `obj` when it is a list or a map, one arm each: the builder is in the list's block, and
    /// the map's block comes back with the address. `slow` for any other value.
    fn list_or_map(&mut self, obj: Word, slow: Block) -> (Word, Block) {
        let (addr, tag) = self.any_object(obj, slow);
        let map = self.split_kind(tag, self.layout.list_tag);
        let list = self.bcx.current_block().expect("a list's block");
        self.bcx.switch_to_block(map);
        let want = i64::from(self.layout.map.tag);
        let other = self.bcx.ins().icmp_imm_u(IntCC::NotEqual, tag, want);
        self.slow_if(other, slow);
        let map = self.bcx.current_block().expect("a map's block");
        self.bcx.switch_to_block(list);
        (addr, map)
    }

    pub(super) fn lower_get_index(&mut self, ip: usize, span: crate::lexer::Span) {
        let key = self.pop();
        let obj = self.pop();
        let done = self.value_and_base_block();
        if DIRECT {
            let slow = self.cold_block();
            let (addr, map) = self.list_or_map(obj, slow);
            let item = self.list_item(addr, key, slow);
            let place = self.word_at(item.block, item.i);
            let word = self.load(types::I64, place);
            let base = barg(self.slot_base);
            self.bcx.ins().jump(done, &[barg(word), base]);
            self.bcx.switch_to_block(item.bytes);
            let place = self.byte_at(item.block, item.i);
            let word = self.load_bool(place, slow);
            self.bcx.ins().jump(done, &[barg(word), base]);
            self.bcx.switch_to_block(map);
            let layout = self.layout;
            let (_, word) = self.find_key(addr, &layout.map, key, slow, slow);
            self.bcx.ins().jump(done, &[barg(word), base]);
            self.bcx.switch_to_block(slow);
        }
        if self.inline.is_some() {
            let word = self.call_out(self.helpers.body_index, &[obj, key], ip);
            // The helper pushes, which can move the stack.
            self.slot_base = self.derive_slot_base();
            return self.finish_value(word, done);
        }
        let out = self.out_slot();
        self.call_index(self.helpers.get_index, &[obj, key], Some(out), ip, span);
        let word = self.load(types::I64, (out, 0));
        self.finish_value(word, done);
    }

    pub(super) fn lower_set_index(&mut self, ip: usize, span: crate::lexer::Span) {
        let val = self.pop();
        let key = self.pop();
        let obj = self.pop();
        let done = self.bcx.create_block();
        self.bcx.append_block_param(done, types::I64);
        if DIRECT {
            let slow = self.cold_block();
            let (addr, map) = self.list_or_map(obj, slow);
            let item = self.list_item(addr, key, slow);
            let place = self.word_at(item.block, item.i);
            self.store(val, place);
            self.bcx.ins().jump(done, &[barg(self.slot_base)]);
            self.bcx.switch_to_block(item.bytes);
            // A value of another type goes to the side table: the helper does it.
            let (is_false, not_bool) = self.bool_tests(val);
            self.slow_if_cold(not_bool, slow);
            let byte = self.bcx.ins().bxor_imm_s(is_false, 1);
            let place = self.byte_at(item.block, item.i);
            self.store(byte, place);
            self.bcx.ins().jump(done, &[barg(self.slot_base)]);
            self.bcx.switch_to_block(map);
            // Only the value of an entry that is there: `Table::set_value`.
            let layout = self.layout;
            let (entry, _) = self.find_key(addr, &layout.map, key, slow, slow);
            self.store(val, (entry, layout.map.last));
            self.bcx.ins().jump(done, &[barg(self.slot_base)]);
            self.bcx.switch_to_block(slow);
        }
        self.call_index(self.helpers.set_index, &[obj, key, val], None, ip, span);
        self.bcx.ins().jump(done, &[barg(self.slot_base)]);
        self.bcx.switch_to_block(done);
        self.slot_base = self.bcx.block_params(done)[0];
    }

    /// Call an index helper, or `host_contains`, which takes `operands` from `vm.stack`. It can collect, so every pending
    /// operand is pushed below them for the call; a deopt then finds the op's entry stack.
    pub(super) fn call_index(
        &mut self,
        helper: FuncId,
        operands: &[Word],
        out: Option<Word>,
        ip: usize,
        span: crate::lexer::Span,
    ) {
        let below = mem::take(&mut self.vst);
        for &word in below.iter().chain(operands) {
            self.push_word(word);
        }
        let f = declare(self.module, self.bcx, helper);
        let mut args = vec![self.vm];
        for n in [span.line, span.col, span.file] {
            args.push(self.bcx.ins().iconst(types::I64, i64::from(n)));
        }
        args.extend(out);
        let call = self.bcx.ins().call(f, &args);
        let status = self.bcx.inst_results(call)[0];
        self.finish_synced_status(status, ip);
        self.take_back(below);
    }

    /// Take the pending operands `below`, which were pushed for a call, off `vm.stack` again.
    pub(super) fn take_back(&mut self, below: Vec<Word>) {
        let pop = declare(self.module, self.bcx, self.helpers.pop_bits);
        for _ in &below {
            self.bcx.ins().call(pop, &[self.vm, self.floor]);
        }
        self.vst = below;
    }

    /// `IterNext`: a cursor over a list or a `Range` steps by plain loads and stores, as `Vm::cursor_step` does. Any
    /// other cursor calls the helper, and a step that needs a frame deopts.
    pub(super) fn lower_iter_next(&mut self, slot: usize, exit: usize, ip: usize) {
        let exit = self.block(exit);
        // One way out leaves this run, so the operands below go to `vm.stack`.
        self.sync_run();
        let it = self.load_slot(slot);
        let done = self.bcx.create_block();
        self.bcx.append_block_param(done, types::I64);
        if DIRECT {
            let slow = self.cold_block();
            let l = self.layout;
            let cursor = self.object(it, l.iter.tag, slow);
            let src = self.load(types::I32, (cursor, l.iter.src));
            let src = self.bcx.ins().uextend(types::I64, src);
            let src = (self.bcx.ins()).ishl_imm_u(src, i64::from(Value::OBJ_SHIFT));
            let pos = self.load(types::I64, (cursor, l.iter.pos));
            let limit = self.load(types::I64, (cursor, l.iter.limit));
            let (source, tag) = self.any_object(src, slow);
            let (item, over) = (self.bcx.create_block(), self.bcx.create_block());
            let (packed, bytes) = (self.cold_block(), self.cold_block());
            let (list, range) = (self.bcx.create_block(), self.bcx.create_block());
            let is_list = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, tag, i64::from(l.list_tag));
            self.bcx.ins().brif(is_list, list, &[], range, &[]);
            self.bcx.switch_to_block(list);
            let (block, len) = self.list_block(source);
            let end = self.bcx.ins().umin(limit, len);
            let live = (self.bcx.ins()).icmp(IntCC::UnsignedLessThan, pos, end);
            self.bcx.ins().brif(live, item, &[], packed, &[]);
            // Past the `len` in the header: the end of a list of words, or a packed list.
            self.bcx.switch_to_block(packed);
            let layout = self.list_layout(block);
            let words = i64::from(Items::WORDS);
            let words = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, layout, words);
            self.slow_if_cold(words, over);
            self.byte_block(block, slow);
            let count = self.load(types::I64, (block, Items::COUNT as i32));
            let end = self.bcx.ins().umin(limit, count);
            let live = (self.bcx.ins()).icmp(IntCC::UnsignedLessThan, pos, end);
            self.bcx.ins().brif(live, bytes, &[], over, &[]);
            self.bcx.switch_to_block(bytes);
            let place = self.byte_at(block, pos);
            let word = self.load_bool(place, slow);
            let next = self.bcx.ins().iadd_imm_s(pos, 1);
            self.store(next, (cursor, l.iter.pos));
            self.bcx.ins().jump(done, &[barg(word)]);
            self.bcx.switch_to_block(over);
            let finished = self.bcx.ins().iconst(types::I64, ITER_DONE as i64);
            self.store(finished, (cursor, l.iter.pos));
            self.bcx.ins().jump(exit, &[barg(self.slot_base)]);
            self.bcx.switch_to_block(item);
            let next = self.bcx.ins().iadd_imm_s(pos, 1);
            self.store(next, (cursor, l.iter.pos));
            let place = self.word_at(block, pos);
            let word = self.load(types::I64, place);
            self.bcx.ins().jump(done, &[barg(word)]);
            self.bcx.switch_to_block(range);
            let other = (self.bcx.ins()).icmp_imm_u(IntCC::NotEqual, tag, i64::from(l.struct_tag));
            self.slow_if(other, slow);
            let live = (self.bcx.ins()).icmp(IntCC::UnsignedLessThan, pos, limit);
            let value = self.bcx.create_block();
            self.bcx.ins().brif(live, value, &[], over, &[]);
            self.bcx.switch_to_block(value);
            // The value is `first + pos * step`; the helper boxes one that is no inline int. A
            // `Range` has four fields, so they are on a block.
            const { assert!(Fields::INLINE_MAX < 4) };
            let fields = self.rvec_block((source, l.struct_spill));
            let step = self.load(types::I64, (fields, RVec::<Value>::DATA as i32 + 2 * SLOT));
            let (step, not_int) = int_of(self.bcx, step);
            self.slow_if(not_int, slow);
            let first = self.load(types::I64, (cursor, l.iter.last));
            let gap = self.bcx.ins().imul(pos, step);
            let n = self.bcx.ins().iadd(first, gap);
            let (word, wide) = encode_int_checked(self.bcx, n);
            self.slow_if(wide, slow);
            let next = self.bcx.ins().iadd_imm_s(pos, 1);
            self.store(next, (cursor, l.iter.pos));
            self.bcx.ins().jump(done, &[barg(word)]);
            self.bcx.switch_to_block(slow);
        }
        let f = declare(self.module, self.bcx, self.helpers.iter_next);
        let out = self.out_slot();
        let call = self.bcx.ins().call(f, &[self.vm, it, out]);
        let status = self.bcx.inst_results(call)[0];
        let ended = (self.bcx.ins()).icmp_imm_s(IntCC::Equal, status, ITER_END as i64);
        let step = self.bcx.create_block();
        (self.bcx.ins()).brif(ended, exit, &[barg(self.slot_base)], step, &[]);
        self.bcx.switch_to_block(step);
        let bad = (self.bcx.ins()).icmp_imm_s(IntCC::NotEqual, status, OK as i64);
        self.guard(bad, ip);
        let word = self.load(types::I64, (out, 0));
        self.bcx.ins().jump(done, &[barg(word)]);
        self.bcx.switch_to_block(done);
        self.vst.push(self.bcx.block_params(done)[0]);
    }

    /// A read of global `slot`. The home is always a module, and `run_module` sizes its slots before any
    /// of its code runs (`Vm::read_slot`), so only the mark of a `let` that has not run needs a test.
    pub(super) fn lower_get_global(&mut self, slot: usize, ip: usize) {
        let done = self.bcx.create_block();
        self.bcx.append_block_param(done, types::I64);
        if DIRECT {
            let slow = self.cold_block();
            let shift = i64::from(Value::OBJ_SHIFT);
            let home = self.bcx.ins().ishl_imm_u(self.home, shift);
            let addr = self.slot_addr(home);
            let data = self.load(types::I64, (addr, self.layout.module_data));
            let block = self.rvec_block((data, offset_of!(ModuleData, slots) as i32));
            let at = RVec::<Value>::DATA as i32 + slot as i32 * SLOT;
            let word = self.load(types::I64, (block, at));
            let (mask, uninit) = Value::UNINIT;
            let low = self.bcx.ins().band_imm_s(word, mask as i64);
            let unset = self.bcx.ins().icmp_imm_s(IntCC::Equal, low, uninit as i64);
            self.slow_if(unset, slow);
            self.bcx.ins().jump(done, &[barg(word)]);
            self.bcx.switch_to_block(slow);
        }
        let slot = self.bcx.ins().iconst(types::I64, slot as i64);
        let word = self.call_out(self.helpers.get_global, &[self.home, slot], ip);
        self.bcx.ins().jump(done, &[barg(word)]);
        self.bcx.switch_to_block(done);
        self.vst.push(self.bcx.block_params(done)[0]);
    }

    /// `ConstStr`: the string in slot `n` of the run's literal table; an empty slot calls the helper, which
    /// fills it. The load is atomic, as another thread can fill the slot: no pass may keep an earlier word.
    pub(super) fn lower_const_str(&mut self, n: u32) {
        let done = self.bcx.create_block();
        self.bcx.append_block_param(done, types::I64);
        let empty = self.cold_block();
        let table = offset_of!(Vm, jit_run.literals) as i32;
        let table = self.load(types::I64, (self.vm, table));
        let at = i64::from(n) * size_of::<AtomicU32>() as i64;
        let slot = self.bcx.ins().iadd_imm_s(table, at);
        let flags = MemFlagsData::trusted();
        let slot = self.bcx.ins().atomic_load(types::I32, flags, slot);
        let none = i64::from(RefTable::EMPTY);
        let none = self.bcx.ins().icmp_imm_u(IntCC::Equal, slot, none);
        self.slow_if(none, empty);
        let slot = self.bcx.ins().uextend(types::I64, slot);
        let word = (self.bcx.ins()).ishl_imm_u(slot, i64::from(Value::OBJ_SHIFT));
        self.bcx.ins().jump(done, &[barg(word)]);
        self.bcx.switch_to_block(empty);
        let f = declare(self.module, self.bcx, self.helpers.const_str);
        let n = self.bcx.ins().iconst(types::I64, i64::from(n));
        let call = self.bcx.ins().call(f, &[self.vm, n]);
        let word = self.bcx.inst_results(call)[0];
        self.bcx.ins().jump(done, &[barg(word)]);
        self.bcx.switch_to_block(done);
        self.vst.push(self.bcx.block_params(done)[0]);
    }

    /// `EnsureEnum`: go on when the slot holds an enum, else deopt for the fault.
    pub(super) fn lower_ensure_enum(&mut self, slot: usize, ip: usize) {
        if !DIRECT {
            return self.plain_bail(ip);
        }
        if self.object_in(slot).is_some() {
            return;
        }
        let word = self.load_slot(slot);
        self.enum_object(word, ip);
    }

    /// The address of the enum `word` refers to; any other value deopts at `ip`.
    pub(super) fn enum_object(&mut self, word: Word, ip: usize) -> Word {
        let (other, cont) = (self.cold_block(), self.bcx.create_block());
        let addr = self.object(word, self.layout.enum_tag, other);
        self.bcx.ins().jump(cont, &[]);
        self.bcx.switch_to_block(other);
        self.restore_entry();
        self.bail_now(ip);
        self.bcx.switch_to_block(cont);
        addr
    }

    /// `MatchArm`: compare the value's variant with each variant the arm takes ([`arm_matches`]), copy the
    /// payload into the arm's slots, or go to the next arm. A variant's payload count is its declared arity
    /// (`Vm::build_enum`); an arm that binds another count deopts for the fault.
    pub(super) fn lower_match_arm(&mut self, op: &Op, ip: usize) {
        let Op::MatchArm {
            scrut,
            variant,
            variant_id,
            enum_name,
            nbind,
            bind_start,
            next,
        } = op
        else {
            unreachable!("the caller matched a `MatchArm`")
        };
        if !DIRECT {
            self.plain_bail(ip);
            return;
        }
        if let Some(site) = self.object_in(*scrut) {
            return self.match_virtual(site, op, ip);
        }
        let next = self.block(*next);
        // Both ways out leave this run, so the operands below go to `vm.stack`.
        self.sync_run();
        let word = self.load_slot(*scrut);
        let addr = self.enum_object(word, ip);
        let id = self.load(types::I32, (addr, self.layout.enum_id));
        let cont = self.bcx.create_block();
        let program = self.program;
        for (vid, def) in program.variants_by_id.iter().enumerate() {
            let vid = vid as u32;
            if !arm_matches(program, vid, *variant_id, variant, enum_name.as_deref()) {
                continue;
            }
            let (hit, miss) = (self.bcx.create_block(), self.bcx.create_block());
            let same = self.bcx.ins().icmp_imm_u(IntCC::Equal, id, i64::from(vid));
            self.bcx.ins().brif(same, hit, &[], miss, &[]);
            self.bcx.switch_to_block(hit);
            if def.arity == *nbind {
                let (base, at) = if *nbind <= Fields::INLINE_MAX {
                    (addr, self.layout.enum_inline)
                } else {
                    let block = self.rvec_block((addr, self.layout.enum_spill));
                    (block, RVec::<Value>::DATA as i32)
                };
                for k in 0..*nbind {
                    let v = self.load(types::I64, (base, at + k as i32 * SLOT));
                    self.store_slot(bind_start + k, v, None);
                }
                self.bcx.ins().jump(cont, &[]);
            } else {
                self.bail_now(ip);
            }
            self.bcx.switch_to_block(miss);
        }
        self.bcx.ins().jump(next, &[barg(self.slot_base)]);
        self.bcx.switch_to_block(cont);
    }
}
