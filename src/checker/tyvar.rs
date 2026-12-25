// checker::tyvar — TICKET-225 (R5): type variables. A generic fn value read with no pin takes one
// `Ty::Var` per type param; another operand of its frame binds them, and a frame is one statement
// or one bound operand (TICKET-238). `solve` is the one place a var is
// bound, and only `assignable` and `join_ty` call it, so every type compare in the checker sees the
// store. The store is speculative state: `DiagMark` carries a `TyVarMark` (DEC-157).

use super::setup::BindSite;
use super::*;

/// The var store. `slots[id]` is the binding of var `id`, `None` while unbound.
#[derive(Default)]
pub(super) struct TyVars {
    slots: Vec<Option<Ty>>,
    /// Every var bound, in order, so a rollback can unbind the ones bound after its mark.
    log: Vec<u32>,
    /// Every deferred generic fn value read, judged when its frame closes.
    pending: Vec<Pending>,
    /// Bounds a call could not check yet because a type argument still held a var.
    bounds: Vec<DeferredBound>,
    /// Hashable checks skipped because the map key / set element still held an open var.
    hashes: Vec<PendingHash>,
    /// Read node -> its `pending` index: one read keeps one set of vars across re-walks.
    reads: HashMap<u32, usize>,
    /// TICKET-227: every `?x` / `!e` built with no expected carrier, judged when its frame closes.
    carriers: Vec<PendingCarrier>,
    /// `?x` / `!e` node -> its `carriers` index: a re-walk of the node reuses its var.
    carrier_reads: HashMap<u32, usize>,
    /// Local unannotated bindings whose type kept an open slot. Each record's stored type owns the
    /// open vars reachable from it; its scope end is where an unresolved variable is reported.
    open: Vec<OpenBinding>,
}

/// One local binding allowed to stay open across statements until its scope ends.
pub(super) struct OpenBinding {
    pub(super) name: String,
    pub(super) span: Span,
    pub(super) site: BindSite,
    pub(super) ty: Ty,
    pub(super) failed: bool,
    pub(super) live: bool,
}

/// TICKET-227: a `?x` / `!e` value whose carrier no expected type gave; another operand of its
/// frame (one statement or one bound operand, TICKET-238) binds `var`.
pub(super) struct PendingCarrier {
    node: crate::ast::NodeId,
    span: Span,
    var: u32,
    kind: CarrierKind,
}

pub(super) enum CarrierKind {
    /// `?x` with operand type `t`: `var` is the whole value's type.
    Present(Ty),
    /// `!e`: `var` is the success type of the error value's `Result`.
    Error,
}

/// A generic fn value read that nothing pinned at the read.
pub(super) struct Pending {
    node: crate::ast::NodeId,
    name: String,
    sig: FnSig,
    spelling: String,
    span: Span,
    /// One var per type param of `sig`.
    vars: Vec<(String, u32)>,
    /// A std.json decode read: its record is written at the verdict (DEC-214).
    decode: bool,
}

/// `enforce_bounds` on a call whose bindings held a var; re-run once the vars are bound.
pub(super) struct DeferredBound {
    pub(super) params: Vec<TyParam>,
    pub(super) owner: Vec<TyParam>,
    pub(super) map: HashMap<String, Ty>,
    pub(super) span: Span,
}

/// A map-key or set-element `Hashable` check skipped while its type held an open binding var.
pub(super) struct PendingHash {
    pub(super) ty: Ty,
    pub(super) span: Span,
    pub(super) what: &'static str,
}

/// A point in the store a speculative walk can roll back to.
#[derive(Clone, Copy, Debug)]
pub(super) struct TyVarMark {
    slots: usize,
    log: usize,
    pending: usize,
    bounds: usize,
    carriers: usize,
    hashes: usize,
    open: usize,
}

impl TyVars {
    pub(super) fn fresh(&mut self) -> u32 {
        self.slots.push(None);
        (self.slots.len() - 1) as u32
    }

    /// Whether any var was ever created: the cheap gate in front of every walk below.
    pub(super) fn any(&self) -> bool {
        !self.slots.is_empty()
    }

    pub(super) fn bind(&mut self, id: u32, t: Ty) {
        self.slots[id as usize] = Some(t);
        self.log.push(id);
    }

    pub(super) fn binding(&self, id: u32) -> Option<&Ty> {
        self.slots[id as usize].as_ref()
    }

    pub(super) fn mark(&self) -> TyVarMark {
        TyVarMark {
            slots: self.slots.len(),
            log: self.log.len(),
            pending: self.pending.len(),
            bounds: self.bounds.len(),
            carriers: self.carriers.len(),
            hashes: self.hashes.len(),
            open: self.open.len(),
        }
    }

    /// Unbind every var bound after `m`, and retire every var created after it: it is bound to
    /// `Unknown`, so no type left holding it dangles. Reads and bounds recorded after `m` go too.
    pub(super) fn rollback(&mut self, m: TyVarMark) {
        self.pending.truncate(m.pending);
        self.bounds.truncate(m.bounds);
        self.hashes.truncate(m.hashes);
        self.reads.retain(|_, i| *i < m.pending);
        self.carriers.truncate(m.carriers);
        self.carrier_reads.retain(|_, i| *i < m.carriers);
        for id in self.log.drain(m.log..) {
            if (id as usize) < m.slots {
                self.slots[id as usize] = None;
            }
        }
        for s in &mut self.slots[m.slots..] {
            *s = Some(Ty::Unknown);
        }
        self.open.truncate(m.open);
    }

    /// Replace every nested `Unknown` hole of `t` with a fresh `Ty::Var` (the empty-collection
    /// sentinel becomes a real identity). A top-level `Unknown` and a `fn` return `Unknown`
    /// (no hole, see `Ty::has_hole`) stay as they are.
    pub(super) fn freshen_open(&mut self, t: &Ty) -> Ty {
        if t.is_unknown() {
            return Ty::Unknown;
        }
        freshen_ty(t, &mut || {
            self.slots.push(None);
            (self.slots.len() - 1) as u32
        })
    }

    /// Whether var `v` is currently owned by a live local open binding (reachable from its stored
    /// type, following variable bindings).
    fn var_owned(&self, v: u32) -> bool {
        let mut targets = std::collections::HashSet::new();
        reachable_ids(self, &Ty::Var(v), &mut targets);
        self.open.iter().filter(|o| o.live).any(|o| {
            let z = self.zonk(&o.ty);
            if mentions_id(&z, v) {
                return true;
            }
            let mut ids = Vec::new();
            collect_ids(&z, &mut ids);
            ids.iter().any(|id| targets.contains(id))
        })
    }

    fn vars_owned(&self, vars: &[u32]) -> bool {
        vars.iter().any(|v| self.var_owned(*v))
    }

    /// Whether every live open binding that owns any of `vars` has already failed (reported a use
    /// error); a transient record with no owner is not suppressed.
    fn all_owners_failed(&self, vars: &[u32]) -> bool {
        let mut failed = false;
        for o in self.open.iter().filter(|o| o.live) {
            let z = self.zonk(&o.ty);
            if mentions_any(&o.ty, vars) || mentions_any(&z, vars) {
                if !o.failed {
                    return false;
                }
                failed = true;
            }
        }
        failed
    }

