//! Which locals hold a number at a block start of compiled code (`feature = "jit"`).
//!
//! One forward pass over the reachable ops of a proto with a loop. A fact holds on every path inside
//! compiled code; an entry from the interpreter tests it (`Jit::compile`'s entry stubs), and hands the frame
//! back when it does not hold. So a wrong claim costs speed and never a wrong value. A claim is still made
//! only where the program's types prove it: `x * 2` is a float for a float `x`, so its result is no `Int`,
//! while `t += x` keeps the type of `t`.

use crate::base::op::{BinKind, Op, Proto};
use std::collections::{HashMap, HashSet};

/// The kind of a number.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Num {
    Int,
    Float,
}

/// The slots that hold a known number at each block start and are read after it, in slot order.
pub(super) type Facts = HashMap<usize, Vec<(usize, Num)>>;

/// The most facts of one function, over all its block starts. Each is a live register at its block, and
/// register allocation is slower than linear in them: 50 locals and 500 `if`s compiled for 8 seconds.
pub(super) const MAX_FACTS: usize = 1000;

/// An operand whose kind compiled code knows after the op that made it.
#[derive(Clone, Copy, Debug)]
struct Operand {
    num: Num,
    /// Also the kind for operands that make the op leave compiled code.
    sure: bool,
    /// The local that the number is made from.
    of: Option<usize>,
}

/// What is known at one point of a run. The lowering steps one along with its ops, so it never knows a local
/// that this pass does not.
#[derive(Clone)]
pub(super) struct State {
    slots: Vec<Option<Num>>,
    /// The operands of this run, `None` for an unknown one. Below them everything is unknown.
    stack: Vec<Option<Operand>>,
    /// The locals that the last op used the kind of, and those that it wrote.
    used: Vec<usize>,
    written: Vec<usize>,
}

impl State {
    /// The state where the run at `ip` begins.
    pub(super) fn at(facts: &Facts, ip: usize, n_slots: usize) -> State {
        let mut slots = vec![None; n_slots];
        for &(slot, num) in facts.get(&ip).into_iter().flatten() {
            slots[slot] = Some(num);
        }
        State::new(slots)
    }

    fn new(slots: Vec<Option<Num>>) -> State {
        State {
            slots,
            stack: Vec::new(),
            used: Vec::new(),
            written: Vec::new(),
        }
    }

    pub(super) fn slot(&self, slot: usize) -> Option<Num> {
        self.slots[slot]
    }

    pub(super) fn n_slots(&self) -> usize {
        self.slots.len()
    }

    /// The slots with a known number.
    pub(super) fn known(&self) -> impl Iterator<Item = (usize, Num)> {
        let slots = self.slots.iter().enumerate();
        slots.filter_map(|(slot, num)| num.map(|num| (slot, num)))
    }

    fn pop(&mut self) -> Option<Operand> {
        self.stack.pop().flatten()
    }

    /// An op with `pops` operands and one result of no known kind.
    fn unknown(&mut self, pops: usize) {
        for _ in 0..pops {
            self.pop();
        }
        self.stack.push(None);
    }

    fn constant(&mut self, num: Num) {
        self.stack.push(Some(Operand {
            num,
            sure: true,
            of: None,
        }));
    }

    fn write(&mut self, slot: usize, num: Option<Num>) {
        self.slots[slot] = num;
        self.written.push(slot);
    }

    fn local(&mut self, slot: usize) -> Option<Operand> {
        self.used.push(slot);
        self.slots[slot].map(|num| Operand {
            num,
            sure: true,
            of: Some(slot),
        })
    }

