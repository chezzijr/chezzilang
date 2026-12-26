//! Which protos and ops the JIT takes: the control flow of a body, the class of each op, where an
//! interpreted frame goes back into compiled code, and the small pure bodies it inlines (`feature = "jit"`). The lowering itself is in `jit.rs`.

use super::jit::{DIRECT, METHOD_WAYS};
use super::*;
use crate::base::builtin::Builtin;
use crate::base::hooks::Hook;
use crate::base::method_table::MethodId;
use crate::base::op::Proto;
use std::collections::HashSet;

/// The reachable instruction indices from 0, or `None` when the shape is not eligible: an
/// out-of-range jump target, a backward jump that is not a plain `Jump`, a fall-off, or an empty body.
/// A backward `Jump` is a loop back-edge; its edge is lowered to a safepoint (`back_edge_poll`). The
/// compiler patches every other jump forward (loops branch with a backward `Jump`), so a backward one
/// is a shape no lowering needs to survive: a `YIELD` resume at a backward `JumpIfFalse` would land on
/// the false target with the condition already popped.
pub(super) fn reachable_ips(proto: &Proto) -> Option<HashSet<usize>> {
    if proto.is_generator || proto.code.is_empty() {
        return None;
    }
    let code = &proto.code;
    let mut seen = HashSet::new();
    let mut work = vec![0usize];
    while let Some(ip) = work.pop() {
        if ip >= code.len() {
            return None;
        }
        if !seen.insert(ip) {
            continue;
        }
        let op = &code[ip];
        let is_jump = matches!(op, Op::Jump(_));
        let mut eligible = true;
        op.jump_targets(|t| {
            eligible &= is_jump || t > ip;
            work.push(t);
        });
        if !eligible {
            return None;
        }
        if !is_jump && !matches!(op, Op::Return) {
            work.push(ip + 1);
        }
    }
    Some(seen)
}

/// The index of `proto`'s terminal `Return` when `proto` is a small pure straight-line body this
/// JIT can inline into a caller, else `None`. The body's slots are exactly the receiver and
/// arguments (`n_slots == arity == argc_total`), its reachable body is at most eight ops through
/// the first `Return` (a method proto may carry unreachable panic ops after it), and every op is a
/// literal, a parameter read, a field read or an int stack binop/compare. A depth simulation from 0
/// proves every op has its operands and the terminal `Return` leaves exactly one value.
fn inline_body_end(proto: &Proto, argc_total: usize) -> Option<usize> {
    if proto.is_generator || proto.n_slots != proto.arity || proto.arity != argc_total {
        return None;
    }
    let end = proto.code.iter().position(|op| matches!(op, Op::Return))?;
    // The cap counts the body through its `Return`; dead ops after it are not part of the body.
    if end + 1 > 8 {
        return None;
    }
    let mut depth: i64 = 0;
    for op in &proto.code[..=end] {
        if let Op::ConstInt(n) = op {
            if !(Value::INT_MIN_INLINE..=Value::INT_MAX_INLINE).contains(n) {
                return None;
            }
            depth += 1;
            continue;
        }
        if let Op::GetLocal(slot) = op {
            if *slot >= proto.arity {
                return None;
            }
            depth += 1;
            continue;
        }
        if matches!(op, Op::GetField { .. }) {
            if depth < 1 {
                return None;
            }
            continue;
        }
        if matches!(
            op,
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
        ) {
            if depth < 2 {
                return None;
            }
            depth -= 1;
            continue;
        }
        if matches!(op, Op::Return) {
            if depth != 1 {
                return None;
            }
            continue;
        }
        // Any op outside the set (a call, a jump, a store, a print, a heap write, …) refuses.
        return None;
    }
    Some(end)
}

/// The static implementor set of `method` when every body is a small pure straight-line function of
/// the call's arguments: at most [`METHOD_WAYS`] distinct protos, each with `n_slots == arity` (so the
/// receiver and arguments are the whole slot file) and an eligible op set. Each pid is paired with its
/// terminal `Return` index ([`inline_body_end`]), so the arm loop never re-checks eligibility. `None`
/// means the site keeps the generic helper path.
pub(super) fn inline_implementors(
    program: &Program,
    method: MethodId,
    argc: usize,
) -> Option<Vec<(ProtoId, usize)>> {
    let pids = program.methods.implementors(method)?;
    if pids.len() > METHOD_WAYS {
        return None;
    }
    pids.iter()
        .map(|&pid| inline_body_end(&program.protos[pid], argc + 1).map(|end| (pid, end)))
        .collect()
}

/// A method call that is not inlined. Its helper exits for many receivers (a mutating method, a
/// channel), so a block starts after it and the frame goes back in there.
pub(super) fn helper_method(program: &Program, op: &Op) -> bool {
    if let Op::CallMethod { method, argc, .. } = op {
        return inline_implementors(program, *method, *argc).is_none();
    }
    matches!(op, Op::CallHook { .. })
}

/// How the JIT handles an op.
pub(super) enum OpClass {
    /// Lowered to machine code or a helper call. It may still deopt on an operand it does not take.
    Native,
    /// A planned exit: the interpreter runs this one op, then the frame goes back into compiled code
    /// ([`resume_points`]).
    Interpreted,
    /// Keeps its whole proto out of compiled code.
    Refused,
}

