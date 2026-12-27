//! Small bodies lowered at the call: which functions and methods qualify, and how a body becomes part of
//! its caller (`feature = "jit"`).
//!
//! An inlined body has no frame. Its slots and its operands live in SSA, and `vm.stack` holds the call's
//! entry operands only, so a check that fails anywhere in the body leaves at the call and the interpreter
//! runs the whole call again: the fault, its line and its stack trace are the interpreter's own.

use super::*;
use crate::base::method_table::MethodId;
use cranelift_codegen::ir::Value as Word;
use cranelift_frontend::Variable;
use std::collections::BTreeMap;

/// The most ops of an inlined body, its `Return`s included.
const MAX_OPS: usize = 24;

/// A body that can be lowered at a call.
pub(in crate::vm) struct InlineBody {
    pid: ProtoId,
    /// Each reachable op, with the number of operands on the body's own stack before it.
    ops: BTreeMap<usize, usize>,
}

/// Why a body is not inlined.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refusal {
    Generator,
    /// The call leaves out a default argument.
    ArgCount,
    /// An op that [`effect`] does not take.
    Op,
    Loop,
    /// An op that can fail comes after a write.
    WriteBeforeCheck,
    TooLong,
}

/// What an op does in an inlined body, besides its operands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// It cannot fail.
    Safe,
    /// It can fail, and then the interpreter runs the whole call again.
    Check,
    /// It changes the heap. It can fail too, before the change.
    Write,
    /// It only faults.
    Fault,
}

/// The operands `op` pops and pushes and its [`Kind`], or `None` for an op that an inlined body cannot
/// have: a call, an op that can collect (the body's words are no GC roots) or one that reads its frame.
fn effect(op: &Op) -> Option<(usize, usize, Kind)> {
    let effect = match op {
        // A wide literal is boxed.
        Op::ConstInt(n) if !fits_inline(*n) => return None,
        Op::ConstFloat(x) if Value::float_inline(*x).is_none() => return None,
        // Their lowering needs plain loads.
        Op::EnsureEnum(_) | Op::MatchArm { .. } if !DIRECT => return None,
        Op::ConstInt(_) | Op::ConstFloat(_) | Op::True | Op::False | Op::Nil | Op::GetLocal(_) => {
            (0, 1, Kind::Safe)
        }
        Op::Jump(_) => (0, 0, Kind::Safe),
        Op::Pop | Op::SetLocal(_) | Op::Return => (1, 0, Kind::Safe),
        Op::JumpIfFalseKeep(_) | Op::JumpIfTrueKeep(_) => (1, 1, Kind::Safe),
        Op::Dup => (1, 2, Kind::Safe),
        Op::BinLocalLocal { .. } | Op::BinLocalConst { .. } => (0, 1, Kind::Check),
        Op::IncLocal { .. } | Op::EnsureEnum(_) | Op::MatchArm { .. } => (0, 0, Kind::Check),
        Op::JumpIfFalse(_) => (1, 0, Kind::Check),
        Op::GetField { .. } | Op::Neg | Op::Not | Op::AsBool | Op::AsInt => (1, 1, Kind::Check),
        Op::Add
        | Op::Sub
        | Op::Mul
        | Op::Div
        | Op::Mod
        | Op::Lt
        | Op::LtEq
        | Op::Gt
        | Op::GtEq
        | Op::Eq
        | Op::NotEq
        | Op::BitAnd
        | Op::BitOr
        | Op::BitXor
        | Op::Shr => (2, 1, Kind::Check),
        Op::SetField { .. } => (2, 0, Kind::Write),
        Op::MatchNoArm(_) | Op::Assert { .. } => (0, 0, Kind::Fault),
        Op::ConstStr(_)
        | Op::GetGlobalSlot(_)
        | Op::DefineGlobalSlot(_)
        | Op::SetGlobalSlot(_)
        | Op::GetCaptured(_)
        | Op::Contains
        | Op::Call(_)
        | Op::CallProto { .. }
        | Op::CallMethod { .. }
        | Op::CallHook { .. }
        | Op::CallPrint(_)
        | Op::NewList(_)
        | Op::NewMap(_)
        | Op::NewStruct(..)
        | Op::NewEnum { .. }
        | Op::GetIndex
        | Op::SetIndex
        | Op::Dup2
        | Op::ToStr
        | Op::BuildStr(_)
        | Op::IterInit
        | Op::IterNext { .. }
        | Op::JumpIfProvided(..)
        | Op::ConstBytes(_)
        | Op::LoadBuiltin(_)
        | Op::Shl
        | Op::PopHandler
        | Op::CallStatic { .. }
        | Op::CallStaticDyn { .. }
        | Op::CallBuiltin(..)
        | Op::CallNativeStatic(..)
        | Op::CallPrintSep { .. }
        | Op::DeferCall(_)
        | Op::DeferMethod(..)
        | Op::EnterDeferScope
        | Op::LeaveDeferScope
        | Op::DrainHandlerDefers
        | Op::Drain(_)
        | Op::Try
        | Op::JsonDecode(_)
        | Op::Json(_)
        | Op::ErrorOrigin
        | Op::NewTuple(_)
        | Op::NewSet(_)
        | Op::NewCell
        | Op::CellLoad
        | Op::CellStore
        | Op::MakeFunc(_)
        | Op::MakeFuncIn(_)
        | Op::MakeMethodFunc { .. }
        | Op::MakeCffi(_)
        | Op::MakeClosure(..)
        | Op::SliceRange
        | Op::ToStrFmt(_)
        | Op::ChanRecvOrClosed
        | Op::EnterNursery
        | Op::JoinNursery
        | Op::ReclaimNursery
        | Op::SpawnCall(..)
        | Op::SpawnRecv(..)
        | Op::SpawnBlock(..)
        | Op::NewChannel(_)
        | Op::NewShared
        | Op::NewRwShared
        | Op::NewAtomic
        | Op::NewAtomicInt
        | Op::PushHandler(_)
        | Op::WaitPoll(_)
        | Op::Yield => return None,
    };
    Some(effect)
}

