//! Numbers that compiled code knows without a tag test (`feature = "jit"`): the plain number of an operand and
//! of a local. A child of `jit.rs`: it lowers ops on [`Lower`].
//!
//! A local's number lives in a Cranelift variable beside its word in `vm.stack`, and every write stores
//! both, so no way out of compiled code has anything to write back. `jit_facts.rs` says which locals have one
//! at a block start.

use super::float::{decode_float, float_of};
use super::*;
use crate::vm::value::{FLOAT_MASK, TAG_FLOAT};
use cranelift_codegen::ir::{FuncRef, Value as Ir};

/// A number without its tag.
#[derive(Clone, Copy)]
pub(super) enum Plain {
    /// An `I64`. Its word can be a box, when the word is the one of a slot.
    Int(Ir),
    /// An `F64`. Its word can be a box.
    Float(Ir),
}

fn var_of(
    bcx: &mut FunctionBuilder<'_>,
    vars: &mut HashMap<(usize, Num), Variable>,
    slot: usize,
    num: Num,
) -> Variable {
    *vars.entry((slot, num)).or_insert_with(|| {
        bcx.declare_var(match num {
            Num::Int => types::I64,
            Num::Float => types::F64,
        })
    })
}

/// Load the slot `(slot_base, slot)` on the way in from the interpreter and set its variable; `unbox` gives
/// the number of a boxed `num`. Go to `other` when the slot holds no such number. The tag tests are written out
/// here: with `int_of` and `float_of`, `struct` got other registers and took 30% more cycles (`lzcnt` in
/// `docs/design/jit-optimizations.md`).
pub(super) fn test_entry_slot(
    bcx: &mut FunctionBuilder<'_>,
    vars: &mut HashMap<(usize, Num), Variable>,
    (slot_base, slot): (Ir, usize),
    num: Num,
    (vm, unbox): (Ir, FuncRef),
    other: Block,
) {
    let flags = MemFlagsData::trusted();
    let word = bcx
        .ins()
        .load(types::I64, flags, slot_base, slot as i32 * 8);
    let has_tag = |bcx: &mut FunctionBuilder<'_>, (mask, tag): (u64, u64)| {
        let got = bcx.ins().band_imm_s(word, mask as i64);
        bcx.ins().icmp_imm_s(IntCC::Equal, got, tag as i64)
    };
    let inline = bcx.create_block();
    let cont = bcx.create_block();
    match num {
        Num::Int => {
            bcx.append_block_param(cont, types::I64);
            let test_box = bcx.create_block();
            let int = has_tag(bcx, (1, 1));
            bcx.ins().brif(int, inline, &[], test_box, &[]);
            bcx.switch_to_block(inline);
            let n = bcx.ins().sshr_imm_s(word, 1);
            bcx.ins().jump(cont, &[barg(n)]);
            bcx.switch_to_block(test_box);
            let call = bcx.ins().call(unbox, &[vm, word]);
            let n = bcx.inst_results(call)[0];
            bcx.ins().brif(n, cont, &[barg(n)], other, &[]);
        }
        Num::Float => {
            bcx.append_block_param(cont, types::F64);
            let float = has_tag(bcx, (FLOAT_MASK, TAG_FLOAT));
            let (test_box, boxed) = (bcx.create_block(), bcx.create_block());
            bcx.ins().brif(float, inline, &[], test_box, &[]);
            bcx.switch_to_block(inline);
            let x = decode_float(bcx, word);
            bcx.ins().jump(cont, &[barg(x)]);
            bcx.switch_to_block(test_box);
            let float = has_tag(bcx, Value::BOX_OF_FLOAT);
            bcx.ins().brif(float, boxed, &[], other, &[]);
            bcx.switch_to_block(boxed);
            let call = bcx.ins().call(unbox, &[vm, word]);
            let bits = bcx.inst_results(call)[0];
            let x = bcx.ins().bitcast(types::F64, MemFlagsData::new(), bits);
            bcx.ins().jump(cont, &[barg(x)]);
        }
    }
    bcx.switch_to_block(cont);
    let plain = bcx.block_params(cont)[0];
    let var = var_of(bcx, vars, slot, num);
    bcx.def_var(var, plain);
}

impl Lower<'_, '_> {
    /// The run at `ip` begins: its facts are what is known.
    pub(super) fn start_run(&mut self, ip: usize) {
        self.state = State::at(self.facts, ip, self.state.n_slots());
        #[cfg(test)]
        self.trap_on_stale_slot();
    }

    /// The facts where `op` at `ip` goes must be known here: a use of a variable there would else read
    /// nothing.
    pub(super) fn check_facts_after(&self, op: &Op, ip: usize) {
        let holds = |t: usize| {
            let mut facts = self.facts.get(&t).into_iter().flatten();
            facts.all(|&(slot, num)| self.state.slot(slot) == Some(num))
        };
        let mut ok = matches!(op, Op::Jump(_) | Op::Return) || holds(ip + 1);
        op.jump_targets(|t| ok &= holds(t));
        assert!(ok, "the facts after {op:?} at {ip} are not known");
    }

    /// The op being lowered writes `slot`: set its variable when the slot has a known number after the op.
    pub(super) fn learn(&mut self, slot: usize, plain: Option<Plain>) {
        let Some(num) = self.state.slot(slot) else {
            return;
        };
        let value = match (num, plain) {
            (Num::Int, Some(Plain::Int(value))) | (Num::Float, Some(Plain::Float(value))) => value,
            (Num::Int | Num::Float, _) => panic!("slot {slot} is no {num:?}"),
        };
        let var = var_of(self.bcx, &mut self.vars, slot, num);
        self.bcx.def_var(var, value);
    }

