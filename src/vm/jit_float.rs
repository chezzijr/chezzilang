//! Native float arithmetic and compares on inline floats (`vm/value.rs` owns the encoding). A pair with a
//! boxed float, or of a float and an int, deopts to the interpreter.

use super::*;
use crate::base::op::BinKind;
use crate::vm::value::{FLOAT_MASK, FLOAT_ZERO, FLOAT_ZERO_CLASH, TAG_FLOAT};
use cranelift_codegen::ir::Value as Ir;
use cranelift_codegen::ir::condcodes::FloatCC;

/// Decode an inline float word to an `f64`, plus an "is an inline float" flag. For any other word the
/// number means nothing. The inverse of [`Lower::float_word`]; both follow `Value::float_inline`.
fn float_of(bcx: &mut FunctionBuilder<'_>, word: Ir) -> (Ir, Ir) {
    let tag = bcx.ins().band_imm_s(word, FLOAT_MASK as i64);
    let is_float = bcx.ins().icmp_imm_s(IntCC::Equal, tag, TAG_FLOAT as i64);
    let high = bcx.ins().ushr_imm_s(word, 63);
    let two = bcx.ins().iconst(types::I64, 2);
    let top = bcx.ins().isub(two, high);
    let body = bcx.ins().band_imm_s(word, !FLOAT_MASK as i64);
    let turned = bcx.ins().bor(body, top);
    let bits = bcx.ins().rotr_imm_s(turned, 3);
    let zero_word = bcx.ins().iconst(types::I64, FLOAT_ZERO as i64);
    let is_zero = bcx.ins().icmp(IntCC::Equal, word, zero_word);
    let zero = bcx.ins().iconst(types::I64, 0);
    let bits = bcx.ins().select(is_zero, zero, bits);
    let f = bcx.ins().bitcast(types::F64, MemFlagsData::new(), bits);
    (f, is_float)
}

/// The float compare of an ordered kind, or `None` for arithmetic. Each is false on a NaN.
fn float_cc(kind: BinKind) -> Option<FloatCC> {
    match kind {
        BinKind::Lt => Some(FloatCC::LessThan),
        BinKind::LtEq => Some(FloatCC::LessThanOrEqual),
        BinKind::Gt => Some(FloatCC::GreaterThan),
        BinKind::GtEq => Some(FloatCC::GreaterThanOrEqual),
        BinKind::Add | BinKind::Sub | BinKind::Mul | BinKind::Div | BinKind::Mod => None,
    }
}

