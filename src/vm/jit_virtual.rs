//! Enums, structs and tuples that compiled code makes without a heap object, and `?` (`feature = "jit"`). A
//! child of `jit.rs`: it lowers ops on [`Lower`].
//!
//! A *virtual* object is one that is only read near where it is made. Its variant and its fields are Cranelift
//! variables, and its slot in `vm.stack` keeps an old word. [`virtual_objects`] finds them. The rules that keep
//! that unseen:
//! - No safepoint runs while one can still be read, because the collector does not see a register.
//! - Each way out of compiled code builds the object first ([`Lower::bail_now`]), once for all its names.
//! - The interpreter does not enter at a block where one is live ([`Virtuals::is_open`]), except right after
//!   a call that made it, where the real object is on `vm.stack` and is taken apart ([`Lower::rejoin`]).

use super::inline::effect;
use super::*;
use crate::base::method_table::MethodId;
use crate::base::op::{CapSrc, Origin, VID_ERR, VID_NONE_VARIANT, VID_OK, VID_SOME};
use crate::vm::heap::Fields;
use crate::vm::jit_facts::successors;
use cranelift_codegen::ir::{StackSlot, Value as Word};
use std::collections::BTreeMap;

/// The most fields of a virtual object. Each is a variable that lives in a register.
const MAX_FIELDS: usize = 8;

/// The most words that the ways out of one object write: its fields and its variant, for each op before which it
/// is alive. Each op can have a way out that builds it, so without a limit the code grows with both numbers.
const MAX_BUILT: usize = 128;

/// What a virtual object is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    /// The result of a call: a `Some` or a `None`, or an `Ok` or an `Err`. Compiled code knows which when it
    /// runs.
    Carrier(Carrier),
    /// The enum variant `id`.
    Variant {
        id: u32,
        arity: usize,
    },
    /// The struct with this name in `Program::structs`.
    Struct {
        name: String,
        arity: usize,
    },
    Tuple(usize),
}

/// The two variants of a `T?` or a `T!`. Each has at most one payload value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Carrier {
    /// `?` gives its payload.
    good: u32,
    /// `?` returns it.
    bad: u32,
}

impl Carrier {
    const OPTION: Carrier = Carrier {
        good: VID_SOME,
        bad: VID_NONE_VARIANT,
    };
    const RESULT: Carrier = Carrier {
        good: VID_OK,
        bad: VID_ERR,
    };

    /// The carrier that has the variant `id`.
    pub(super) fn of(id: u32) -> Option<Carrier> {
        [Carrier::OPTION, Carrier::RESULT]
            .into_iter()
            .find(|c| [c.good, c.bad].contains(&id))
    }
}

impl Shape {
    fn arity(&self) -> usize {
        match self {
            Shape::Carrier(_) => 1,
            Shape::Variant { arity, .. } | Shape::Struct { arity, .. } => *arity,
            Shape::Tuple(n) => *n,
        }
    }

    /// The variants it can be; none for a struct and a tuple.
    fn variants(&self) -> Vec<u32> {
        match self {
            Shape::Carrier(c) => vec![c.good, c.bad],
            Shape::Variant { id, .. } => vec![*id],
            Shape::Struct { .. } | Shape::Tuple(_) => Vec::new(),
        }
    }

    /// The field that `x.name` reads.
    fn field(&self, program: &Program, name: &str) -> Option<usize> {
        match self {
            Shape::Struct { name: key, .. } => {
                let def = program.structs.get(key)?;
                def.fields.iter().position(|f| f == name)
            }
            Shape::Tuple(n) => name.parse().ok().filter(|i| i < n),
            Shape::Carrier(_) | Shape::Variant { .. } => None,
        }
    }
}

/// Why an object is a real one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Leaves {
    /// An op other than a read takes it: a store, a call, a return, a compare.
    Used,
    /// It is read after a safepoint.
    Safepoint,
    /// It is an operand where a block ends.
    BlockEnd,
    /// A read can also get another value.
    Join,
    /// It is alive over too many ops ([`MAX_BUILT`]).
    Long,
}

/// The virtual objects of one proto. An object is named by the op that makes it.
#[derive(Default)]
pub(super) struct Virtuals {
    pub(super) sites: BTreeMap<usize, Shape>,
    /// The slots that hold one before an op, and that the op or a later one reads.
    at: HashMap<usize, Vec<(usize, usize)>>,
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) refused: BTreeMap<usize, Leaves>,
}

impl Virtuals {
    fn before(&self, ip: usize) -> &[(usize, usize)] {
        self.at.get(&ip).map_or(&[], Vec::as_slice)
    }

    /// Whether the interpreter can enter compiled code at `ip`: each slot that is read later holds its value.
    pub(super) fn is_open(&self, ip: usize) -> bool {
        self.before(ip).is_empty()
    }
}