    /// Take the records created since `start` that no live open binding defers; owned ones stay.
    fn take_frame_unowned(
        &mut self,
        start: TyVarMark,
    ) -> (
        Vec<Pending>,
        Vec<DeferredBound>,
        Vec<PendingCarrier>,
        Vec<PendingHash>,
    ) {
        let mut pending = Vec::new();
        let old = std::mem::take(&mut self.pending);
        let mut remap = vec![None; old.len()];
        let mut kept = Vec::with_capacity(old.len());
        for (i, p) in old.into_iter().enumerate() {
            if i < start.pending
                || self.vars_owned(&p.vars.iter().map(|(_, v)| *v).collect::<Vec<_>>())
            {
                remap[i] = Some(kept.len());
                kept.push(p);
            } else {
                pending.push(p);
            }
        }
        self.pending = kept;
        let mut reads = HashMap::new();
        for (node, i) in std::mem::take(&mut self.reads) {
            if let Some(Some(n)) = remap.get(i) {
                reads.insert(node, *n);
            }
        }
        self.reads = reads;
        let mut bounds = Vec::new();
        let old = std::mem::take(&mut self.bounds);
        let mut kept = Vec::with_capacity(old.len());
        for (i, b) in old.into_iter().enumerate() {
            let owned = i >= start.bounds
                && b.map.values().any(|t| {
                    let z = self.zonk(t);
                    let mut ids = Vec::new();
                    collect_ids(&z, &mut ids);
                    self.vars_owned(&ids)
                });
            if i < start.bounds || owned {
                kept.push(b);
            } else {
                bounds.push(b);
            }
        }
        self.bounds = kept;
        let mut carriers = Vec::new();
        let old = std::mem::take(&mut self.carriers);
        let mut remap = vec![None; old.len()];
        let mut kept = Vec::with_capacity(old.len());
        for (i, c) in old.into_iter().enumerate() {
            if i < start.carriers || self.var_owned(c.var) {
                remap[i] = Some(kept.len());
                kept.push(c);
            } else {
                carriers.push(c);
            }
        }
        self.carriers = kept;
        let mut reads = HashMap::new();
        for (node, i) in std::mem::take(&mut self.carrier_reads) {
            if let Some(Some(n)) = remap.get(i) {
                reads.insert(node, *n);
            }
        }
        self.carrier_reads = reads;
        let mut hashes = Vec::new();
        let old = std::mem::take(&mut self.hashes);
        let mut kept = Vec::with_capacity(old.len());
        for (i, h) in old.into_iter().enumerate() {
            let owned = {
                let z = self.zonk(&h.ty);
                if has_var(&z) {
                    let mut ids = Vec::new();
                    collect_ids(&z, &mut ids);
                    self.vars_owned(&ids)
                } else {
                    false
                }
            };
            if i < start.hashes || owned {
                kept.push(h);
            } else {
                hashes.push(h);
            }
        }
        self.hashes = kept;
        (pending, bounds, carriers, hashes)
    }

    /// Whether a record variable sits in `owned`: an unbound terminal var in `owned`, or, once
    /// fully resolved, any var of its binding chain in `owned`. A variant bound to an outer scope's
    /// unbound var is not owned by the inner scope.
    fn var_in_owned(&self, v: u32, owned: &std::collections::HashSet<u32>) -> bool {
        let z = self.zonk(&Ty::Var(v));
        if has_var(&z) {
            let mut ids = Vec::new();
            collect_ids(&z, &mut ids);
            ids.iter().any(|id| owned.contains(id))
        } else {
            let mut set = std::collections::HashSet::new();
            reachable_ids(self, &Ty::Var(v), &mut set);
            set.iter().any(|id| owned.contains(id))
        }
    }

    fn ty_in_owned(&self, t: &Ty, owned: &std::collections::HashSet<u32>) -> bool {
        let z = self.zonk(t);
        if has_var(&z) {
            let mut ids = Vec::new();
            collect_ids(&z, &mut ids);
            ids.iter().any(|id| owned.contains(id))
        } else {
            let mut set = std::collections::HashSet::new();
            reachable_ids(self, t, &mut set);
            set.iter().any(|id| owned.contains(id))
        }
    }

    /// Take every record whose vars are owned by `owned` (used at a scope's end).
    fn take_owned_records(
        &mut self,
        owned: &std::collections::HashSet<u32>,
    ) -> (
        Vec<Pending>,
        Vec<DeferredBound>,
        Vec<PendingCarrier>,
        Vec<PendingHash>,
    ) {
        let mut pending = Vec::new();
        let old = std::mem::take(&mut self.pending);
        let mut remap = vec![None; old.len()];
        let mut kept = Vec::with_capacity(old.len());
        for (i, p) in old.into_iter().enumerate() {
            if p.vars.iter().any(|(_, v)| self.var_in_owned(*v, owned)) {
                pending.push(p);
            } else {
                remap[i] = Some(kept.len());
                kept.push(p);
            }
        }
        self.pending = kept;
        let mut reads = HashMap::new();
        for (node, i) in std::mem::take(&mut self.reads) {
            if let Some(Some(n)) = remap.get(i) {
                reads.insert(node, *n);
            }
        }
        self.reads = reads;
        let mut bounds = Vec::new();
        let old = std::mem::take(&mut self.bounds);
        let mut kept = Vec::with_capacity(old.len());
        for b in old {
            let owned_b = b.map.values().any(|t| self.ty_in_owned(t, owned));
            if owned_b {
                bounds.push(b);
            } else {
                kept.push(b);
            }
        }
        self.bounds = kept;
        let mut carriers = Vec::new();
        let old = std::mem::take(&mut self.carriers);
        let mut remap = vec![None; old.len()];
        let mut kept = Vec::with_capacity(old.len());
        for (i, c) in old.into_iter().enumerate() {
            if self.var_in_owned(c.var, owned) {
                carriers.push(c);
            } else {
                remap[i] = Some(kept.len());
                kept.push(c);
            }
        }
        self.carriers = kept;
        let mut reads = HashMap::new();
        for (node, i) in std::mem::take(&mut self.carrier_reads) {
            if let Some(Some(n)) = remap.get(i) {
                reads.insert(node, *n);
            }
        }
        self.carrier_reads = reads;
        let mut hashes = Vec::new();
        let old = std::mem::take(&mut self.hashes);
        let mut kept = Vec::with_capacity(old.len());
        for h in old {
            if self.ty_in_owned(&h.ty, owned) {
                hashes.push(h);
            } else {
                kept.push(h);
            }
        }
        self.hashes = kept;
        (pending, bounds, carriers, hashes)
    }

    /// The payload of the pending `?x` whose variable is `v`: the one read of "what is known about
    /// an un-hinted `?x`".
    pub(super) fn present_payload(&self, v: u32) -> Option<Ty> {
        self.carriers
            .iter()
            .find(|c| c.var == v)
            .and_then(|c| match &c.kind {
                CarrierKind::Present(p) => Some(p.clone()),
                CarrierKind::Error => None,
            })
    }

    /// `t` with every bound var replaced by its binding, recursively.
    pub(super) fn zonk(&self, t: &Ty) -> Ty {
        if !self.any() || !has_var(t) {
            return t.clone();
        }
        map_ty(t, &mut |x| match x {
            Ty::Var(id) => Some(match self.binding(*id) {
                Some(b) => self.zonk(b),
                None => x.clone(),
            }),
            Ty::Int
            | Ty::Float
            | Ty::Bool
            | Ty::Str
            | Ty::Bytes
            | Ty::ByteArray
            | Ty::Nil
            | Ty::Never
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Func { .. }
            | Ty::Tuple(_)
            | Ty::Struct(..)
            | Ty::Enum(..)
            | Ty::Param(_)
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Channel(_)
            | Ty::Shared(_)
            | Ty::Atomic(_)
            | Ty::AtomicInt
            | Ty::RwShared(_)
            | Ty::Socket
            | Ty::Udp
            | Ty::Listener
            | Ty::Writer
            | Ty::Reader
            | Ty::Child
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown => None,
        })
    }