pub(super) fn op_class(op: &Op) -> OpClass {
    match op {
        Op::ConstInt(_)
        | Op::ConstFloat(_)
        | Op::ConstStr(_)
        | Op::True
        | Op::False
        | Op::Nil
        | Op::Pop
        | Op::GetLocal(_)
        | Op::SetLocal(_)
        | Op::GetGlobalSlot(_)
        | Op::DefineGlobalSlot(_)
        | Op::SetGlobalSlot(_)
        | Op::GetCaptured(_)
        | Op::Add
        | Op::Sub
        | Op::Mul
        | Op::Div
        | Op::Mod
        | Op::Neg
        | Op::Not
        | Op::Lt
        | Op::LtEq
        | Op::Gt
        | Op::GtEq
        | Op::Eq
        | Op::NotEq
        | Op::BitAnd
        | Op::BitOr
        | Op::BitXor
        | Op::Shr
        | Op::AsBool
        | Op::AsInt
        | Op::BinLocalLocal { .. }
        | Op::BinLocalConst { .. }
        | Op::IncLocal { .. }
        | Op::Call(_)
        | Op::CallProto { .. }
        | Op::CallMethod { .. }
        | Op::CallHook { .. }
        | Op::CallPrint(_)
        | Op::Return
        | Op::NewList(_)
        | Op::NewMap(_)
        | Op::NewStruct(..)
        | Op::NewEnum { .. }
        | Op::GetField { .. }
        | Op::GetIndex
        | Op::SetField { .. }
        | Op::SetIndex
        | Op::Dup
        | Op::Dup2
        | Op::ToStr
        | Op::BuildStr(_)
        | Op::ListClone
        | Op::ArrLen
        | Op::HasNextHook
        | Op::IsGenerator
        | Op::IsCursor
        | Op::IterableToCursor
        | Op::IsChannel
        | Op::Jump(_)
        | Op::JumpIfFalse(_)
        | Op::JumpIfFalseKeep(_)
        | Op::JumpIfTrueKeep(_)
        | Op::JumpIfProvided(..) => OpClass::Native,
        Op::ConstBytes(_)
        | Op::Assert { .. }
        | Op::LoadBuiltin(_)
        | Op::Shl
        | Op::Contains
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
        | Op::MatchNoArm(_)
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
        | Op::WaitPoll(_) => OpClass::Interpreted,
        // They read the object with no helper.
        Op::EnsureEnum(_) | Op::MatchArm { .. } => {
            if DIRECT {
                OpClass::Native
            } else {
                OpClass::Interpreted
            }
        }
        // A generator's frame leaves and comes back by value.
        Op::Yield => OpClass::Refused,
    }
}

/// `table[ip]`: where a frame that the interpreter runs at `ip` goes back into compiled code, or
/// [`NO_RESUME`]. That is `ip` itself when a compiled block starts there, and past an interpreted op
/// the point after it. An op in the middle of a block has none: the values of that block would have to
/// be on the operand stack.
pub(super) fn resume_points(proto: &Proto, starts: &[usize]) -> Box<[usize]> {
    let mut table = vec![NO_RESUME; proto.code.len() + 1];
    for (ip, op) in proto.code.iter().enumerate().rev() {
        table[ip] = match op_class(op) {
            OpClass::Native if starts.binary_search(&ip).is_ok() => ip,
            // A `Pop` inside a block drops a method's result; the block after it is the point.
            OpClass::Native if matches!(op, Op::Pop) => table[ip + 1],
            OpClass::Interpreted => table[ip + 1],
            OpClass::Native | OpClass::Refused => NO_RESUME,
        };
    }
    table.into_boxed_slice()
}

/// Whether a body needs a `CallFrame` of its own, so it is never direct-called: it reads the frame, or
/// a direct call would reach an [`OpClass::Interpreted`] op and leave compiled code there each time. The lazy steps of a `for` do not count (a list never reaches them), nor does an
/// op that only faults.
pub(super) fn needs_frame(program: &Program, proto: &Proto) -> bool {
    let mut seen = HashSet::new();
    let mut work = vec![0usize];
    while let Some(ip) = work.pop() {
        if ip >= proto.code.len() || !seen.insert(ip) {
            continue;
        }
        let op = &proto.code[ip];
        if matches!(op, Op::GetCaptured(_)) {
            return true;
        }
        if let Op::CallMethod { method, .. } | Op::CallHook { method, .. } = op
            && program.methods.name(*method) == Hook::Next.method()
        {
            continue;
        }
        if matches!(
            op,
            Op::ChanRecvOrClosed
                | Op::Assert { .. }
                | Op::MatchNoArm(_)
                | Op::CallBuiltin(Builtin::Panic, _)
        ) {
            continue;
        }
        if matches!(op_class(op), OpClass::Interpreted) {
            return true;
        }
        op.jump_targets(|t| work.push(t));
        if !matches!(op, Op::Jump(_) | Op::Return) {
            work.push(ip + 1);
        }
    }
    false
}

/// Whether the body can leave a `defer` or a `parallel` block to its `return`. The compiled return
/// runs neither, so such a body returns through the interpreter.
pub(super) fn returns_interpreted(proto: &Proto) -> bool {
    proto.code.iter().any(|op| {
        matches!(
            op,
            Op::DeferCall(_) | Op::DeferMethod(..) | Op::EnterNursery
        )
    })
}