/// What an op is to this pass.
enum Role<'a> {
    Get(usize),
    Set(usize),
    Pop,
    Dup,
    Try,
    GetField(&'a str),
    SetField(&'a str),
    /// It gives a value that no slot has.
    Load,
    Enum {
        id: u32,
        argc: usize,
        origin: Origin,
    },
    Struct(&'a String, usize),
    Tuple(usize),
    Method(MethodId, usize),
    Call,
    /// `effect` says what it does, or nothing.
    Other,
}

fn role(op: &Op) -> Role<'_> {
    match op {
        Op::GetLocal(s) => Role::Get(*s),
        Op::SetLocal(s) => Role::Set(*s),
        Op::Pop => Role::Pop,
        Op::Dup => Role::Dup,
        Op::Try => Role::Try,
        Op::GetField { name, .. } => Role::GetField(name),
        Op::SetField { name, .. } => Role::SetField(name),
        Op::GetGlobalSlot(_) | Op::GetCaptured(_) => Role::Load,
        Op::NewEnum {
            variant_id,
            argc,
            origin,
            ..
        } => Role::Enum {
            id: *variant_id,
            argc: *argc,
            origin: *origin,
        },
        Op::NewStruct(name, n) => Role::Struct(name, *n),
        Op::NewTuple(n) => Role::Tuple(*n),
        Op::CallMethod { method, argc, .. } => Role::Method(*method, *argc),
        Op::CallProto { .. } => Role::Call,
        Op::ConstInt(_)
        | Op::ConstFloat(_)
        | Op::ConstStr(_)
        | Op::ConstBytes(_)
        | Op::True
        | Op::False
        | Op::Nil
        | Op::Assert { .. }
        | Op::LoadBuiltin(_)
        | Op::DefineGlobalSlot(_)
        | Op::SetGlobalSlot(_)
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
        | Op::Shl
        | Op::Shr
        | Op::Contains
        | Op::AsBool
        | Op::AsInt
        | Op::BinLocalLocal { .. }
        | Op::BinLocalConst { .. }
        | Op::IncLocal { .. }
        | Op::PopHandler
        | Op::Call(_)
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
        | Op::NewCell
        | Op::CellLoad
        | Op::CellStore
        | Op::MakeFunc(_)
        | Op::MakeFuncIn(_)
        | Op::MakeMethodFunc { .. }
        | Op::MakeCffi(_)
        | Op::MakeClosure(..)
        | Op::GetIndex
        | Op::SliceRange
        | Op::SetIndex
        | Op::Dup2
        | Op::ToStr
        | Op::ToStrFmt(_)
        | Op::BuildStr(_)
        | Op::IterInit
        | Op::ChanRecvOrClosed
        | Op::EnsureEnum(_)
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
        | Op::Jump(_)
        | Op::JumpIfFalse(_)
        | Op::JumpIfFalseKeep(_)
        | Op::JumpIfTrueKeep(_)
        | Op::PushHandler(_)
        | Op::IterNext { .. }
        | Op::MatchArm { .. }
        | Op::JumpIfProvided(..)
        | Op::WaitPoll(_) => Role::Other,
    }
}

/// What the call `op` gives, when `next` stores or tries it at once and the call is an `m.get(k)`, or an
/// inlined one that makes its result. Its block goes on after it.
pub(super) fn read_at_once(program: &Program, op: &Op, next: Option<&Op>) -> Option<Carrier> {
    if !matches!(next.map(role), Some(Role::Set(_) | Role::Try)) {
        return None;
    }
    if is_inlined(program, op) {
        return inlined_carrier(program, op);
    }
    let Role::Method(method, argc) = role(op) else {
        return None;
    };
    let get = map::lookup_of(program, method, argc) == Some(map::Lookup::Get);
    get.then_some(Carrier::OPTION)
}

/// The object that the op at `ip` makes, when nothing about the op itself needs a real one.
fn shape_of(program: &Program, proto: &crate::base::op::Proto, ip: usize) -> Option<Shape> {
    let op = &proto.code[ip];
    let shape = match role(op) {
        Role::Enum {
            origin: Origin::Own | Origin::Shared,
            ..
        } => return None,
        Role::Enum { id, argc, .. } => {
            let def = program.variants_by_id.get(id as usize)?;
            (def.arity == argc).then_some(Shape::Variant { id, arity: argc })?
        }
        Role::Struct(name, argc) => {
            let def = program.structs.get(name)?;
            // A range checks its step, and a field with a C width checks its value (`Vm::new_struct`).
            let widths = program.struct_widths.get(def.tid as usize);
            let checked = widths.is_some_and(|w| w.iter().any(Option::is_some));
            let plain = def.fields.len() == argc && *name != program.range_key && !checked;
            plain.then(|| Shape::Struct {
                name: name.clone(),
                arity: argc,
            })?
        }
        Role::Tuple(n) => Shape::Tuple(n),
        Role::Method(..) | Role::Call => {
            Shape::Carrier(read_at_once(program, op, proto.code.get(ip + 1))?)
        }
        Role::Get(_)
        | Role::Set(_)
        | Role::Pop
        | Role::Dup
        | Role::Try
        | Role::GetField(_)
        | Role::SetField(_)
        | Role::Load
        | Role::Other => return None,
    };
    (shape.arity() <= MAX_FIELDS).then_some(shape)
}

/// The slots that `op` reads.
fn reads(op: &Op, mut visit: impl FnMut(usize)) {
    match op {
        Op::GetLocal(s)
        | Op::IncLocal { slot: s, .. }
        | Op::BinLocalConst { slot: s, .. }
        | Op::IterNext { slot: s, .. }
        | Op::EnsureEnum(s)
        | Op::MatchArm { scrut: s, .. }
        | Op::MatchNoArm(s) => visit(*s),
        Op::BinLocalLocal { a, b, .. } => {
            visit(*a);
            visit(*b);
        }
        Op::JumpIfProvided(s, _) => visit(*s as usize),
        Op::MakeClosure(_, entries) | Op::SpawnBlock(_, entries, _) => {
            for e in entries {
                if let CapSrc::Slot(s) = e.src {
                    visit(s);
                }
            }
        }
        Op::ConstInt(_)
        | Op::ConstFloat(_)
        | Op::ConstStr(_)
        | Op::ConstBytes(_)
        | Op::True
        | Op::False
        | Op::Nil
        | Op::Pop
        | Op::Assert { .. }
        | Op::LoadBuiltin(_)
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
        | Op::Shl
        | Op::Shr
        | Op::Contains
        | Op::AsBool
        | Op::AsInt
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
        | Op::Try
        | Op::JsonDecode(_)
        | Op::Json(_)
        | Op::ErrorOrigin
        | Op::RangeCursor
        | Op::NewList(_)
        | Op::NewTuple(_)
        | Op::NewMap(_)
        | Op::NewSet(_)
        | Op::NewStruct(..)
        | Op::NewCell
        | Op::CellLoad
        | Op::CellStore
        | Op::NewEnum { .. }
        | Op::MakeFunc(_)
        | Op::MakeFuncIn(_)
        | Op::MakeMethodFunc { .. }
        | Op::MakeCffi(_)
        | Op::GetField { .. }
        | Op::GetIndex
        | Op::SliceRange
        | Op::SetField { .. }
        | Op::SetIndex
        | Op::Dup
        | Op::Dup2
        | Op::ToStr
        | Op::ToStrFmt(_)
        | Op::BuildStr(_)
        | Op::IterInit
        | Op::ChanRecvOrClosed
        | Op::EnterNursery
        | Op::JoinNursery
        | Op::ReclaimNursery
        | Op::SpawnCall(..)
        | Op::SpawnRecv(..)
        | Op::NewChannel(_)
        | Op::NewShared
        | Op::NewRwShared
        | Op::NewAtomic
        | Op::NewAtomicInt
        | Op::Jump(_)
        | Op::JumpIfFalse(_)
        | Op::JumpIfFalseKeep(_)
        | Op::JumpIfTrueKeep(_)
        | Op::PushHandler(_)
        | Op::WaitPoll(_) => {}
    }
}

type Slots = Vec<bool>;

/// Per op of `ips`, the slots that it or an op after it reads before a write.
fn live_slots(proto: &crate::base::op::Proto, ips: &[usize]) -> HashMap<usize, Slots> {
    let mut live: HashMap<usize, Slots> = ips
        .iter()
        .map(|&ip| (ip, vec![false; proto.n_slots]))
        .collect();
    // Any op of a `recover` block can fault, and the interpreter then goes on at the handler.
    let mut handlers = Vec::new();
    for &ip in ips {
        if let Op::PushHandler(t) = proto.code[ip] {
            handlers.push(t);
        }
    }
    let join = |into: &mut Slots, from: &Slots| {
        into.iter_mut().zip(from).for_each(|(a, &b)| *a |= b);
    };
    let mut changed = true;
    while changed {
        changed = false;
        for &ip in ips.iter().rev() {
            let op = &proto.code[ip];
            let mut now = vec![false; proto.n_slots];
            successors(op, ip, |t| {
                let Some(after) = live.get(&t) else { return };
                let mut after = after.clone();
                if let Op::MatchArm {
                    nbind, bind_start, ..
                } = op
                    && t == ip + 1
                {
                    after[*bind_start..bind_start + nbind].fill(false);
                }
                join(&mut now, &after);
            });
            if let Op::SetLocal(s) = op {
                now[*s] = false;
            }
            reads(op, |s| now[s] = true);
            for t in &handlers {
                if let Some(after) = live.get(t) {
                    join(&mut now, after);
                }
            }
            if now != live[&ip] {
                live.insert(ip, now);
                changed = true;
            }
        }
    }
    live
}

/// What a slot or an operand holds: the object made at an op, or any real value.
type Cell = Option<usize>;

struct Pass<'a> {
    program: &'a Program,
    proto: &'a crate::base::op::Proto,
    sites: BTreeMap<usize, Shape>,
    refused: BTreeMap<usize, Leaves>,
}