    /// `t` zonked; a type still holding an unbound var becomes `Unknown` as a whole. For a type that
    /// outlives its walk (an inferred return, a seeded global type).
    pub(super) fn settle(&self, t: &Ty) -> Ty {
        let z = self.zonk(t);
        if has_var(&z) { Ty::Unknown } else { z }
    }
}

/// TICKET-227 — an error value `!e` whose success type nothing pins.
pub(super) const ERR_VALUE_NEEDS_TYPE: &str = "a `!` value needs its type from an annotation: add `-> T!E` to the function, or annotate the binding, e.g. `w: int!str = !e`";

/// An error value `!e` whose success type nothing pinned yet: a `T!E` with an open success slot.
pub(super) fn open_err(t: &Ty) -> bool {
    matches!(t, Ty::Result(ok, _) if ok.is_unknown() || matches!(**ok, Ty::Var(_)))
}

/// An open `T!E` that a branch join keeps beside an arm it cannot join (`if c: 5 else: !"e"`), with
/// its success slot `Unknown`. Nothing wraps the other arm, so no compare may fill the `!e`'s
/// variable: the variable stays open, and the frame close reports [`ERR_VALUE_NEEDS_TYPE`] at the
/// `!e`, once. `None` if `t` is not an open `T!E`.
pub(super) fn sealed_open_err(t: &Ty) -> Option<Ty> {
    let Ty::Result(_, e) = t else { return None };
    open_err(t).then(|| Ty::Result(Box::new(Ty::Unknown), e.clone()))
}

/// Whether `t` mentions a `Ty::Var` anywhere.
pub(super) fn has_var(t: &Ty) -> bool {
    let mut found = false;
    let _ = map_ty(t, &mut |x| {
        found |= matches!(x, Ty::Var(_));
        None
    });
    found
}

/// Does `t` hold `never` anywhere but as the whole return of a fn type?
pub(super) fn misplaces_never(t: &Ty) -> bool {
    let mut found = false;
    map_ty(t, &mut |x| {
        found |= *x == Ty::Never;
        let Ty::Func { params, ret, .. } = x else {
            return None;
        };
        found |= params.iter().any(misplaces_never) || **ret != Ty::Never && misplaces_never(ret);
        Some(Ty::Unknown)
    });
    found
}

/// Rebuild `t`, replacing each node `f` answers `Some` for (its children are not visited).
pub(super) fn map_ty(t: &Ty, f: &mut dyn FnMut(&Ty) -> Option<Ty>) -> Ty {
    if let Some(r) = f(t) {
        return r;
    }
    let all = |ts: &[Ty], f: &mut dyn FnMut(&Ty) -> Option<Ty>| -> Vec<Ty> {
        ts.iter().map(|x| map_ty(x, f)).collect()
    };
    match t {
        Ty::List(x) => Ty::List(Box::new(map_ty(x, f))),
        Ty::Set(x) => Ty::Set(Box::new(map_ty(x, f))),
        Ty::Option(x) => Ty::Option(Box::new(map_ty(x, f))),
        Ty::Channel(x) => Ty::Channel(Box::new(map_ty(x, f))),
        Ty::Shared(x) => Ty::Shared(Box::new(map_ty(x, f))),
        Ty::Atomic(x) => Ty::Atomic(Box::new(map_ty(x, f))),
        Ty::RwShared(x) => Ty::RwShared(Box::new(map_ty(x, f))),
        Ty::Map(k, v) => Ty::Map(Box::new(map_ty(k, f)), Box::new(map_ty(v, f))),
        Ty::Result(k, v) => Ty::Result(Box::new(map_ty(k, f)), Box::new(map_ty(v, f))),
        Ty::Tuple(ts) => Ty::Tuple(all(ts, f)),
        Ty::Struct(n, a) => Ty::Struct(n.clone(), all(a, f)),
        Ty::Enum(n, a) => Ty::Enum(n.clone(), all(a, f)),
        Ty::Protocol(n, a) => Ty::Protocol(n.clone(), all(a, f)),
        Ty::Func {
            params,
            ret,
            labels,
            variadic,
        } => Ty::Func {
            params: all(params, f),
            ret: Box::new(map_ty(ret, f)),
            labels: labels.clone(),
            variadic: *variadic,
        },
        other @ Ty::Int
        | other @ Ty::Float
        | other @ Ty::Bool
        | other @ Ty::Str
        | other @ Ty::Bytes
        | other @ Ty::ByteArray
        | other @ Ty::Nil
        | other @ Ty::Never
        | other @ Ty::Param(_)
        | other @ Ty::AtomicInt
        | other @ Ty::Socket
        | other @ Ty::Udp
        | other @ Ty::Listener
        | other @ Ty::Writer
        | other @ Ty::Reader
        | other @ Ty::Child
        | other @ Ty::Ptr
        | other @ Ty::Width(_)
        | other @ Ty::Module(_)
        | other @ Ty::Unknown
        | other @ Ty::Var(_) => other.clone(),
    }
}

impl Checker {
    /// Bind the unbound vars of `a` and `b` so the two agree, walking both in parallel. A var meets
    /// a type that holds it (occurs check) or a callee's leaked `Ty::Param` (not a param in scope
    /// here): nothing binds. A TOP-LEVEL `Unknown` binds nothing (it determines nothing); a NESTED
    /// one binds the var to `Unknown` (the empty-collection sentinel `[].map(ident)`). A mismatch
    /// elsewhere binds what it can; the caller compares the zonked pair and rolls back.
    pub(super) fn solve(&self, a: &Ty, b: &Ty) {
        if !self.tyvars.borrow().any() || !(has_var(a) || has_var(b)) {
            return;
        }
        self.solve_at(a, b, true);
    }

