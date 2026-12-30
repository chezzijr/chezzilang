//! Which protos and ops the JIT takes: the control flow of a body, the class of each op, where an
//! interpreted frame goes back into compiled code (`feature = "jit"`). The lowering itself is in `jit.rs`.

use super::jit::{DIRECT, inline_implementors};
use super::*;
use crate::base::builtin::Builtin;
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
        | Op::Contains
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
        | Op::NewTuple(_)
        | Op::GetField { .. }
        | Op::GetIndex
        | Op::SetField { .. }
        | Op::SetIndex
        | Op::Dup
        | Op::Dup2
        | Op::ToStr
        | Op::BuildStr(_)
        | Op::IterInit
        | Op::IterNext { .. }
        | Op::Jump(_)
        | Op::JumpIfFalse(_)
        | Op::JumpIfFalseKeep(_)
        | Op::JumpIfTrueKeep(_)
        | Op::JumpIfProvided(..) => OpClass::Native,
        Op::ConstBytes(_)
        | Op::Assert { .. }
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
        | Op::JsonDecode(_)
        | Op::Json(_)
        | Op::ErrorOrigin
        | Op::RangeCursor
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
        Op::EnsureEnum(_) | Op::MatchArm { .. } | Op::Try => {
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
            // A `Pop` or a `SetLocal` inside a block takes a method's result or a `for` step's item; the
            // block after it is the point.
            OpClass::Native if matches!(op, Op::Pop | Op::SetLocal(_)) => table[ip + 1],
            OpClass::Interpreted => table[ip + 1],
            OpClass::Native | OpClass::Refused => NO_RESUME,
        };
    }
    table.into_boxed_slice()
}

/// Whether a body needs a `CallFrame` of its own, so it is never direct-called: it reads the frame, or
/// a direct call would reach an [`OpClass::Interpreted`] op and leave compiled code there each time. An op
/// that only faults does not count.
pub(super) fn needs_frame(proto: &Proto) -> bool {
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
        if matches!(
            op,
            Op::Assert { .. } | Op::MatchNoArm(_) | Op::CallBuiltin(Builtin::Panic, _)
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