/// The state before an op. Below `stack` every operand is a real value.
#[derive(Clone, PartialEq, Eq)]
struct State {
    slots: Vec<Cell>,
    stack: Vec<Cell>,
}

impl Pass<'_> {
    fn refuse(&mut self, cell: Cell, why: Leaves) {
        if let Some(site) = cell {
            self.refused.entry(site).or_insert(why);
        }
    }

    /// The top operand, for a read that `takes` its shape.
    fn read(&mut self, cell: Cell, takes: impl Fn(&Shape) -> bool) {
        if let Some(site) = cell
            && !self.sites.get(&site).is_some_and(takes)
        {
            self.refuse(cell, Leaves::Used);
        }
    }

    /// Step `state` over the op at `ip`. Gives whether a safepoint can run in it.
    fn step(&mut self, ip: usize, state: &mut State) -> bool {
        let program = self.program;
        let op = &self.proto.code[ip];
        let made = self.sites.contains_key(&ip).then_some(ip);
        match role(op) {
            Role::Get(s) => state.stack.push(state.slots[s]),
            Role::Set(s) => state.slots[s] = state.stack.pop().flatten(),
            Role::Pop => {
                state.stack.pop();
            }
            Role::Dup => {
                let top = state.stack.pop().flatten();
                state.stack.extend([top, top]);
            }
            Role::Try => {
                let top = state.stack.pop().flatten();
                self.read(top, |shape| {
                    let ids = shape.variants();
                    !ids.is_empty()
                        && (ids.iter())
                            .all(|id| [VID_OK, VID_SOME, VID_ERR, VID_NONE_VARIANT].contains(id))
                });
                state.stack.push(None);
            }
            Role::GetField(name) => {
                let top = state.stack.pop().flatten();
                self.read(top, |shape| shape.field(program, name).is_some());
                state.stack.push(None);
            }
            Role::SetField(name) => {
                let value = state.stack.pop().flatten();
                self.refuse(value, Leaves::Used);
                let top = state.stack.pop().flatten();
                self.read(top, |shape| {
                    matches!(shape, Shape::Struct { .. }) && shape.field(program, name).is_some()
                });
            }
            Role::Load => state.stack.push(None),
            Role::Enum { argc: n, .. } | Role::Tuple(n) => self.make(n, made, state),
            Role::Struct(_, n) => {
                self.make(n, made, state);
                if made.is_none() {
                    // The helper takes its operands from `vm.stack`.
                    self.end_block(state);
                }
            }
            Role::Method(..) | Role::Call | Role::Other => {
                return self.step_other(op, ip, made, state);
            }
        }
        false
    }

    /// [`Pass::step`] over an op with no rule of its own.
    fn step_other(&mut self, op: &Op, ip: usize, made: Cell, state: &mut State) -> bool {
        let back = matches!(op, Op::Jump(t) if *t <= ip);
        let Some((pops, pushes, _)) = effect(op).filter(|_| !back) else {
            // A call, a loop step, a helper that can collect, or an op that the interpreter runs.
            reads(op, |s| self.refuse(state.slots[s], Leaves::Used));
            for cell in std::mem::take(&mut state.stack) {
                self.refuse(cell, Leaves::Used);
            }
            if made.is_some() {
                state.stack.push(made);
            }
            return true;
        };
        reads(op, |s| {
            let on_enum = matches!(
                op,
                Op::EnsureEnum(_) | Op::MatchArm { .. } | Op::MatchNoArm(_)
            );
            self.read(state.slots[s], |shape| {
                on_enum && !shape.variants().is_empty()
            });
        });
        for _ in 0..pops {
            let top = state.stack.pop().flatten();
            self.refuse(top, Leaves::Used);
        }
        state.stack.extend(std::iter::repeat_n(None, pushes));
        let mut leaves = matches!(
            op,
            Op::MatchArm { .. } | Op::MatchNoArm(_) | Op::Assert { .. }
        );
        op.jump_targets(|_| leaves = true);
        if leaves {
            self.end_block(state);
        }
        false
    }

    fn make(&mut self, fields: usize, made: Cell, state: &mut State) {
        for _ in 0..fields {
            let field = state.stack.pop().flatten();
            self.refuse(field, Leaves::Used);
        }
        state.stack.push(made);
    }

    /// The operands go to `vm.stack`.
    fn end_block(&mut self, state: &mut State) {
        for cell in std::mem::take(&mut state.stack) {
            self.refuse(cell, Leaves::BlockEnd);
        }
    }

    /// Follow every path. Gives the state before each op, for the sites as they are.
    fn run(&mut self, starts: &[usize], live: &HashMap<usize, Slots>) -> HashMap<usize, State> {
        let is_start = |ip: usize| starts.binary_search(&ip).is_ok();
        let mut at: HashMap<usize, State> = HashMap::new();
        at.insert(
            0,
            State {
                slots: vec![None; self.proto.n_slots],
                stack: Vec::new(),
            },
        );
        let mut work = vec![0];
        while let Some(ip) = work.pop() {
            let mut state = at[&ip].clone();
            let before = state.slots.clone();
            let safepoint = self.step(ip, &mut state);
            let op = &self.proto.code[ip];
            let mut next = Vec::new();
            successors(op, ip, |t| next.push(t));
            for t in next {
                let Some(live) = live.get(&t) else { continue };
                let mut to = state.clone();
                if let Op::MatchArm {
                    nbind, bind_start, ..
                } = op
                    && t == ip + 1
                {
                    to.slots[*bind_start..bind_start + nbind].fill(None);
                }
                for (slot, cell) in to.slots.iter_mut().enumerate() {
                    if !live[slot] {
                        *cell = None;
                    } else if safepoint && before[slot].is_some() {
                        self.refuse(cell.take(), Leaves::Safepoint);
                    }
                }
                if is_start(t) || t != ip + 1 {
                    self.end_block(&mut to);
                }
                match at.get_mut(&t) {
                    None => {
                        at.insert(t, to);
                        work.push(t);
                    }
                    Some(old) => {
                        let mut changed = false;
                        for (old, new) in old.slots.iter_mut().zip(to.slots) {
                            if *old != new {
                                self.refuse(*old, Leaves::Join);
                                self.refuse(new, Leaves::Join);
                                changed |= old.take().is_some();
                            }
                        }
                        if changed {
                            work.push(t);
                        }
                    }
                }
            }
        }
        at
    }
}