    fn solve_at(&self, a: &Ty, b: &Ty, top: bool) {
        let (a, b) = {
            let s = self.tyvars.borrow();
            (s.zonk(a), s.zonk(b))
        };
        match (&a, &b) {
            (Ty::Var(x), Ty::Var(y)) => {
                if x != y {
                    // A `?x` variable is never bound to a plain variable: the plain one follows it.
                    let mut st = self.tyvars.borrow_mut();
                    let (px, py) = (
                        st.present_payload(*x).is_some(),
                        st.present_payload(*y).is_some(),
                    );
                    let (from, to) = match (px, py) {
                        (true, false) => (*y, *x),
                        (false, true) => (*x, *y),
                        _ if x > y => (*x, *y),
                        _ => (*y, *x),
                    };
                    st.bind(from, Ty::Var(to));
                }
            }
            // `never` is no type argument, as in `unify`.
            (Ty::Var(_), Ty::Never) | (Ty::Never, Ty::Var(_)) => {}
            (Ty::Var(x), t) | (t, Ty::Var(x)) => {
                if t.is_unknown() && top {
                    return;
                }
                let has_leak = |t: &Ty| {
                    !ty_all_holes(t, &|h| match h {
                        Ty::Param(n) => self.rigid_param(n, &[]),
                        Ty::Int
                        | Ty::Float
                        | Ty::Bool
                        | Ty::Str
                        | Ty::Bytes
                        | Ty::ByteArray
                        | Ty::Nil
                        | Ty::Never
                        | Ty::List(_)
                        | Ty::Map(..)
                        | Ty::Set(_)
                        | Ty::Func { .. }
                        | Ty::Tuple(_)
                        | Ty::Struct(..)
                        | Ty::Enum(..)
                        | Ty::Result(..)
                        | Ty::Option(_)
                        | Ty::Channel(_)
                        | Ty::Shared(_)
                        | Ty::Atomic(_)
                        | Ty::AtomicInt
                        | Ty::RwShared(_)
                        | Ty::Socket
                        | Ty::Udp
                        | Ty::Listener
                        | Ty::Writer
                        | Ty::Reader
                        | Ty::Child
                        | Ty::Ptr
                        | Ty::Width(_)
                        | Ty::Protocol(..)
                        | Ty::Module(_)
                        | Ty::Unknown
                        | Ty::Var(_) => true,
                    })
                };
                let leaked = has_leak(t);
                if mentions_var(t, *x) {
                    return;
                }
                // A var never binds to the empty-collection `Unknown` sentinel inside a compound
                // type: freshen each open hole to a fresh identity first.
                let freshened = if t.has_hole() {
                    Some(self.tyvars.borrow_mut().freshen_open(t))
                } else {
                    None
                };
                let t = freshened.as_ref().unwrap_or(t);
                // A `?x` binds only to a carrier. Beside a carrier it takes that carrier; under a
                // callee's `T?` / `T!E` it takes that carrier over its own payload; beside any
                // other type it is its default, `T?`.
                let present = self.tyvars.borrow().present_payload(*x);
                let t = match (present, t) {
                    (Some(p), Ty::Option(_)) if leaked => Ty::Option(Box::new(p)),
                    (Some(p), Ty::Result(_, e)) if leaked && !has_leak(e) => {
                        Ty::Result(Box::new(p), e.clone())
                    }
                    _ if leaked => return,
                    (Some(p), t) if t.carrier_parts().is_none() => Ty::Option(Box::new(p)),
                    _ => t.clone(),
                };
                self.tyvars.borrow_mut().bind(*x, t);
            }
            (Ty::Width(_), _) => self.solve_at(a.scalar(), &b, top),
            (_, Ty::Width(_)) => self.solve_at(&a, b.scalar(), top),
            (Ty::List(x), Ty::List(y))
            | (Ty::Set(x), Ty::Set(y))
            | (Ty::Option(x), Ty::Option(y))
            | (Ty::Channel(x), Ty::Channel(y))
            | (Ty::Shared(x), Ty::Shared(y))
            | (Ty::Atomic(x), Ty::Atomic(y))
            | (Ty::RwShared(x), Ty::RwShared(y)) => self.solve_at(x, y, false),
            (Ty::Map(k1, v1), Ty::Map(k2, v2)) | (Ty::Result(k1, v1), Ty::Result(k2, v2)) => {
                self.solve_at(k1, k2, false);
                self.solve_at(v1, v2, false);
            }
            (Ty::Struct(n1, a1), Ty::Struct(n2, a2))
            | (Ty::Enum(n1, a1), Ty::Enum(n2, a2))
            | (Ty::Protocol(n1, a1), Ty::Protocol(n2, a2))
                if n1 == n2 && a1.len() == a2.len() =>
            {
                a1.iter()
                    .zip(a2)
                    .for_each(|(x, y)| self.solve_at(x, y, false));
            }
            (Ty::Tuple(t1), Ty::Tuple(t2)) if t1.len() == t2.len() => {
                t1.iter()
                    .zip(t2)
                    .for_each(|(x, y)| self.solve_at(x, y, false));
            }
            _ => {
                if let (Some((p1, r1, v1)), Some((p2, r2, v2))) = (a.fn_parts(), b.fn_parts())
                    && p1.len() == p2.len()
                    && v1 == v2
                {
                    p1.iter()
                        .zip(p2)
                        .for_each(|(x, y)| self.solve_at(x, y, false));
                    self.solve_at(r1, r2, false);
                }
            }
        }
    }

    /// A generic fn value read that nothing pins at the read: one fresh var per type param, judged
    /// when the frame closes ([`Self::close_tyvar_frame`]). A re-walk of the same read node gets the
    /// same vars back.
    pub(super) fn defer_generic_fn_value(
        &mut self,
        node: crate::ast::NodeId,
        name: &str,
        sig: &FnSig,
        spelling: &str,
        span: Span,
        decode: bool,
    ) -> Ty {
        let mut s = self.tyvars.borrow_mut();
        let cached = (node.0 != 0)
            .then(|| s.reads.get(&node.0).copied())
            .flatten();
        let vars = match cached {
            Some(i) => s.pending[i].vars.clone(),
            None => {
                let vars: Vec<(String, u32)> = sig
                    .type_params
                    .iter()
                    .map(|tp| (tp.name.clone(), s.fresh()))
                    .collect();
                if node.0 != 0 {
                    let i = s.pending.len();
                    s.reads.insert(node.0, i);
                }
                s.pending.push(Pending {
                    node,
                    name: name.to_string(),
                    sig: sig.clone(),
                    spelling: spelling.to_string(),
                    span,
                    vars: vars.clone(),
                    decode,
                });
                vars
            }
        };
        let map: HashMap<String, Ty> = vars.into_iter().map(|(n, v)| (n, Ty::Var(v))).collect();
        subst(&fn_value_ty(sig), &map)
    }

    /// A generic fn argument in a slot whose params carry the empty-collection sentinel
    /// (`[].map(mk)`'s `fn(?) -> U`): bind its unbound vars to `Unknown`, which the verdict accepts.
    pub(super) fn sentinel_slot_arg(&self, decl: &Ty, arg_ty: &Ty) {
        if !fn_slot_params_have_unknown(decl) {
            return;
        }
        let z = self.zonk(arg_ty);
        let mut s = self.tyvars.borrow_mut();
        let _ = map_ty(&z, &mut |x| {
            if let Ty::Var(v) = x
                && s.binding(*v).is_none()
                && !s.var_owned(*v)
            {
                s.bind(*v, Ty::Unknown);
            }
            None
        });
    }

    /// The deferred read at `node` is a std.json decode: its verdict writes its record.
    pub(super) fn mark_decode_read(&self, node: crate::ast::NodeId) {
        let mut s = self.tyvars.borrow_mut();
        if let Some(&i) = s.reads.get(&node.0) {
            s.pending[i].decode = true;
        }
    }

    /// Mark the store, for a frame or a speculative walk.
    pub(super) fn tyvar_mark(&self) -> TyVarMark {
        self.tyvars.borrow().mark()
    }

    /// `t` zonked, or `Unknown` if it still holds an unbound var: for a type that outlives its walk.
    pub(super) fn settle(&self, t: &Ty) -> Ty {
        self.tyvars.borrow().settle(t)
    }

    /// `enforce_bounds` for a call whose bindings still hold a var: deferred to the frame verdict.
    pub(super) fn defer_bound(&self, b: DeferredBound) {
        self.tyvars.borrow_mut().bounds.push(b);
    }