    /// The result of `l kind r`: what the lowering guarantees where it does not leave compiled code.
    fn binary(&mut self, l: Option<Operand>, r: Option<Operand>, kind: BinKind) {
        let compare = match kind {
            BinKind::Lt | BinKind::LtEq | BinKind::Gt | BinKind::GtEq => true,
            BinKind::Add | BinKind::Sub | BinKind::Mul | BinKind::Div | BinKind::Mod => false,
        };
        let num = match (l.map(|l| l.num), r.map(|r| r.num)) {
            _ if compare => None,
            // An int and a float give a float.
            (Some(a), Some(b)) => Some(if a == b { a } else { Num::Float }),
            (a, b) => a.or(b),
        }
        // `%` on floats leaves compiled code.
        .filter(|&num| kind != BinKind::Mod || num == Num::Int);
        self.stack.push(num.map(|num| {
            // The local whose type the result has.
            let of = |v: Option<Operand>| v.filter(|v| v.num == num).and_then(|v| v.of);
            Operand {
                num,
                sure: l.is_some_and(|l| l.sure) && r.is_some_and(|r| r.sure),
                of: of(l).or(of(r)),
            }
        }));
    }
}

/// The effect of `op` on `state`. The one place that says which op uses the kind of a slot, which one writes
/// a slot and what it leaves there.
pub(super) fn step(op: &Op, state: &mut State) {
    state.used.clear();
    state.written.clear();
    match op {
        Op::ConstInt(_) => state.constant(Num::Int),
        Op::ConstFloat(_) => state.constant(Num::Float),
        Op::GetLocal(slot) => {
            let value = state.local(*slot);
            state.stack.push(value);
        }
        Op::SetLocal(slot) => {
            let value = state.pop();
            // An assignment keeps the type of its local, so `t += x` is sure when `t` was known.
            let kept = |v: &Operand| v.of == Some(*slot) && state.slots[*slot] == Some(v.num);
            let num = value.filter(|v| v.sure || kept(v)).map(|v| v.num);
            state.write(*slot, num);
        }
        // The sum has the type of the local.
        Op::IncLocal { slot, .. } => {
            state.local(*slot);
            state.write(*slot, state.slots[*slot]);
        }
        Op::BinLocalConst { slot, kind, .. } => {
            let r = Operand {
                num: Num::Int,
                sure: true,
                of: None,
            };
            let l = state.local(*slot);
            state.binary(l, Some(r), *kind);
        }
        Op::BinLocalLocal { a, b, kind } => {
            let (l, r) = (state.local(*a), state.local(*b));
            state.binary(l, r, *kind);
        }
        Op::Add => two(state, BinKind::Add),
        Op::Sub => two(state, BinKind::Sub),
        Op::Mul => two(state, BinKind::Mul),
        Op::Div => two(state, BinKind::Div),
        Op::Mod => two(state, BinKind::Mod),
        Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shr => {
            // Two ints or a deopt, as `%`.
            two(state, BinKind::Mod);
        }
        Op::Neg => {
            let value = state.pop();
            state.stack.push(value);
        }
        Op::AsInt => {
            let of = state.pop().and_then(|v| v.of);
            state.stack.push(Some(Operand {
                num: Num::Int,
                sure: true,
                of,
            }));
        }
        Op::Lt
        | Op::LtEq
        | Op::Gt
        | Op::GtEq
        | Op::Eq
        | Op::NotEq
        | Op::Contains
        | Op::GetIndex => state.unknown(2),
        Op::Not | Op::AsBool | Op::GetField { .. } | Op::Try => state.unknown(1),
        Op::True | Op::False | Op::Nil | Op::GetGlobalSlot(_) | Op::GetCaptured(_) => {
            state.unknown(0);
        }
        Op::NewEnum { argc, .. } | Op::NewTuple(argc) => state.unknown(*argc),
        Op::Pop | Op::DefineGlobalSlot(_) | Op::SetGlobalSlot(_) => {
            state.pop();
        }
        Op::SetField { .. } => {
            state.pop();
            state.pop();
        }
        Op::SetIndex => {
            state.pop();
            state.pop();
            state.pop();
        }
        Op::Dup => {
            let a = state.pop();
            state.stack.extend([a, a]);
        }
        Op::Dup2 => {
            let b = state.pop();
            let a = state.pop();
            state.stack.extend([a, b, a, b]);
        }
        Op::MatchArm {
            nbind, bind_start, ..
        } => {
            state.stack.clear();
            for slot in *bind_start..bind_start + nbind {
                state.write(slot, None);
            }
        }
        Op::EnsureEnum(_) => {}
        // They put their operands on `vm.stack`, or the interpreter runs them.
        Op::ConstStr(_)
        | Op::ConstBytes(_)
        | Op::Assert { .. }
        | Op::LoadBuiltin(_)
        | Op::Shl
        | Op::Jump(_)
        | Op::JumpIfFalse(_)
        | Op::JumpIfFalseKeep(_)
        | Op::JumpIfTrueKeep(_)
        | Op::JumpIfProvided(..)
        | Op::PushHandler(_)
        | Op::PopHandler
        | Op::Call(_)
        | Op::CallProto { .. }
        | Op::CallMethod { .. }
        | Op::CallHook { .. }
        | Op::CallStatic { .. }
        | Op::CallStaticDyn { .. }
        | Op::CallBuiltin(..)
        | Op::CallNativeStatic(..)
        | Op::CallPrint(_)
        | Op::CallPrintSep { .. }
        | Op::Return
        | Op::Yield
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
        | Op::NewList(_)
        | Op::NewMap(_)
        | Op::NewSet(_)
        | Op::NewStruct(..)
        | Op::NewCell
        | Op::CellLoad
        | Op::CellStore
        | Op::MakeFunc(_)
        | Op::MakeFuncIn(_)
        | Op::MakeMethodFunc { .. }
        | Op::MakeCffi(_)
        | Op::MakeClosure(..)
        | Op::SliceRange
        | Op::ToStr
        | Op::ToStrFmt(_)
        | Op::BuildStr(_)
        | Op::IterInit
        | Op::IterNext { .. }
        | Op::ChanRecvOrClosed
        | Op::MatchNoArm(_)
        | Op::EnterNursery
        | Op::JoinNursery
        | Op::ReclaimNursery
        | Op::SpawnCall(..)
        | Op::SpawnRecv(..)
        | Op::SpawnBlock(..)
        | Op::WaitPoll(_)
        | Op::NewChannel(_)
        | Op::NewShared
        | Op::NewRwShared
        | Op::NewAtomic
        | Op::NewAtomicInt => state.stack.clear(),
    }
}