/// The objects of `proto` that need no heap object. `starts` are its block starts.
pub(super) fn virtual_objects(
    program: &Program,
    proto: &crate::base::op::Proto,
    reachable: &HashSet<usize>,
    starts: &[usize],
) -> Virtuals {
    if !DIRECT {
        return Virtuals::default();
    }
    let mut ips: Vec<usize> = reachable.iter().copied().collect();
    ips.sort_unstable();
    let sites: BTreeMap<usize, Shape> = (ips.iter())
        .filter_map(|&ip| Some((ip, shape_of(program, proto, ip)?)))
        .collect();
    if sites.is_empty() {
        return Virtuals::default();
    }
    let live = live_slots(proto, &ips);
    let mut pass = Pass {
        program,
        proto,
        sites,
        refused: BTreeMap::new(),
    };
    // A refused object is a real value for the others, so look again without it.
    loop {
        let states = pass.run(starts, &live);
        let mut alive: HashMap<usize, usize> = HashMap::new();
        for state in states.values() {
            let held: HashSet<usize> = state.slots.iter().copied().flatten().collect();
            for site in held {
                *alive.entry(site).or_default() += 1;
            }
        }
        for (site, ops) in alive {
            if ops * (1 + pass.sites[&site].arity()) > MAX_BUILT {
                pass.refuse(Some(site), Leaves::Long);
            }
        }
        let refused = &pass.refused;
        let before = pass.sites.len();
        pass.sites.retain(|ip, _| !refused.contains_key(ip));
        if pass.sites.len() < before {
            continue;
        }
        let at = states.into_iter().filter_map(|(ip, state)| {
            let cells = state.slots.iter().enumerate();
            let held: Vec<_> = cells.filter_map(|(s, c)| c.map(|site| (s, site))).collect();
            (!held.is_empty()).then_some((ip, held))
        });
        return Virtuals {
            at: at.collect(),
            sites: pass.sites,
            refused: pass.refused,
        };
    }
}