/// The body of `pid` when a call with `argc` arguments (a receiver counts) can inline it. The walk takes
/// each path of the body, and no path has an op that can fail after a write, so nothing runs twice.
fn inline_body(program: &Program, pid: ProtoId, argc: usize) -> Result<InlineBody, Refusal> {
    let proto = &program.protos[pid];
    if proto.is_generator {
        return Err(Refusal::Generator);
    }
    if proto.arity != argc {
        return Err(Refusal::ArgCount);
    }
    let mut ops = BTreeMap::new();
    let mut seen = HashSet::new();
    let mut work = vec![(0usize, 0usize, false)];
    while let Some((ip, depth, mut written)) = work.pop() {
        if !seen.insert((ip, written)) {
            continue;
        }
        let op = &proto.code[ip];
        let (pops, pushes, kind) = effect(op).ok_or(Refusal::Op)?;
        ops.insert(ip, depth);
        if ops.len() > MAX_OPS {
            return Err(Refusal::TooLong);
        }
        if written && kind != Kind::Safe {
            return Err(Refusal::WriteBeforeCheck);
        }
        written |= kind == Kind::Write;
        if kind == Kind::Fault || matches!(op, Op::Return) {
            continue;
        }
        let depth = depth - pops + pushes;
        let mut back = false;
        op.jump_targets(|t| {
            back |= t <= ip;
            work.push((t, depth, written));
        });
        if back {
            return Err(Refusal::Loop);
        }
        if !matches!(op, Op::Jump(_)) {
            work.push((ip + 1, depth, written));
        }
    }
    Ok(InlineBody { pid, ops })
}