    /// The word of a slot, with its number when that is known. An op reads its slots before it writes one, and
    /// a slot it writes keeps its type.
    pub(super) fn get_local(&mut self, slot: usize) -> Ir {
        if self.inline.is_some() {
            return self.load_slot(slot);
        }
        let Some(num) = self.state.slot(slot) else {
            return self.load_slot(slot);
        };
        let var = var_of(self.bcx, &mut self.vars, slot, num);
        let value = self.bcx.use_var(var);
        let word = self.load_slot(slot);
        let plain = match num {
            Num::Int => Plain::Int(value),
            Num::Float => Plain::Float(value),
        };
        self.plain.insert(word, plain);
        word
    }

    /// An operand of a known kind as a float.
    pub(super) fn as_float(&mut self, operand: Ir) -> Ir {
        match self.plain_of(operand) {
            Some(Plain::Float(x)) => x,
            Some(Plain::Int(n)) => self.bcx.ins().fcvt_from_sint(types::F64, n),
            None => unreachable!("the caller found the kind"),
        }
    }

    /// The number of an operand, when no test is needed.
    pub(super) fn plain_of(&self, operand: Ir) -> Option<Plain> {
        if self.bcx.func.dfg.value_type(operand) == types::F64 {
            return Some(Plain::Float(operand));
        }
        self.plain.get(&operand).copied()
    }

    /// The `Value` word of an operand.
    pub(super) fn word(&mut self, operand: Ir) -> Ir {
        let object = self.objects.of(operand);
        assert!(
            object.is_none(),
            "the virtual object of {object:?} is no word"
        );
        let ty = self.bcx.func.dfg.value_type(operand);
        if ty == types::F64 {
            self.float_word(operand)
        } else if ty == types::I8 {
            self.bool_word(operand)
        } else {
            operand
        }
    }

    pub(super) fn push_int(&mut self, value: Ir) {
        let word = encode_int(self.bcx, value);
        self.plain.insert(word, Plain::Int(value));
        self.vst.push(word);
    }

    /// The int of a word, and a flag for "not an inline int" when that needs a test.
    pub(super) fn int_operand(&mut self, word: Ir) -> (Ir, Option<Ir>) {
        if let Some(Plain::Int(n)) = self.plain_of(word) {
            return (n, None);
        }
        let (n, not_int) = int_of(self.bcx, word);
        (n, Some(not_int))
    }

    /// The float of an operand, and a flag for "not an inline float" when that needs a test.
    pub(super) fn float_operand(&mut self, operand: Ir) -> (Ir, Option<Ir>) {
        if let Some(Plain::Float(x)) = self.plain_of(operand) {
            return (x, None);
        }
        let word = self.word(operand);
        let (x, not_float) = float_of(self.bcx, word);
        (x, Some(not_float))
    }

    /// Whether an operand is `False`, as a plain bool. A deopt at `ip` when it is no bool.
    pub(super) fn is_false(&mut self, operand: Ir, ip: usize) -> Ir {
        if self.bcx.func.dfg.value_type(operand) == types::I8 {
            // `bnot` would leave `0xFE` for "true" and still read as set.
            return self.bcx.ins().icmp_imm_s(IntCC::Equal, operand, 0);
        }
        let word = self.word(operand);
        let (is_false, not_bool) = self.bool_tests(word);
        self.guard(not_bool, ip);
        is_false
    }

    pub(super) fn either(&mut self, a: Option<Ir>, b: Ir) -> Ir {
        a.map_or(b, |a| self.bcx.ins().bor(a, b))
    }

    pub(super) fn any(&mut self, a: Option<Ir>, b: Option<Ir>) -> Option<Ir> {
        match b {
            Some(b) => Some(self.either(a, b)),
            None => a,
        }
    }

    /// Every JIT test runs with this check at each block start: a slot's word is the number in its
    /// variable. A boxed number is not compared.
    #[cfg(test)]
    fn trap_on_stale_slot(&mut self) {
        let known: Vec<(usize, Num)> = self.state.known().collect();
        for (slot, num) in known {
            let word = self.load_slot(slot);
            let var = var_of(self.bcx, &mut self.vars, slot, num);
            let value = self.bcx.use_var(var);
            let stale = match num {
                Num::Int => {
                    let want = encode_int(self.bcx, value);
                    let differs = self.bcx.ins().icmp(IntCC::NotEqual, word, want);
                    let inline = self.bcx.ins().band_imm_s(word, 1);
                    let inline = self.bcx.ins().icmp_imm_s(IntCC::Equal, inline, 1);
                    self.bcx.ins().band(inline, differs)
                }
                Num::Float => {
                    let tag = self.bcx.ins().band_imm_s(word, FLOAT_MASK as i64);
                    let inline = self
                        .bcx
                        .ins()
                        .icmp_imm_s(IntCC::Equal, tag, TAG_FLOAT as i64);
                    let x = decode_float(self.bcx, word);
                    let flags = MemFlagsData::new();
                    let x = self.bcx.ins().bitcast(types::I64, flags, x);
                    let value = self.bcx.ins().bitcast(types::I64, flags, value);
                    let differs = self.bcx.ins().icmp(IntCC::NotEqual, x, value);
                    self.bcx.ins().band(inline, differs)
                }
            };
            let code = cranelift_codegen::ir::TrapCode::user(1).expect("a trap code");
            self.bcx.ins().trapnz(stale, code);
        }
    }
}