    /// TICKET-227 — a `?x` / `!e` with no expected carrier in a fn body: a fresh var (the same one
    /// on a re-walk of `node`), judged at the frame close.
    pub(super) fn defer_carrier(&mut self, node: &Expr, kind: CarrierKind) -> u32 {
        let mut s = self.tyvars.borrow_mut();
        if let Some(&i) = s.carrier_reads.get(&node.id.0) {
            s.carriers[i].kind = kind;
            return s.carriers[i].var;
        }
        let var = s.fresh();
        s.carriers.push(PendingCarrier {
            node: node.id,
            span: node.span,
            var,
            kind,
        });
        let i = s.carriers.len() - 1;
        if node.id.0 != crate::ast::NodeId::SYNTH.0 {
            s.carrier_reads.insert(node.id.0, i);
        }
        var
    }

    /// TICKET-238 -- close the variables of ONE operand, inferred since `m`, and resolve its type.
    /// Every site that binds or destructures an operand calls it (`let`, `match`, `for`, `?.`,
    /// `??`, `?`, `else`, and a free closure's body: eight call sites), so a direct `?x` operand reaches the reader as `T?`.
    pub(super) fn close_operand(&mut self, m: TyVarMark, t: Ty) -> Ty {
        self.close_tyvar_frame(m);
        self.zonk(&t)
    }

    /// The frame verdict, over every read and bound recorded since `start`. A read whose vars are
    /// all bound meets its bounds (and a decode read writes its record, DEC-214). A read with a var
    /// still unbound is rejected with today's instantiate hint, and the var is bound to `Unknown`.
    /// A var bound to `Unknown` (the empty-collection sentinel) accepts silently, except for a
    /// decode read, whose value is compiled per `T`.
    pub(super) fn close_tyvar_frame(&mut self, start: TyVarMark) {
        let (pending, bounds, carriers, hashes) = {
            let mut s = self.tyvars.borrow_mut();
            if s.pending.len() <= start.pending
                && s.bounds.len() <= start.bounds
                && s.carriers.len() <= start.carriers
                && s.hashes.len() <= start.hashes
            {
                return;
            }
            s.take_frame_unowned(start)
        };
        self.judge_pending_list(pending);
        self.judge_carriers_list(carriers);
        self.judge_bounds_list(bounds, start.slots);
        self.judge_hashes_list(hashes);
    }

    /// Defer a Hashable rejection for a map key / set element whose type still holds an open var.
    pub(super) fn defer_hashable(&mut self, ty: Ty, span: Span, what: &'static str) {
        self.tyvars
            .borrow_mut()
            .hashes
            .push(PendingHash { ty, span, what });
    }

    fn judge_hashes_list(&mut self, hashes: Vec<PendingHash>) {
        for h in hashes {
            let z = self.zonk(&h.ty);
            if z.is_unknown() || has_var(&z) || z.has_hole() {
                continue;
            }
            if let Some(why) = self.key_ty_reject(&z) {
                self.error(h.span, format!("{} {why}", h.what));
            }
        }
    }

    fn judge_pending_list(&mut self, pending: Vec<Pending>) {
        for p in pending {
            let before = self.errors.len();
            let map: HashMap<String, Ty> = p
                .vars
                .iter()
                .map(|(n, v)| (n.clone(), self.zonk(&Ty::Var(*v))))
                .collect();
            let unbound = map.values().any(has_var);
            let unknown = map.values().any(|t| !ty_all_holes(t, &|h| !h.is_unknown()));
            if unbound || (p.decode && unknown) {
                let vs: Vec<u32> = p.vars.iter().map(|(_, v)| *v).collect();
                if !self.tyvars.borrow().all_owners_failed(&vs) {
                    self.reject_undetermined_generic_fn_value(&p.name, &p.sig, &p.spelling, p.span);
                }
                {
                    let mut s = self.tyvars.borrow_mut();
                    for (_, v) in &p.vars {
                        if s.binding(*v).is_none() {
                            s.bind(*v, Ty::Unknown);
                        }
                    }
                }
                if self.errors.len() > before {
                    self.fail_owners_of_vars(&vs);
                }
                continue;
            }
            if unknown {
                continue;
            }
            self.enforce_bounds(&p.sig.type_params, &p.sig.type_params, &map, p.span);
            self.enforce_bounds(&p.sig.where_bounds, &p.sig.type_params, &map, p.span);
            if self.errors.len() > before {
                let vs: Vec<u32> = p.vars.iter().map(|(_, v)| *v).collect();
                self.fail_owners_of_vars(&vs);
            }
            if p.decode {
                let refined = subst(&fn_value_ty(&p.sig), &map);
                self.record_decode_value(p.node, refined, p.span);
            }
        }
    }

    fn judge_bounds_list(&mut self, bounds: Vec<DeferredBound>, slots: usize) {
        for b in bounds {
            let map: HashMap<String, Ty> = b
                .map
                .iter()
                .map(|(n, t)| (n.clone(), self.zonk(t)))
                .collect();
            if !map.values().any(has_var) {
                self.enforce_bounds(&b.params, &b.owner, &map, b.span);
            } else if map.values().any(|t| older_var(t, slots)) {
                self.tyvars.borrow_mut().bounds.push(b);
            } else {
                // At a scope end an owned var is judged by the owner verdict; a transient one is
                // the same internal condition as before.
                let live_owned = {
                    let s = self.tyvars.borrow();
                    map.values().any(|t| {
                        let mut ids = Vec::new();
                        collect_ids(t, &mut ids);
                        s.vars_owned(&ids)
                    })
                };
                if !live_owned {
                    self.error(
                        b.span,
                        "internal: a bound still holds a type variable when its statement closes"
                            .to_string(),
                    );
                }
            }
        }
    }

    fn judge_carriers_list(&mut self, carriers: Vec<PendingCarrier>) {
        let (present, error): (Vec<_>, Vec<_>) = carriers
            .into_iter()
            .partition(|c| matches!(c.kind, CarrierKind::Present(_)));
        for c in present.into_iter().chain(error) {
            let before = self.errors.len();
            let v = c.var;
            self.judge_carrier(c);
            if self.errors.len() > before {
                self.fail_owners_of_vars(&[v]);
            }
        }
    }

    /// The verdict on every `?x` / `!e` created since `start`: every `?x` first, so an `!e` beside
    /// one reads the success type it pinned, in either order.
    fn judge_carriers(&mut self, start: TyVarMark) {
        let carriers: Vec<PendingCarrier> = {
            let mut s = self.tyvars.borrow_mut();
            let old = std::mem::take(&mut s.carriers);
            let mut remap = vec![None; old.len()];
            let mut kept = Vec::new();
            let mut taken = Vec::new();
            for (i, c) in old.into_iter().enumerate() {
                if i >= start.carriers && !s.var_owned(c.var) {
                    taken.push(c);
                } else {
                    remap[i] = Some(kept.len());
                    kept.push(c);
                }
            }
            s.carriers = kept;
            let mut reads = HashMap::new();
            for (node, i) in std::mem::take(&mut s.carrier_reads) {
                if let Some(Some(n)) = remap.get(i) {
                    reads.insert(node, *n);
                }
            }
            s.carrier_reads = reads;
            taken
        };
        self.judge_carriers_list(carriers);
    }

    fn fail_owners_of_vars(&mut self, vars: &[u32]) {
        let mut s = self.tyvars.borrow_mut();
        let n = s.open.len();
        for i in 0..n {
            if !s.open[i].live {
                continue;
            }
            let z = s.zonk(&s.open[i].ty);
            if mentions_any(&s.open[i].ty, vars) || mentions_any(&z, vars) {
                s.open[i].failed = true;
            }
        }
    }