/// The body the call `op` inlines, when it is a call of a small function.
pub(super) fn inline_callee(program: &Program, op: &Op) -> Option<InlineBody> {
    let Op::CallProto { proto, argc } = op else {
        return None;
    };
    inline_body(program, *proto, *argc).ok()
}

/// The bodies a call of `method` inlines: every implementor the method table names, at most
/// [`METHOD_WAYS`]. `None` keeps the site on the generic helper path.
pub(in crate::vm) fn inline_implementors(
    program: &Program,
    method: MethodId,
    argc: usize,
) -> Option<Vec<InlineBody>> {
    let pids = program.methods.implementors(method)?;
    if pids.len() > METHOD_WAYS {
        return None;
    }
    pids.iter()
        .map(|&pid| inline_body(program, pid, argc + 1).ok())
        .collect()
}

#[cfg(test)]
impl InlineBody {
    /// The body's ops, in code order.
    fn code<'p>(&self, program: &'p Program) -> impl Iterator<Item = &'p Op> {
        let code = &program.protos[self.pid].code;
        self.ops.keys().map(move |&ip| &code[ip])
    }
}

/// Whether the call `op` is lowered as its body: a function's, or a method's on each shape.
pub(super) fn is_inlined(program: &Program, op: &Op) -> bool {
    if let Op::CallMethod { method, argc, .. } = op {
        return inline_implementors(program, *method, *argc).is_some();
    }
    inline_callee(program, op).is_some()
}

/// The state while an inlined body is lowered. A slot and an operand that a jump carries are variables:
/// Cranelift makes the block parameters.
pub(super) struct Inlined {
    slots: Vec<Variable>,
    operands: Vec<Variable>,
    /// Where a check that fails goes: it leaves at the call.
    fail: Block,
}

impl Inlined {
    pub(super) fn slot(&self, slot: usize) -> Variable {
        self.slots[slot]
    }

    /// The operand `depth` places above the bottom of the body's stack.
    pub(super) fn operand(&self, depth: usize) -> Variable {
        self.operands[depth]
    }

    pub(super) fn fail(&self) -> Block {
        self.fail
    }
}

impl Lower<'_, '_> {
    /// Lower a call of a small function as its body.
    pub(super) fn lower_call_inline(
        &mut self,
        body: &InlineBody,
        argc: usize,
        ip: usize,
        span: Span,
    ) -> Result<(), ()> {
        self.lower_call_checks(ip, span);
        let mut args: Vec<Word> = (0..argc).map(|_| self.pop()).collect();
        args.reverse();
        let below = mem::take(&mut self.vst);
        let (join, fail) = self.inline_blocks();
        self.lower_inline_body(body, &args, join, fail)?;
        self.leave_at_call(fail, ip);
        self.bcx.switch_to_block(join);
        self.vst = below;
        self.vst.push(self.bcx.block_params(join)[0]);
        self.rejoin(ip);
        Ok(())
    }

    /// The call at `ip` gave its result, the last operand. The interpreter comes back here too after it made
    /// the call, with every operand on `vm.stack`: take off the ones this run keeps in SSA.
    fn rejoin(&mut self, ip: usize) {
        let Some(&back) = self.rejoins.get(&(ip + 1)) else {
            return;
        };
        for depth in 0..self.vst.len() {
            self.vst[depth] = self.word(self.vst[depth]);
        }
        let next = self.bcx.create_block();
        self.bcx.append_block_param(next, types::I64);
        for _ in &self.vst {
            self.bcx.append_block_param(next, types::I64);
        }
        let words = |base: Word, vst: &[Word]| -> Vec<_> {
            std::iter::once(&base)
                .chain(vst)
                .map(|&w| barg(w))
                .collect()
        };
        let args = words(self.slot_base, &self.vst);
        self.bcx.ins().jump(next, &args);
        self.bcx.switch_to_block(back);
        let pop = declare(self.module, self.bcx, self.helpers.pop_bits);
        let mut vst = Vec::new();
        for _ in &self.vst {
            let call = self.bcx.ins().call(pop, &[self.vm, self.floor]);
            vst.push(self.bcx.inst_results(call)[0]);
        }
        vst.reverse();
        let args = words(self.bcx.block_params(back)[0], &vst);
        self.bcx.ins().jump(next, &args);
        self.bcx.switch_to_block(next);
        self.slot_base = self.bcx.block_params(next)[0];
        self.vst = self.bcx.block_params(next)[1..].to_vec();
        self.start_run(ip + 1);
    }