/// The virtual objects of the function being lowered.
pub(super) struct Objects<'a> {
    pub(super) found: &'a Virtuals,
    /// The op being lowered.
    pub(super) ip: usize,
    /// The variables of an object: its variant, then its fields.
    vars: HashMap<usize, Vec<Variable>>,
    /// The operands that stand for an object. Such a word is never a value.
    operands: HashMap<Word, usize>,
    /// The objects that the way out being lowered built.
    built: BTreeMap<usize, Word>,
    /// The words that a helper copies, and the word that one gives back: one slot each for the whole function.
    /// A slot per way out would make its native frame too big for [`JIT_MAX_NEST`] nested calls.
    buffer: Option<StackSlot>,
    result: Option<StackSlot>,
}

impl<'a> Objects<'a> {
    pub(super) fn new(found: &'a Virtuals) -> Objects<'a> {
        Objects {
            found,
            ip: 0,
            vars: HashMap::new(),
            operands: HashMap::new(),
            built: BTreeMap::new(),
            buffer: None,
            result: None,
        }
    }

    /// The object that `operand` stands for.
    pub(super) fn of(&self, operand: Word) -> Option<usize> {
        self.operands.get(&operand).copied()
    }
}

impl Lower<'_, '_> {
    /// The words of the top `n` operands, the deepest first.
    pub(super) fn pop_words(&mut self, n: usize) -> Vec<Word> {
        let mut words: Vec<Word> = (0..n).map(|_| self.pop()).collect();
        words.reverse();
        words
    }

    fn new_stack_slot(&mut self) -> StackSlot {
        let word = StackSlotData::new(StackSlotKind::ExplicitSlot, size_of::<Value>() as u32, 3);
        self.bcx.create_sized_stack_slot(word)
    }

    /// The address of a buffer in the native frame that holds `words`, for a helper that copies them. The next
    /// call writes over it.
    fn words_buffer(&mut self, words: &[Word]) -> Word {
        let slot = size_of::<Value>();
        let buf = (self.objects.buffer).unwrap_or_else(|| self.new_stack_slot());
        self.objects.buffer = Some(buf);
        let data = &mut self.bcx.func.sized_stack_slots[buf];
        data.size = data.size.max((words.len() * slot) as u32);
        let buf = self.bcx.ins().stack_addr(types::I64, buf, 0);
        for (k, &word) in words.iter().enumerate() {
            self.store(word, (buf, (k * slot) as i32));
        }
        buf
    }

    /// The object in `slot` before the op being lowered, when it is virtual.
    pub(super) fn object_in(&self, slot: usize) -> Option<usize> {
        if self.inline.is_some() {
            return None;
        }
        let held = self.objects.found.before(self.objects.ip);
        held.iter().find(|h| h.0 == slot).map(|h| h.1)
    }