    /// Mark whichever live open binding reaches `t` as failed (an already-reported mismatch or
    /// unbound-use error suppresses only the duplicate scope-end error).
    pub(super) fn fail_owners_of_ty(&mut self, t: &Ty) {
        let mut ids = Vec::new();
        collect_ids(t, &mut ids);
        self.fail_owners_of_vars(&ids);
    }

    /// A use that needs a concrete type on a completely unbound variable: report the one error at
    /// the use, record no compiler decision, and mark the owning binding failed so the scope end
    /// does not repeat it.
    pub(super) fn unbound_use_error(&mut self, span: Span, t: &Ty) -> Ty {
        let _ = t;
        self.error(
            span,
            "this value's type is not known here — annotate the binding that declares it (e.g. `xs: List[int] = ...`)"
                .to_string(),
        );
        self.fail_owners_of_ty(t);
        Ty::Unknown
    }

    /// A bare pending `?x` variable read as a carrier defaults to `T?` at the carrier use; every
    /// other open type is returned unchanged.
    pub(super) fn default_present_var(&mut self, t: Ty) -> Ty {
        loop {
            let z = self.zonk(&t);
            let hits: Vec<(u32, Ty)> = {
                let s = self.tyvars.borrow();
                let mut out = Vec::new();
                let _ = map_ty(&z, &mut |x| {
                    if let Ty::Var(v) = x
                        && let Some(p) = s.present_payload(*v)
                    {
                        out.push((*v, p));
                    }
                    None
                });
                out
            };
            let Some((v, p)) = hits
                .into_iter()
                .find(|(v, p)| !mentions_var(p, *v) && self.tyvars.borrow().binding(*v).is_none())
            else {
                return z;
            };
            self.tyvars.borrow_mut().bind(v, Ty::Option(Box::new(p)));
        }
    }

    /// Would unifying `a` and `b` put a variable inside its own binding (the occurs check)? The
    /// caller reports one cycle error at the use instead of an opaque mismatch.
    pub(super) fn occurs_conflict(&self, a: &Ty, b: &Ty) -> bool {
        let (a, b) = (self.zonk(a), self.zonk(b));
        fn go(a: &Ty, b: &Ty) -> bool {
            use Ty::*;
            match (a, b) {
                (Var(x), Var(y)) => x != y && (mentions_var(b, *x) || mentions_var(a, *y)),
                (Var(x), t) => mentions_var(t, *x),
                (t, Var(x)) => mentions_var(t, *x),
                (List(x), List(y))
                | (Set(x), Set(y))
                | (Option(x), Option(y))
                | (Channel(x), Channel(y))
                | (Shared(x), Shared(y))
                | (Atomic(x), Atomic(y))
                | (RwShared(x), RwShared(y)) => go(x, y),
                (Map(k1, v1), Map(k2, v2)) | (Result(k1, v1), Result(k2, v2)) => {
                    go(k1, k2) || go(v1, v2)
                }
                (Struct(n1, a1), Struct(n2, a2))
                | (Enum(n1, a1), Enum(n2, a2))
                | (Protocol(n1, a1), Protocol(n2, a2))
                    if n1 == n2 && a1.len() == a2.len() =>
                {
                    a1.iter().zip(a2).any(|(x, y)| go(x, y))
                }
                (Tuple(t1), Tuple(t2)) if t1.len() == t2.len() => {
                    t1.iter().zip(t2).any(|(x, y)| go(x, y))
                }
                (
                    Func {
                        params: p1,
                        ret: r1,
                        ..
                    },
                    Func {
                        params: p2,
                        ret: r2,
                        ..
                    },
                ) if p1.len() == p2.len() => p1.iter().zip(p2).any(|(x, y)| go(x, y)) || go(r1, r2),
                _ => false,
            }
        }
        go(&a, &b)
    }

    /// Whether `t` is open: a nested `Unknown` hole or a `Var` (callers pass a zonked type).
    pub(super) fn is_open_ty(&self, t: &Ty) -> bool {
        let z = self.zonk(t);
        z.has_open_slot()
    }

    pub(super) fn fresh_tyvar(&self) -> u32 {
        self.tyvars.borrow_mut().fresh()
    }

    /// Register (if it newly owns at least one open variable) a local unannotated binding whose
    /// stored type keeps an open slot; returns the type with nested `Unknown` holes freshened to
    /// fresh `Ty::Var`s.
    pub(super) fn register_open_binding(
        &mut self,
        name: &str,
        span: Span,
        site: BindSite,
        ty: &Ty,
    ) -> Ty {
        let t = self.tyvars.borrow_mut().freshen_open(ty);
        let unbound = {
            let s = self.tyvars.borrow();
            let z = s.zonk(&t);
            let mut ids = Vec::new();
            collect_ids(&z, &mut ids);
            ids
        };
        let new_owner = {
            let s = self.tyvars.borrow();
            unbound.iter().any(|v| !s.var_owned(*v))
        };
        if new_owner {
            let scope = self.scopes.len().saturating_sub(1);
            let id = {
                let mut s = self.tyvars.borrow_mut();
                let id = s.open.len();
                s.open.push(OpenBinding {
                    name: name.to_string(),
                    span,
                    site,
                    ty: t.clone(),
                    failed: false,
                    live: true,
                });
                id
            };
            if let Some(list) = self.open_scopes.get_mut(scope) {
                list.push(id);
            }
        }
        t
    }

    /// The scope-end verdict on its open local bindings: judge their deferred records, report one
    /// unresolved-variable error per binding at its own span, and retire their state.
    pub(super) fn judge_open_scope(&mut self, scope: usize) {
        let ids = self.open_scopes.get(scope).cloned().unwrap_or_default();
        if ids.is_empty() {
            return;
        }
        let owned = {
            let s = self.tyvars.borrow();
            let mut outer = std::collections::HashSet::new();
            for (sc, list) in self.open_scopes.iter().enumerate() {
                if sc == scope {
                    continue;
                }
                for &id in list {
                    if let Some(ob) = s.open.get(id)
                        && ob.live
                    {
                        reachable_ids(&s, &ob.ty, &mut outer);
                    }
                }
            }
            let mut set = std::collections::HashSet::new();
            for &id in &ids {
                if let Some(ob) = s.open.get(id)
                    && ob.live
                {
                    reachable_ids(&s, &ob.ty, &mut set);
                }
            }
            set.retain(|id| !outer.contains(id));
            set
        };
        let (pending, bounds, carriers, hashes) = {
            let mut s = self.tyvars.borrow_mut();
            s.take_owned_records(&owned)
        };
        self.judge_pending_list(pending);
        self.judge_carriers_list(carriers);
        self.judge_bounds_list(bounds, 0);
        self.judge_hashes_list(hashes);
        for id in ids {
            let info = {
                let mut s = self.tyvars.borrow_mut();
                match s.open.get_mut(id) {
                    Some(ob) if ob.live => {
                        let out = (ob.name.clone(), ob.span, ob.site, ob.ty.clone(), ob.failed);
                        ob.live = false;
                        Some(out)
                    }
                    _ => None,
                }
            };
            if let Some((name, span, site, ty, failed)) = info {
                let z = self.zonk(&ty);
                let owned_here = self.tyvars.borrow().ty_in_owned(&ty, &owned);
                if !failed && owned_here && (z.has_hole() || has_var(&z)) {
                    self.error(span, super::setup::open_binding_message(&name, &z, site));
                    // Retire the unresolved variables so nothing outer compares against a dangling var.
                    let mut ids = Vec::new();
                    collect_ids(&z, &mut ids);
                    let mut s = self.tyvars.borrow_mut();
                    for v in ids {
                        if owned.contains(&v) && s.binding(v).is_none() {
                            s.bind(v, Ty::Unknown);
                        }
                    }
                }
            }
        }
    }