    /// Where an inlined body goes with its result, and where it goes when a check fails.
    fn inline_blocks(&mut self) -> (Block, Block) {
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);
        (join, self.cold_block())
    }

    /// Fill `fail`: the interpreter runs the call at `ip`, with the operands it had there.
    fn leave_at_call(&mut self, fail: Block, ip: usize) {
        self.bcx.switch_to_block(fail);
        self.restore_entry();
        self.bail_now(ip);
    }

    /// What `run_compiled` checks before a body runs, for a call that has no frame. A quiet call costs a
    /// few loads; else `host_inline_call` does the whole check with the call's operands on `vm.stack`.
    fn lower_call_checks(&mut self, ip: usize, span: Span) {
        let slow = self.cold_block();
        let cont = self.bcx.create_block();
        self.bcx.append_block_param(cont, types::I64);
        call_poll(self.bcx, self.vm, slow);
        self.bcx.ins().jump(cont, &[barg(self.slot_base)]);
        self.bcx.switch_to_block(slow);
        self.restore_entry();
        let f = declare(self.module, self.bcx, self.helpers.inline_call);
        let mut args = vec![self.vm];
        for n in [
            span.line as usize,
            span.col as usize,
            span.file as usize,
            ip,
        ] {
            args.push(self.bcx.ins().iconst(types::I64, n as i64));
        }
        let call = self.bcx.ins().call(f, &args);
        let status = self.bcx.inst_results(call)[0];
        self.finish_synced_status(status, ip);
        self.take_back(self.vst.clone());
        self.bcx.ins().jump(cont, &[barg(self.slot_base)]);
        self.bcx.switch_to_block(cont);
        self.slot_base = self.bcx.block_params(cont)[0];
    }

    /// Lower `body` with `args` in its first slots. Each `Return` goes to `join` with the result, and
    /// each check that fails goes to `fail`. The builder is left with no open block.
    fn lower_inline_body(
        &mut self,
        body: &InlineBody,
        args: &[Word],
        join: Block,
        fail: Block,
    ) -> Result<(), ()> {
        let proto = &self.program.protos[body.pid];
        let deepest = body.ops.values().max().copied().unwrap_or(0);
        let slots: Vec<Variable> = (0..proto.n_slots)
            .map(|_| self.bcx.declare_var(types::I64))
            .collect();
        let operands = (0..deepest)
            .map(|_| self.bcx.declare_var(types::I64))
            .collect();
        let nil = Value::nil().to_bits() as i64;
        let nil = self.bcx.ins().iconst(types::I64, nil);
        let values = args.iter().copied().chain(std::iter::repeat(nil));
        for (&var, value) in slots.iter().zip(values) {
            self.bcx.def_var(var, value);
        }
        // As in `Jit::compile`: a run starts at a jump target and after a conditional jump.
        let mut blocks = HashMap::new();
        for &ip in body.ops.keys() {
            let op = &proto.code[ip];
            let mut start = |ip: usize| {
                blocks.entry(ip).or_insert_with(|| {
                    let block = self.bcx.create_block();
                    self.bcx.append_block_param(block, types::I64);
                    block
                });
            };
            op.jump_targets(&mut start);
            if matches!(
                op,
                Op::JumpIfFalse(_) | Op::JumpIfFalseKeep(_) | Op::JumpIfTrueKeep(_)
            ) {
                start(ip + 1);
            }
        }
        let caller = (mem::replace(&mut self.blocks, blocks), self.slot_base);
        self.vst.clear();
        self.inline = Some(Inlined {
            slots,
            operands,
            fail,
        });
        let mut open = true;
        for (&ip, &depth) in &body.ops {
            if let Some(&block) = self.blocks.get(&ip) {
                if open {
                    self.sync();
                    self.bcx.ins().jump(block, &[barg(self.slot_base)]);
                }
                self.bcx.switch_to_block(block);
                self.slot_base = self.bcx.block_params(block)[0];
                let inline = self.inline.as_ref().expect("a body is lowered");
                self.vst = (0..depth)
                    .map(|d| self.bcx.use_var(inline.operand(d)))
                    .collect();
            }
            if matches!(proto.code[ip], Op::Return) {
                let word = self.pop();
                self.bcx.ins().jump(join, &[barg(word)]);
                self.terminated = true;
            } else {
                self.lower_op(&proto.code[ip], ip, proto.lines[ip])?;
            }
            open = !mem::take(&mut self.terminated);
        }
        self.inline = None;
        (self.blocks, self.slot_base) = caller;
        Ok(())
    }

    /// Inline each implementor's body behind a compare of the receiver's method with it. The dispatch
    /// helper resolves the receiver's method (site cache, arity, budget, GC poll) and writes its proto and
    /// the receiver's stack index. A receiver of another shape leaves at the call.
    pub(super) fn lower_method_inline(
        &mut self,
        method: MethodId,
        argc: usize,
        ic: u32,
        ip: usize,
        span: Span,
        bodies: &[InlineBody],
    ) -> Result<(), ()> {
        self.sync();
        // The operands stay on `vm.stack` until the body ends, so a check that fails has none to restore.
        self.entry_vst.clear();
        let f = declare(self.module, self.bcx, self.helpers.method_dispatch);
        let slot = StackSlotData::new(StackSlotKind::ExplicitSlot, 16, 3);
        let slot = self.bcx.create_sized_stack_slot(slot);
        let out = self.bcx.ins().stack_addr(types::I64, slot, 0);
        let mut words = vec![self.vm];
        for n in [
            method.0 as usize,
            argc,
            ic as usize,
            span.line as usize,
            span.col as usize,
            span.file as usize,
            ip,
        ] {
            words.push(self.bcx.ins().iconst(types::I64, n as i64));
        }
        words.push(out);
        let call = self.bcx.ins().call(f, &words);
        let status = self.bcx.inst_results(call)[0];
        self.finish_synced_status(status, ip);

        let pid = self.load(types::I64, (out, 0));
        let at = self.load(types::I64, (out, 8));
        let off = self.bcx.ins().isub(at, self.base);
        let off = self.bcx.ins().ishl_imm_s(off, 3);
        let first = self.bcx.ins().iadd(self.slot_base, off);
        let args: Vec<Word> = (0..=argc as i32)
            .map(|k| self.load(types::I64, (first, k * 8)))
            .collect();
        let (join, fail) = self.inline_blocks();
        for body in bodies {
            let (arm, next) = (self.bcx.create_block(), self.bcx.create_block());
            let hit = self
                .bcx
                .ins()
                .icmp_imm_s(IntCC::Equal, pid, body.pid as i64);
            self.bcx.ins().brif(hit, arm, &[], next, &[]);
            self.bcx.switch_to_block(arm);
            self.lower_inline_body(body, &args, join, fail)?;
            self.bcx.switch_to_block(next);
        }
        self.bcx.ins().jump(fail, &[]);
        self.leave_at_call(fail, ip);
        self.bcx.switch_to_block(join);
        let f = declare(self.module, self.bcx, self.helpers.truncate);
        self.bcx.ins().call(f, &[self.vm, at]);
        self.vst = vec![self.bcx.block_params(join)[0]];
        self.rejoin(ip);
        Ok(())
    }
}

#[cfg(test)]
#[path = "jit_inline_report.rs"]
mod report;