    fn shape(&self, site: usize) -> &Shape {
        &self.objects.found.sites[&site]
    }

    /// Push the object of `site` as an operand.
    pub(super) fn push_object(&mut self, site: usize) {
        let operand = self.bcx.ins().iconst(types::I64, 0);
        self.objects.operands.insert(operand, site);
        self.vst.push(operand);
    }

    /// Whether the op being lowered makes a virtual object.
    pub(super) fn makes_virtual(&self) -> bool {
        self.inline.is_none() && self.objects.found.sites.contains_key(&self.objects.ip)
    }

    fn var(&mut self, site: usize, k: usize) -> Variable {
        if !self.objects.vars.contains_key(&site) {
            let n = 1 + self.shape(site).arity();
            let vars = (0..n).map(|_| self.bcx.declare_var(types::I64)).collect();
            self.objects.vars.insert(site, vars);
        }
        self.objects.vars[&site][k]
    }

    fn set_variant(&mut self, site: usize, id: Word) {
        let var = self.var(site, 0);
        self.bcx.def_var(var, id);
    }

    fn variant(&mut self, site: usize) -> Word {
        let var = self.var(site, 0);
        self.bcx.use_var(var)
    }

    fn set_field(&mut self, site: usize, k: usize, word: Word) {
        let var = self.var(site, 1 + k);
        self.bcx.def_var(var, word);
    }

    fn field(&mut self, site: usize, k: usize) -> Word {
        let var = self.var(site, 1 + k);
        self.bcx.use_var(var)
    }

    /// Take `n` operands as the fields of the virtual object that the op being lowered makes.
    fn take_fields(&mut self, n: usize) {
        let site = self.objects.ip;
        for (k, word) in self.pop_words(n).into_iter().enumerate() {
            self.set_field(site, k, word);
        }
        self.push_object(site);
    }

    pub(super) fn lower_new_tuple(&mut self, n: usize) {
        if self.makes_virtual() {
            return self.take_fields(n);
        }
        let items = self.pop_words(n);
        let word = self.make_tuple(&items);
        self.vst.push(word);
    }

    fn make_tuple(&mut self, items: &[Word]) -> Word {
        let buf = self.words_buffer(items);
        let n = self.bcx.ins().iconst(types::I64, items.len() as i64);
        let f = declare(self.module, self.bcx, self.helpers.new_tuple);
        let call = self.bcx.ins().call(f, &[self.vm, buf, n]);
        self.bcx.inst_results(call)[0]
    }

    /// `NewStruct` of a virtual object. `false`, with nothing done, for a real one.
    pub(super) fn lower_virtual_struct(&mut self, n: usize) -> bool {
        let made = self.makes_virtual();
        if made {
            self.take_fields(n);
        }
        made
    }

    pub(super) fn lower_new_enum(
        &mut self,
        variant: (&str, u32),
        argc: usize,
        origin: Origin,
        ip: usize,
        span: crate::lexer::Span,
    ) {
        if self.makes_virtual() {
            return self.take_fields(argc);
        }
        let payload = self.pop_words(argc);
        let args = self.new_enum_args(variant, &payload, origin, span);
        self.lower_out_helper(self.helpers.new_enum, &args, ip);
    }

    /// The arguments of `host_new_enum`, without the first and the last.
    fn new_enum_args(
        &mut self,
        (variant, variant_id): (&str, u32),
        payload: &[Word],
        origin: Origin,
        span: crate::lexer::Span,
    ) -> Vec<Word> {
        let buf = self.words_buffer(payload);
        let (ptr, len) = self.name_const(variant);
        let mut args = vec![ptr, len];
        let mut constant = |n: i64| self.bcx.ins().iconst(types::I64, n);
        args.extend([
            constant(i64::from(variant_id)),
            buf,
            constant(payload.len() as i64),
            constant(origin as i64),
            constant(i64::from(span.line)),
            constant(i64::from(span.col)),
            constant(i64::from(span.file)),
        ]);
        args
    }

    // ----- the ways out -----