    /// The carriers of one operand, judged, and its type resolved; reads and bounds stay pending.
    /// For the return-inference walk, which is rolled back and reports no generic read.
    pub(super) fn close_carriers(&mut self, m: TyVarMark, t: Ty) -> Ty {
        self.judge_carriers(m);
        self.zonk(&t)
    }

    /// TICKET-227 — the frame verdict on one `?x` / `!e`. An unpinned `?x` is optional; a `?x`
    /// pinned to `T?` / `T!E` wraps as `Some` / `Ok`. An unpinned `!e` is an error.
    fn judge_carrier(&mut self, c: PendingCarrier) {
        let z = self.zonk(&Ty::Var(c.var));
        match c.kind {
            CarrierKind::Present(t) => match &z {
                Ty::Var(v) => {
                    self.tyvars.borrow_mut().bind(*v, Ty::Option(Box::new(t)));
                    self.record_wrap(c.node, crate::checker::Wrap::Some, c.span);
                }
                Ty::Option(p) if self.assignable(p, &t) => {
                    self.record_wrap(c.node, crate::checker::Wrap::Some, c.span);
                }
                Ty::Result(p, _) if self.assignable(p, &t) => {
                    self.record_wrap(c.node, crate::checker::Wrap::Ok, c.span);
                }
                // A var another compare bound to `Unknown` (`ys := [y]; ys = []`) pinned
                // nothing: the `?x` keeps the unpinned default, an optional.
                z @ Ty::Int
                | z @ Ty::Float
                | z @ Ty::Bool
                | z @ Ty::Str
                | z @ Ty::Bytes
                | z @ Ty::ByteArray
                | z @ Ty::Nil
                | z @ Ty::List(_)
                | z @ Ty::Map(..)
                | z @ Ty::Set(_)
                | z @ Ty::Func { .. }
                | z @ Ty::Tuple(_)
                | z @ Ty::Struct(..)
                | z @ Ty::Enum(..)
                | z @ Ty::Param(_)
                | z @ Ty::Result(..)
                | z @ Ty::Option(_)
                | z @ Ty::Channel(_)
                | z @ Ty::Shared(_)
                | z @ Ty::Atomic(_)
                | z @ Ty::AtomicInt
                | z @ Ty::RwShared(_)
                | z @ Ty::Socket
                | z @ Ty::Udp
                | z @ Ty::Listener
                | z @ Ty::Writer
                | z @ Ty::Reader
                | z @ Ty::Child
                | z @ Ty::Ptr
                | z @ Ty::Width(_)
                | z @ Ty::Protocol(..)
                | z @ Ty::Module(_)
                | z @ Ty::Unknown
                    if z.is_unknown() =>
                {
                    self.record_wrap(c.node, crate::checker::Wrap::Some, c.span);
                }
                z @ Ty::Int
                | z @ Ty::Float
                | z @ Ty::Bool
                | z @ Ty::Str
                | z @ Ty::Bytes
                | z @ Ty::ByteArray
                | z @ Ty::Nil
                | z @ Ty::Never
                | z @ Ty::List(_)
                | z @ Ty::Map(..)
                | z @ Ty::Set(_)
                | z @ Ty::Func { .. }
                | z @ Ty::Tuple(_)
                | z @ Ty::Struct(..)
                | z @ Ty::Enum(..)
                | z @ Ty::Param(_)
                | z @ Ty::Result(..)
                | z @ Ty::Option(_)
                | z @ Ty::Channel(_)
                | z @ Ty::Shared(_)
                | z @ Ty::Atomic(_)
                | z @ Ty::AtomicInt
                | z @ Ty::RwShared(_)
                | z @ Ty::Socket
                | z @ Ty::Udp
                | z @ Ty::Listener
                | z @ Ty::Writer
                | z @ Ty::Reader
                | z @ Ty::Child
                | z @ Ty::Ptr
                | z @ Ty::Width(_)
                | z @ Ty::Protocol(..)
                | z @ Ty::Module(_)
                | z @ Ty::Unknown => {
                    let carrier = z.carrier_parts().map_or(Wrap::Some, |(w, _, _)| w);
                    let p = z.slot_payload().clone();
                    self.error(c.span, self.wrap_payload_mismatch(carrier, &p, &t))
                }
            },
            CarrierKind::Error => {
                if let Ty::Var(v) = z {
                    self.error(c.span, ERR_VALUE_NEEDS_TYPE.to_string());
                    self.tyvars.borrow_mut().bind(v, Ty::Unknown);
                }
            }
        }
    }

    /// The text of variable `v` in a message: its bound type, its `T?` default when it is a
    /// pending `?x`, else the example type `int`; any still-unbound nested var is filled with
    /// `int` so no placeholder reaches a message.
    pub(super) fn var_text(&self, v: u32) -> String {
        let z = self.zonk(&Ty::Var(v));
        let t = if let Ty::Var(v) = z {
            let present = self.tyvars.borrow().present_payload(v);
            match present {
                Some(p) => Ty::Option(Box::new(self.zonk(&p))),
                None => Ty::Int,
            }
        } else {
            z
        };
        let filled = map_ty(&t, &mut |x| match x {
            Ty::Var(_) => Some(Ty::Int),
            Ty::Int
            | Ty::Float
            | Ty::Bool
            | Ty::Str
            | Ty::Bytes
            | Ty::ByteArray
            | Ty::Nil
            | Ty::Never
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Func { .. }
            | Ty::Tuple(_)
            | Ty::Struct(..)
            | Ty::Enum(..)
            | Ty::Param(_)
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Channel(_)
            | Ty::Shared(_)
            | Ty::Atomic(_)
            | Ty::AtomicInt
            | Ty::RwShared(_)
            | Ty::Socket
            | Ty::Udp
            | Ty::Listener
            | Ty::Writer
            | Ty::Reader
            | Ty::Child
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown => None,
        });
        filled.to_string()
    }

    /// A value type as a same-statement sibling that fills an open slot reads it: every unbound
    /// `?x` inside it, at any depth, is its default, `T?`, from here on — unless it belongs to a
    /// live local open binding, whose scope end owns the verdict.
    pub(super) fn pinning_value_ty(&mut self, t: &Ty) -> Ty {
        loop {
            let z = self.zonk(t);
            let hits: Vec<(u32, Ty)> = {
                let s = self.tyvars.borrow();
                let mut out = Vec::new();
                let _ = map_ty(&z, &mut |x| {
                    if let Ty::Var(v) = x
                        && let Some(p) = s.present_payload(*v)
                    {
                        out.push((*v, p));
                    }
                    None
                });
                out.into_iter().filter(|(v, _)| !s.var_owned(*v)).collect()
            };
            let Some((v, p)) = hits.into_iter().next() else {
                return z;
            };
            self.tyvars.borrow_mut().bind(v, Ty::Option(Box::new(p)));
        }
    }

    /// `t` with its bound vars substituted.
    pub(super) fn zonk(&self, t: &Ty) -> Ty {
        self.tyvars.borrow().zonk(t)
    }

