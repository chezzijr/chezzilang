//! Native float arithmetic and compares on inline floats (`vm/value.rs` owns the encoding). A pair with a
//! boxed float, or of a float and an int, deopts to the interpreter.

use super::*;
use crate::base::op::BinKind;
use crate::vm::value::{FLOAT_MASK, FLOAT_ZERO, FLOAT_ZERO_CLASH, TAG_FLOAT};
use cranelift_codegen::ir::Value as Ir;
use cranelift_codegen::ir::condcodes::FloatCC;

/// Decode an inline float word to an `f64`. For any other word the number means nothing. The inverse of
/// [`Lower::float_word`]; both follow `Value::float_inline`.
pub(super) fn decode_float(bcx: &mut FunctionBuilder<'_>, word: Ir) -> Ir {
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
    bcx.ins().bitcast(types::F64, MemFlagsData::new(), bits)
}

/// The float of `word`, plus a "not an inline float" flag.
pub(super) fn float_of(bcx: &mut FunctionBuilder<'_>, word: Ir) -> (Ir, Ir) {
    #[cfg(test)]
    TAG_TESTS.with(|n| n.set(n.get() + 1));
    let tag = bcx.ins().band_imm_s(word, FLOAT_MASK as i64);
    let not_float = bcx.ins().icmp_imm_s(IntCC::NotEqual, tag, TAG_FLOAT as i64);
    (decode_float(bcx, word), not_float)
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
    pub(super) fn float_word(&mut self, f: Ir) -> Ir {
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

    /// Lower a binary op over two operands: two inline ints as [`Lower::lower_bin`], else two inline
    /// floats, else a deopt. An operand of a known kind needs no test, and settles the kind of the other.
    pub(super) fn lower_bin_words(
        &mut self,
        l: Ir,
        r: Ir,
        kind: BinKind,
        ip: usize,
    ) -> Result<(), ()> {
        let (lp, rp) = (self.plain_of(l), self.plain_of(r));
        let has_int = matches!(lp, Some(Plain::Int(_))) || matches!(rp, Some(Plain::Int(_)));
        let has_float = matches!(lp, Some(Plain::Float(_))) || matches!(rp, Some(Plain::Float(_)));
        if has_int && has_float && float_cc(kind).is_none() && !matches!(kind, BinKind::Mod) {
            // The int becomes a float, as in `Vm::arith`.
            let (x, y) = (self.as_float(l), self.as_float(r));
            let result = self.float_bin(x, y, kind);
            self.vst.push(result);
            return Ok(());
        }
        // `%` on floats stays in the interpreter, which owns its sign rule.
        if matches!(kind, BinKind::Mod) || has_int {
            let (r, l) = (self.word(r), self.word(l));
            let (lv, bl) = self.int_operand(l);
            let (rv, br) = self.int_operand(r);
            let bad = self.any(bl, br);
            return self.lower_bin(lv, rv, bad, kind, ip);
        }
        if has_float {
            let (x, bl) = self.float_operand(l);
            let (y, br) = self.float_operand(r);
            if let Some(bad) = self.any(bl, br) {
                self.guard(bad, ip);
            }
            let result = self.float_bin(x, y, kind);
            self.vst.push(result);
            return Ok(());
        }
        // The int tag is one bit, so one test covers both words.
        let tags = self.bcx.ins().band(l, r);
        let (_, not_ints) = int_of(self.bcx, tags);
        let (lv, _) = int_of(self.bcx, l);
        let (rv, _) = int_of(self.bcx, r);
        let ints = self.bcx.create_block();
        let floats = self.bcx.create_block();
        let join = self.bcx.create_block();
        let compare = float_cc(kind).is_some();
        let ty = if compare { types::I8 } else { types::I64 };
        self.bcx.append_block_param(join, ty);
        self.bcx.ins().brif(not_ints, floats, &[], ints, &[]);
        self.bcx.switch_to_block(ints);
        self.lower_bin(lv, rv, None, kind, ip)?;
        let result = self.vst.pop().expect("lower_bin pushed its result");
        self.bcx.ins().jump(join, &[barg(result)]);
        self.bcx.switch_to_block(floats);
        let (x, bl) = self.float_operand(l);
        let (y, br) = self.float_operand(r);
        if let Some(bad) = self.any(bl, br) {
            self.guard(bad, ip);
        }
        let mut result = self.float_bin(x, y, kind);
        if !compare {
            result = self.word(result);
        }
        self.bcx.ins().jump(join, &[barg(result)]);
        self.bcx.switch_to_block(join);
        self.vst.push(self.bcx.block_params(join)[0]);
        Ok(())
    }

    /// `x kind y`: a plain bool for a compare, else a plain float.
    fn float_bin(&mut self, x: Ir, y: Ir, kind: BinKind) -> Ir {
        if let Some(cc) = float_cc(kind) {
            return self.bcx.ins().fcmp(cc, x, y);
        }
        if matches!(kind, BinKind::Add) {
            self.bcx.ins().fadd(x, y)
        } else if matches!(kind, BinKind::Sub) {
            self.bcx.ins().fsub(x, y)
        } else if matches!(kind, BinKind::Mul) {
            self.bcx.ins().fmul(x, y)
        } else {
            self.bcx.ins().fdiv(x, y)
        }
    }

    /// `==` (`negate`: `!=`) of two floats, as a plain bool.
    pub(super) fn eq_floats(&mut self, x: Ir, y: Ir, negate: bool) -> Ir {
        let cc = if negate {
            FloatCC::NotEqual
        } else {
            FloatCC::Equal
        };
        self.bcx.ins().fcmp(cc, x, y)
    }

    /// `==` (`negate`: `!=`) of two words that are not both inline ints, as a plain bool: two inline floats
    /// natively, any other pair through `host_eq`.
    pub(super) fn eq_floats_or_helper(&mut self, l: Ir, r: Ir, negate: bool, ip: usize) -> Ir {
        let (x, bl) = self.float_operand(l);
        let (y, br) = self.float_operand(r);
        let Some(bad) = self.any(bl, br) else {
            return self.eq_floats(x, y, negate);
        };
        let floats = self.bcx.create_block();
        let other = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I8);
        self.bcx.ins().brif(bad, other, &[], floats, &[]);
        self.bcx.switch_to_block(floats);
        let cmp = self.eq_floats(x, y, negate);
        self.bcx.ins().jump(join, &[barg(cmp)]);
        self.bcx.switch_to_block(other);
        let negate = self.bcx.ins().iconst(types::I64, negate as i64);
        let word = self.call_out(self.helpers.eq, &[l, r, negate], ip);
        let yes = Value::bool(true).to_bits() as i64;
        let cmp = self.bcx.ins().icmp_imm_s(IntCC::Equal, word, yes);
        self.bcx.ins().jump(join, &[barg(cmp)]);
        self.bcx.switch_to_block(join);
        self.bcx.block_params(join)[0]
    }

    /// Unary `-` of an inline int or an inline float; a deopt for any other operand and for `-(-2^62)`.
    pub(super) fn lower_neg(&mut self, ip: usize) {
        let operand = self.pop_operand();
        match self.plain_of(operand) {
            Some(Plain::Int(n)) => {
                let value = self.neg_int(n, ip);
                self.push_int(value);
            }
            Some(Plain::Float(x)) => {
                let value = self.bcx.ins().fneg(x);
                self.vst.push(value);
            }
            None => {
                let word = self.word(operand);
                let (n, not_int) = int_of(self.bcx, word);
                let int = self.bcx.create_block();
                let float = self.bcx.create_block();
                let join = self.bcx.create_block();
                self.bcx.append_block_param(join, types::I64);
                self.bcx.ins().brif(not_int, float, &[], int, &[]);
                self.bcx.switch_to_block(int);
                let value = self.neg_int(n, ip);
                let out = encode_int(self.bcx, value);
                self.bcx.ins().jump(join, &[barg(out)]);
                self.bcx.switch_to_block(float);
                let (x, not_float) = float_of(self.bcx, word);
                self.guard(not_float, ip);
                let value = self.bcx.ins().fneg(x);
                let out = self.float_word(value);
                self.bcx.ins().jump(join, &[barg(out)]);
                self.bcx.switch_to_block(join);
                self.vst.push(self.bcx.block_params(join)[0]);
            }
        }
    }

    /// `-n`, with a deopt for a result that needs a box.
    fn neg_int(&mut self, n: Ir, ip: usize) -> Ir {
        let value = self.bcx.ins().ineg(n);
        let (_, wide) = encode_int_checked(self.bcx, value);
        self.guard(wide, ip);
        value
    }
}