    /// The real object of `site`, made once on this way out. An allocation never collects.
    pub(super) fn build(&mut self, site: usize) -> Word {
        if let Some(&word) = self.objects.built.get(&site) {
            return word;
        }
        let shape = self.shape(site).clone();
        let fields: Vec<Word> = (0..shape.arity()).map(|k| self.field(site, k)).collect();
        let word = match shape {
            Shape::Variant { id, .. } => self.build_variant(id, &fields),
            Shape::Carrier(c) => {
                let id = self.variant(site);
                let (good, bad, done) = (
                    self.bcx.create_block(),
                    self.bcx.create_block(),
                    self.bcx.create_block(),
                );
                self.bcx.append_block_param(done, types::I64);
                let is_good = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, id, i64::from(c.good));
                self.bcx.ins().brif(is_good, good, &[], bad, &[]);
                for (block, id) in [(good, c.good), (bad, c.bad)] {
                    self.bcx.switch_to_block(block);
                    let arity = self.program.variants_by_id[id as usize].arity;
                    let word = self.build_variant(id, &fields[..arity]);
                    self.bcx.ins().jump(done, &[barg(word)]);
                }
                self.bcx.switch_to_block(done);
                self.bcx.block_params(done)[0]
            }
            Shape::Tuple(_) => self.make_tuple(&fields),
            Shape::Struct { name, .. } => {
                let push = declare(self.module, self.bcx, self.helpers.push_bits);
                for &field in &fields {
                    self.bcx.ins().call(push, &[self.vm, field]);
                }
                // The program's own copy of the name: the code keeps its address.
                let (key, _) = (self.program.structs.get_key_value(&name)).expect("a known struct");
                let (ptr, len) = self.name_const(key);
                let n = self.bcx.ins().iconst(types::I64, fields.len() as i64);
                let make = declare(self.module, self.bcx, self.helpers.new_struct);
                // It cannot fail: `shape_of` left out each struct with a check.
                self.bcx.ins().call(make, &[self.vm, ptr, len, n]);
                let pop = declare(self.module, self.bcx, self.helpers.pop_bits);
                let call = self.bcx.ins().call(pop, &[self.vm, self.floor]);
                self.bcx.inst_results(call)[0]
            }
        };
        self.objects.built.insert(site, word);
        word
    }

    fn build_variant(&mut self, id: u32, payload: &[Word]) -> Word {
        let name = &self.program.variants_by_id[id as usize].name;
        let mut args = vec![self.vm];
        args.extend(self.new_enum_args((name, id), payload, Origin::None, Span::RUNTIME));
        let out = (self.objects.result).unwrap_or_else(|| self.new_stack_slot());
        self.objects.result = Some(out);
        let out = self.bcx.ins().stack_addr(types::I64, out, 0);
        args.push(out);
        let make = declare(self.module, self.bcx, self.helpers.new_enum);
        // It cannot fail: `shape_of` compared the arity.
        self.bcx.ins().call(make, &args);
        self.load(types::I64, (out, 0))
    }

    /// Put a real object in each slot that holds a virtual one, for the interpreter.
    pub(super) fn build_slots(&mut self) {
        let held = self.objects.found.before(self.objects.ip);
        if !held.is_empty() {
            let words: Vec<_> = held
                .iter()
                .map(|&(s, site)| (s, self.build(site)))
                .collect();
            // A push can have moved the stack.
            let base = self.derive_slot_base();
            for (slot, word) in words {
                self.store(word, (base, (slot * size_of::<Value>()) as i32));
            }
        }
        self.objects.built.clear();
    }

    // ----- the reads -----