fn two(state: &mut State, kind: BinKind) {
    let r = state.pop();
    let l = state.pop();
    state.binary(l, r, kind);
}

/// Each op after `ip` in the control flow.
pub(super) fn successors(op: &Op, ip: usize, mut visit: impl FnMut(usize)) {
    op.jump_targets(&mut visit);
    if !matches!(op, Op::Jump(_) | Op::Return) {
        visit(ip + 1);
    }
}

/// The facts at each of `starts`, or none for a proto with no loop. `reachable` holds every op that `starts`
/// leads to. Over [`MAX_FACTS`], the locals keep theirs in the order of their reads in loops, while they fit.
pub(super) fn facts(proto: &Proto, reachable: &HashSet<usize>, starts: &[usize]) -> Facts {
    let mut ips: Vec<usize> = reachable.iter().copied().collect();
    ips.sort_unstable();
    let loops = |&ip: &usize| matches!(proto.code[ip], Op::Jump(t) if t <= ip);
    if !ips.iter().any(loops) {
        return Facts::new();
    }
    let live = live(proto, &ips);
    let all = facts_of(proto, reachable, starts, &live, &vec![true; proto.n_slots]);
    let mut counts = vec![0; proto.n_slots];
    for &(slot, _) in all.values().flatten() {
        counts[slot] += 1;
    }
    if counts.iter().sum::<usize>() <= MAX_FACTS {
        return all;
    }
    let reads = loop_reads(proto, &ips);
    let mut slots: Vec<usize> = (0..proto.n_slots).filter(|&s| counts[s] > 0).collect();
    slots.sort_by_key(|&slot| std::cmp::Reverse(reads[slot]));
    let mut tracked = vec![false; proto.n_slots];
    let mut left = MAX_FACTS;
    for slot in slots {
        if counts[slot] > left {
            continue;
        }
        left -= counts[slot];
        tracked[slot] = true;
    }
    // Again, for a fact can rest on the one of a local that has none now.
    facts_of(proto, reachable, starts, &live, &tracked)
}