    /// The checker's one type compare outside `ty.rs` and `assignable`: `compatible` after `solve`.
    /// A `false` answer rolls back the bindings this call made. A new compare site calls this, never
    /// the free `compatible`, which declines on an unbound var.
    pub(super) fn join_ty(&self, a: &Ty, b: &Ty) -> bool {
        if !self.tyvars.borrow().any() || !(has_var(a) || has_var(b)) {
            return compatible(a, b);
        }
        let m = self.tyvars.borrow().mark();
        self.solve(a, b);
        let ok = compatible(&self.zonk(a), &self.zonk(b));
        if !ok {
            self.tyvars.borrow_mut().rollback(m);
        }
        ok
    }

    /// The one join of two sibling value types: `None` when they do not join, else the first with
    /// its open slots filled from the second (`merge_unknown`). Every fold over branch or element
    /// types calls this, so no fold keeps the first sibling's open type.
    pub(super) fn join_fill(&self, a: &Ty, b: &Ty) -> Option<Ty> {
        self.join_read(a, b).then(|| super::merge_unknown(a, b))
    }

    /// [`Self::join_ty`] where `b` is only read into the place of an `a`, so a `never` in it fits.
    pub(super) fn join_read(&self, a: &Ty, b: &Ty) -> bool {
        self.join_ty(a, &super::widen_never(a, b))
    }
}

/// Whether `t` mentions a var created before slot `n`: one an enclosing frame owns.
fn older_var(t: &Ty, n: usize) -> bool {
    let mut found = false;
    let _ = map_ty(t, &mut |x| {
        found |= matches!(x, Ty::Var(v) if (*v as usize) < n);
        None
    });
    found
}

/// Rebuild `t` replacing each nested `Unknown` with `fresh()`. The top-level call is expected to
/// skip a bare top-level `Unknown` itself; a `fn` return `Unknown` is no hole (`Ty::has_hole`).
fn freshen_ty(t: &Ty, fresh: &mut dyn FnMut() -> u32) -> Ty {
    let v = |ts: &[Ty], f: &mut dyn FnMut() -> u32| ts.iter().map(|x| freshen_ty(x, f)).collect();
    let b = |x: &Ty, f: &mut dyn FnMut() -> u32| Box::new(freshen_ty(x, f));
    match t {
        Ty::Unknown => Ty::Var(fresh()),
        Ty::List(x) => Ty::List(b(x, fresh)),
        Ty::Set(x) => Ty::Set(b(x, fresh)),
        Ty::Option(x) => Ty::Option(b(x, fresh)),
        Ty::Channel(x) => Ty::Channel(b(x, fresh)),
        Ty::Shared(x) => Ty::Shared(b(x, fresh)),
        Ty::Atomic(x) => Ty::Atomic(b(x, fresh)),
        Ty::RwShared(x) => Ty::RwShared(b(x, fresh)),
        Ty::Map(k, x) => Ty::Map(b(k, fresh), b(x, fresh)),
        Ty::Result(k, x) => Ty::Result(b(k, fresh), b(x, fresh)),
        Ty::Struct(n, a) => Ty::Struct(n.clone(), v(a, fresh)),
        Ty::Enum(n, a) => Ty::Enum(n.clone(), v(a, fresh)),
        Ty::Protocol(n, a) => Ty::Protocol(n.clone(), v(a, fresh)),
        Ty::Tuple(ts) => Ty::Tuple(v(ts, fresh)),
        Ty::Func {
            params,
            ret,
            labels,
            variadic,
        } => Ty::Func {
            params: v(params, fresh),
            ret: if ret.is_unknown() {
                ret.clone()
            } else {
                b(ret, fresh)
            },
            labels: labels.clone(),
            variadic: *variadic,
        },
        other @ Ty::Int
        | other @ Ty::Float
        | other @ Ty::Bool
        | other @ Ty::Str
        | other @ Ty::Bytes
        | other @ Ty::ByteArray
        | other @ Ty::Nil
        | other @ Ty::Never
        | other @ Ty::Param(_)
        | other @ Ty::AtomicInt
        | other @ Ty::Socket
        | other @ Ty::Udp
        | other @ Ty::Listener
        | other @ Ty::Writer
        | other @ Ty::Reader
        | other @ Ty::Child
        | other @ Ty::Ptr
        | other @ Ty::Width(_)
        | other @ Ty::Module(_)
        | other @ Ty::Var(_) => other.clone(),
    }
}

/// Whether `t` mentions var `id`.
fn mentions_id(t: &Ty, id: u32) -> bool {
    let mut found = false;
    let _ = map_ty(t, &mut |x| {
        found |= matches!(x, Ty::Var(v) if *v == id);
        None
    });
    found
}

/// Collect every var id mentioned in `t`.
fn collect_ids(t: &Ty, out: &mut Vec<u32>) {
    let _ = map_ty(t, &mut |x| {
        if let Ty::Var(v) = x {
            out.push(*v);
        }
        None
    });
}

/// Whether `t` mentions any var in `ids`.
fn mentions_any(t: &Ty, ids: &[u32]) -> bool {
    ids.iter().any(|id| mentions_id(t, *id))
}

/// Every var id reachable from `t`, following bound vars.
fn reachable_ids(s: &TyVars, t: &Ty, out: &mut std::collections::HashSet<u32>) {
    let mut direct = Vec::new();
    collect_ids(t, &mut direct);
    for id in direct {
        if out.insert(id)
            && let Some(b) = s.binding(id)
        {
            reachable_ids(s, b, out);
        }
    }
}

/// Whether `t` mentions var `id` (the occurs check).
fn mentions_var(t: &Ty, id: u32) -> bool {
    let mut found = false;
    let _ = map_ty(t, &mut |x| {
        found |= matches!(x, Ty::Var(v) if *v == id);
        None
    });
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn func(p: Ty, r: Ty) -> Ty {
        Ty::Func {
            params: vec![p],
            ret: Box::new(r),
            labels: FnLabels::default(),
            variadic: crate::ast::Variadic::No,
        }
    }

    #[test]
    fn solve_binds_through_func_params() {
        let c = Checker::new();
        let v = c.tyvars.borrow_mut().fresh();
        assert!(c.join_ty(&func(Ty::Var(v), Ty::Var(v)), &func(Ty::Int, Ty::Int)));
        assert_eq!(c.zonk(&Ty::Var(v)), Ty::Int);
        // A mismatch rolls its own bindings back.
        let w = c.tyvars.borrow_mut().fresh();
        assert!(!c.join_ty(&func(Ty::Var(w), Ty::Str), &func(Ty::Int, Ty::Int)));
        assert_eq!(c.zonk(&Ty::Var(w)), Ty::Var(w));
    }

    #[test]
    fn rollback_retires_new_vars_and_unbinds_old() {
        let mut s = TyVars::default();
        let old = s.fresh();
        let m = s.mark();
        s.bind(old, Ty::Int);
        let new = s.fresh();
        s.rollback(m);
        assert_eq!(s.zonk(&Ty::Var(old)), Ty::Var(old));
        assert_eq!(s.zonk(&Ty::Var(new)), Ty::Unknown);
    }

    #[test]
    fn settle_collapses_an_unbound_var_to_unknown() {
        let mut s = TyVars::default();
        let a = s.fresh();
        let b = s.fresh();
        s.bind(a, Ty::Int);
        assert_eq!(s.settle(&Ty::list(Ty::Var(a))), Ty::list(Ty::Int));
        assert_eq!(s.settle(&Ty::list(Ty::Var(b))), Ty::Unknown);
    }
}