    /// `MatchArm` on the virtual enum of `site`: as [`Lower::lower_match_arm`], with the variant in a variable.
    pub(super) fn match_virtual(&mut self, site: usize, op: &Op, ip: usize) {
        let Op::MatchArm {
            variant,
            variant_id,
            enum_name,
            nbind,
            bind_start,
            next,
            ..
        } = op
        else {
            unreachable!("the caller matched a `MatchArm`")
        };
        let next = self.block(*next);
        self.sync_run();
        let ids = self.shape(site).variants();
        let takes = |id: &u32| {
            crate::vm::field_index::arm_matches(
                self.program,
                *id,
                *variant_id,
                variant,
                enum_name.as_deref(),
            )
        };
        let hits: Vec<u32> = ids.iter().copied().filter(takes).collect();
        if hits.len() < ids.len() {
            if hits.is_empty() {
                self.bcx.ins().jump(next, &[barg(self.slot_base)]);
                self.terminated = true;
                return;
            }
            let id = self.variant(site);
            let hit = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, id, i64::from(hits[0]));
            let cont = self.bcx.create_block();
            let base = [barg(self.slot_base)];
            self.bcx.ins().brif(hit, cont, &[], next, &base);
            self.bcx.switch_to_block(cont);
        }
        // An arm for both variants of a carrier binds nothing.
        let arity = |id: &u32| self.program.variants_by_id[*id as usize].arity;
        if hits.iter().any(|id| arity(id) != *nbind) {
            self.bail_now(ip);
            self.terminated = true;
            return;
        }
        for k in 0..*nbind {
            let word = self.field(site, k);
            self.store_slot(bind_start + k, word, None);
        }
    }

    /// `x.name` of a virtual object on top. `false`, with nothing done, for a real one.
    pub(super) fn get_virtual_field(&mut self, name: &str) -> bool {
        let Some(site) = self.vst.last().and_then(|&top| self.objects.of(top)) else {
            return false;
        };
        self.vst.pop();
        let k = self.field_of(site, name);
        let word = self.field(site, k);
        self.vst.push(word);
        true
    }

    /// `x.name = v` of a virtual object below `v`. `false`, with nothing done, for a real one.
    pub(super) fn set_virtual_field(&mut self, name: &str) -> bool {
        let below = self.vst.len().checked_sub(2);
        let Some(site) = below.and_then(|at| self.objects.of(self.vst[at])) else {
            return false;
        };
        let word = self.pop();
        self.vst.pop();
        let k = self.field_of(site, name);
        self.set_field(site, k, word);
        true
    }

    fn field_of(&self, site: usize, name: &str) -> usize {
        let field = self.shape(site).field(self.program, name);
        field.expect("`virtual_objects` found the field")
    }

    /// `?`: the payload of an `Ok` or a `Some`. Any other value leaves at the op, so `Vm::do_try` makes
    /// each early return and each fault.
    pub(super) fn lower_try(&mut self, ip: usize) {
        if !DIRECT {
            return self.plain_bail(ip);
        }
        let operand = self.pop_operand();
        if let Some(site) = self.objects.of(operand) {
            let ids = self.shape(site).variants();
            let bad = |id: &&u32| ![VID_OK, VID_SOME].contains(*id);
            if ids.iter().all(|id| bad(&id)) {
                self.restore_entry();
                self.bail_now(ip);
                self.terminated = true;
                return;
            }
            if let Some(&bad) = ids.iter().find(bad) {
                let id = self.variant(site);
                let bad = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, id, i64::from(bad));
                self.guard(bad, ip);
            }
            let word = self.field(site, 0);
            self.vst.push(word);
            return;
        }
        let word = self.word(operand);
        let addr = self.enum_object(word, ip);
        let id = self.load(types::I32, (addr, self.layout.enum_id));
        let ok = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, id, i64::from(VID_OK));
        let some = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, id, i64::from(VID_SOME));
        let has_value = self.bcx.ins().bor(ok, some);
        let other = self.bcx.ins().icmp_imm_s(IntCC::Equal, has_value, 0);
        self.guard(other, ip);
        // Both variants have one payload value (`Vm::build_enum`), and it lies in the object.
        const { assert!(Fields::INLINE_MAX >= 1) };
        let value = self.load(types::I64, (addr, self.layout.enum_inline));
        self.vst.push(value);
    }

    // ----- the result of a call -----

    /// Set the variables of `site` to its variant `id` with the payload `word`; a nil when it has none.
    pub(super) fn set_carrier(&mut self, site: usize, id: u32, word: Option<Word>) {
        let nil = Value::nil().to_bits() as i64;
        let word = word.unwrap_or_else(|| self.bcx.ins().iconst(types::I64, nil));
        self.set_field(site, 0, word);
        let id = self.bcx.ins().iconst(types::I64, i64::from(id));
        self.set_variant(site, id);
    }

    /// `m.get(k)` with a virtual result.
    pub(super) fn lower_virtual_get(
        &mut self,
        (recv, key): (Word, Word),
        (method, ic): (MethodId, u32),
        ip: usize,
        span: crate::lexer::Span,
    ) {
        let site = ip;
        let below: Vec<Word> = mem::take(&mut self.vst);
        let done = self.bcx.create_block();
        self.bcx.append_block_param(done, types::I64);
        let (slow, absent) = (self.cold_block(), self.bcx.create_block());
        let layout = self.layout;
        let addr = self.object(recv, layout.map.tag, slow);
        let (_, value) = self.find_int(addr, &layout.map, key, absent, slow);
        self.set_carrier(site, VID_SOME, Some(value));
        self.bcx.ins().jump(done, &[barg(self.slot_base)]);

        self.bcx.switch_to_block(absent);
        self.set_carrier(site, VID_NONE_VARIANT, None);
        self.bcx.ins().jump(done, &[barg(self.slot_base)]);

        // Any other key or receiver. A user's `get` can give any value, so the result is looked at.
        self.bcx.switch_to_block(slow);
        for &word in below.iter().chain(&[recv, key]) {
            self.push_word(word);
        }
        let word = self.call_method(method, 1, None, ic, ip, span);
        self.take_apart(site, word, &[], ip);
        self.take_back(below);
        self.slot_base = self.derive_slot_base();
        self.bcx.ins().jump(done, &[barg(self.slot_base)]);

        self.bcx.switch_to_block(done);
        self.slot_base = self.bcx.block_params(done)[0];
        self.rejoin(ip, Some(site));
    }

    /// Set the variables of `site` from the real result `word` of the call at `ip`. Any other value leaves
    /// after the call, with the value on `vm.stack` over the operands that are there and `below`.
    pub(super) fn take_apart(&mut self, site: usize, word: Word, below: &[Word], ip: usize) {
        let ids = self.shape(site).variants();
        let (other, carrier) = (self.cold_block(), self.bcx.create_block());
        let addr = self.object(word, self.layout.enum_tag, other);
        let id = self.load(types::I32, (addr, self.layout.enum_id));
        let mut known = None;
        for want in ids {
            let same = (self.bcx.ins()).icmp_imm_u(IntCC::Equal, id, i64::from(want));
            known = Some(self.either(known, same));
        }
        let known = known.expect("a carrier has two variants");
        self.bcx.ins().brif(known, carrier, &[], other, &[]);
        self.bcx.switch_to_block(other);
        for &word in below.iter().chain(&[word]) {
            self.push_word(word);
        }
        self.bail_now(ip + 1);
        self.bcx.switch_to_block(carrier);
        // The payload of a `None` is unused padding, a nil (`Fields::Inline`).
        let value = self.load(types::I64, (addr, self.layout.enum_inline));
        self.set_field(site, 0, value);
        let id = self.bcx.ins().uextend(types::I64, id);
        self.set_variant(site, id);
    }
}