/// [`facts`] of the `tracked` slots.
fn facts_of(
    proto: &Proto,
    reachable: &HashSet<usize>,
    starts: &[usize],
    live: &HashMap<usize, HashSet<usize>>,
    tracked: &[bool],
) -> Facts {
    let is_start = |ip: usize| starts.binary_search(&ip).is_ok();
    // The state at each start; a slot only goes from known to unknown, so this ends.
    let mut at: HashMap<usize, Vec<Option<Num>>> = HashMap::new();
    at.insert(0, vec![None; proto.n_slots]);
    let mut work = vec![0];
    while let Some(start) = work.pop() {
        let mut state = State::new(at[&start].clone());
        let mut ip = start;
        loop {
            let op = &proto.code[ip];
            step(op, &mut state);
            let mut on = false;
            let known = |state: &State| -> Vec<Option<Num>> {
                let slots = state.slots.iter().zip(tracked);
                slots.map(|(num, &on)| num.filter(|_| on)).collect()
            };
            successors(op, ip, |t| {
                if !is_start(t) {
                    // The next op of the same run.
                    on |= t == ip + 1 && reachable.contains(&t);
                    return;
                }
                let changed = match at.get_mut(&t) {
                    None => {
                        at.insert(t, known(&state));
                        true
                    }
                    Some(old) => {
                        let mut changed = false;
                        for (old, new) in old.iter_mut().zip(&state.slots) {
                            if old.is_some() && old != new {
                                *old = None;
                                changed = true;
                            }
                        }
                        changed
                    }
                };
                if changed {
                    work.push(t);
                }
            });
            if !on {
                break;
            }
            ip += 1;
        }
    }
    at.into_iter()
        .map(|(start, slots)| {
            let state = State::new(slots);
            let read = state
                .known()
                .filter(|(slot, _)| live[&start].contains(slot));
            (start, read.collect())
        })
        .collect()
}

/// How often loops read each slot: an op counts 8 times more for each loop around it.
fn loop_reads(proto: &Proto, ips: &[usize]) -> Vec<u64> {
    let mut depth = vec![0u32; proto.code.len()];
    for &ip in ips {
        if let Op::Jump(t) = proto.code[ip]
            && t <= ip
        {
            depth[t..=ip].iter_mut().for_each(|d| *d += 1);
        }
    }
    let mut count = vec![0u64; proto.n_slots];
    let mut state = State::new(vec![None; proto.n_slots]);
    for &ip in ips {
        step(&proto.code[ip], &mut state);
        for &slot in &state.used {
            count[slot] += 1 << (3 * depth[ip].min(10));
        }
    }
    count
}

/// The slots whose kind each op, or one after it, uses before a write.
fn live(proto: &Proto, ips: &[usize]) -> HashMap<usize, HashSet<usize>> {
    let mut live: HashMap<usize, HashSet<usize>> =
        ips.iter().map(|&ip| (ip, HashSet::new())).collect();
    let mut state = State::new(vec![None; proto.n_slots]);
    let mut changed = true;
    while changed {
        changed = false;
        for &ip in ips.iter().rev() {
            let op = &proto.code[ip];
            let mut slots = HashSet::new();
            successors(op, ip, |t| {
                if let Some(after) = live.get(&t) {
                    slots.extend(after);
                }
            });
            step(op, &mut state);
            for slot in &state.written {
                slots.remove(slot);
            }
            slots.extend(&state.used);
            if slots.len() != live[&ip].len() {
                live.insert(ip, slots);
                changed = true;
            }
        }
    }
    live
}