impl Lower<'_, '_> {
    /// The `Value` word of the number `f`. `0.0` and one that does not fit inline take `host_make_float`,
    /// which never collects, so the words still in SSA need no root.
    fn float_word(&mut self, f: Ir) -> Ir {
        let bits = self.bcx.ins().bitcast(types::I64, MemFlagsData::new(), f);
        let high = self.bcx.ins().ushr_imm_s(bits, 60);
        let next = self.bcx.ins().iadd_imm_s(high, 1);
        let key = self.bcx.ins().band_imm_s(next, 0b110);
        let in_range = self.bcx.ins().icmp_imm_s(IntCC::Equal, key, 0b100);
        let clash = self.bcx.ins().iconst(types::I64, FLOAT_ZERO_CLASH as i64);
        let free = self.bcx.ins().icmp(IntCC::NotEqual, bits, clash);
        let fits = self.bcx.ins().band(in_range, free);
        let turned = self.bcx.ins().rotl_imm_s(bits, 3);
        let body = self.bcx.ins().band_imm_s(turned, !FLOAT_MASK as i64);
        let word = self.bcx.ins().bor_imm_s(body, TAG_FLOAT as i64);
        let slow = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);
        self.bcx.ins().brif(fits, join, &[barg(word)], slow, &[]);
        self.bcx.switch_to_block(slow);
        let make = declare(self.module, self.bcx, self.helpers.make_float);
        let call = self.bcx.ins().call(make, &[self.vm, bits]);
        let word = self.bcx.inst_results(call)[0];
        self.bcx.ins().jump(join, &[barg(word)]);
        self.bcx.switch_to_block(join);
        self.bcx.block_params(join)[0]
    }

    /// Lower a binary op over two `Value` words: two inline ints as [`Lower::lower_bin`], else two
    /// inline floats, else a deopt.
    pub(super) fn lower_bin_words(
        &mut self,
        l: Ir,
        r: Ir,
        kind: BinKind,
        ip: usize,
    ) -> Result<(), ()> {
        // The int tag is one bit, so one test covers both words.
        let tags = self.bcx.ins().band(l, r);
        let (_, not_ints) = int_of(self.bcx, tags);
        let (lv, _) = int_of(self.bcx, l);
        let (rv, _) = int_of(self.bcx, r);
        // `%` on floats stays in the interpreter, which owns its sign rule.
        if matches!(kind, BinKind::Mod) {
            return self.lower_bin(lv, rv, Some(not_ints), kind, ip);
        }
        let ints = self.bcx.create_block();
        let floats = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);
        self.bcx.ins().brif(not_ints, floats, &[], ints, &[]);
        self.bcx.switch_to_block(ints);
        self.lower_bin(lv, rv, None, kind, ip)?;
        let word = self.vst.pop().expect("lower_bin pushed a word");
        self.bcx.ins().jump(join, &[barg(word)]);
        self.bcx.switch_to_block(floats);
        let (x, lf) = float_of(self.bcx, l);
        let (y, rf) = float_of(self.bcx, r);
        let both = self.bcx.ins().band(lf, rf);
        let bad = self.bcx.ins().icmp_imm_s(IntCC::Equal, both, 0);
        self.guard(bad, ip);
        let word = if let Some(cc) = float_cc(kind) {
            let cmp = self.bcx.ins().fcmp(cc, x, y);
            self.bool_word(cmp)
        } else {
            let f = if matches!(kind, BinKind::Add) {
                self.bcx.ins().fadd(x, y)
            } else if matches!(kind, BinKind::Sub) {
                self.bcx.ins().fsub(x, y)
            } else if matches!(kind, BinKind::Mul) {
                self.bcx.ins().fmul(x, y)
            } else {
                self.bcx.ins().fdiv(x, y)
            };
            self.float_word(f)
        };
        self.bcx.ins().jump(join, &[barg(word)]);
        self.bcx.switch_to_block(join);
        self.vst.push(self.bcx.block_params(join)[0]);
        Ok(())
    }

    /// `==` (`negate`: `!=`) of two words that are not both inline ints: two inline floats natively, any
    /// other pair through `host_eq`.
    pub(super) fn eq_floats_or_helper(&mut self, l: Ir, r: Ir, negate: bool, ip: usize) -> Ir {
        let (x, lf) = float_of(self.bcx, l);
        let (y, rf) = float_of(self.bcx, r);
        let both = self.bcx.ins().band(lf, rf);
        let floats = self.bcx.create_block();
        let other = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);
        self.bcx.ins().brif(both, floats, &[], other, &[]);
        self.bcx.switch_to_block(floats);
        let cc = if negate {
            FloatCC::NotEqual
        } else {
            FloatCC::Equal
        };
        let cmp = self.bcx.ins().fcmp(cc, x, y);
        let word = self.bool_word(cmp);
        self.bcx.ins().jump(join, &[barg(word)]);
        self.bcx.switch_to_block(other);
        let negate = self.bcx.ins().iconst(types::I64, negate as i64);
        self.lower_out_helper(self.helpers.eq, &[l, r, negate], ip);
        let word = self.vst.pop().expect("lower_out_helper pushed a word");
        self.bcx.ins().jump(join, &[barg(word)]);
        self.bcx.switch_to_block(join);
        self.bcx.block_params(join)[0]
    }

    /// Unary `-` of an inline int or an inline float; a deopt for any other operand and for `-(-2^62)`.
    pub(super) fn lower_neg(&mut self, ip: usize) {
        let word = self.pop();
        let (n, not_int) = int_of(self.bcx, word);
        let int = self.bcx.create_block();
        let float = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);
        self.bcx.ins().brif(not_int, float, &[], int, &[]);
        self.bcx.switch_to_block(int);
        let value = self.bcx.ins().ineg(n);
        let (out, wide) = encode_int_checked(self.bcx, value);
        self.guard(wide, ip);
        self.bcx.ins().jump(join, &[barg(out)]);
        self.bcx.switch_to_block(float);
        let (x, is_float) = float_of(self.bcx, word);
        let bad = self.bcx.ins().icmp_imm_s(IntCC::Equal, is_float, 0);
        self.guard(bad, ip);
        let value = self.bcx.ins().fneg(x);
        let out = self.float_word(value);
        self.bcx.ins().jump(join, &[barg(out)]);
        self.bcx.switch_to_block(join);
        self.vst.push(self.bcx.block_params(join)[0]);
    }
}
