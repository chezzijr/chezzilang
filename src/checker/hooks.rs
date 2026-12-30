//! Checker: operator hooks: hook verdicts and tables, conformance obligations, requirement
//! matching, native satisfaction.
//! Split out of `src/checker/proto.rs`. `super::*` is the parent module.

use super::proto::HookMiss;
use super::proto::ReqMiss;
use super::satisfies::{is_subsumed, listings_text, own_type_args};
use super::tyvar::map_ty;
use super::*;
use std::collections::{HashMap, HashSet};

impl Checker {
    /// TICKET-250 — is the method of declared type `ty` named by `hook` that hook?
    /// [`Self::hook_verdict`]'s `Ok`: the method's signature with the owner's type
    /// arguments substituted in, and the protocol's type parameters as that signature binds them.
    pub(super) fn hook_method(&self, ty: &Ty, hook: Hook) -> Option<(FnSig, HashMap<String, Ty>)> {
        self.hook_verdict(ty, hook).ok()
    }

    /// Does the run time call `hook`'s method of `ty` for its operator? True when the method is
    /// the hook of the declaration: for this instantiation ([`Self::hook_method`]), or for the
    /// instantiations that satisfy the method's own `where` bound (`HookMiss::Bound`). The hook
    /// table has one bit per declared type, so a reader that grants a hookless path (a constant
    /// hash, structural equality, the other iteration hook) asks this, never `hook_method`.
    pub(super) fn declares_hook(&self, ty: &Ty, hook: Hook) -> bool {
        match self.hook_verdict(ty, hook) {
            Ok(_) | Err(HookMiss::Bound(_)) => true,
            Err(HookMiss::Absent | HookMiss::Static | HookMiss::Shape(_)) => false,
        }
    }

    /// The `Iterator[T]` bound has ONE element type for a type: `s.next()`, `for q in s`,
    /// `List(s)` and the recovery of `T` all read it. `for` and `List()` run `iter` where the
    /// declaration has that hook and `s.next()` runs `next`, so a declaration whose two hooks
    /// yield different element types has no such type: `Err` names both, read at the
    /// DECLARATION, so every instantiation gets one answer. `Ok` is what iterating `ty` yields
    /// ([`Checker::iterable_elem`]).
    pub(super) fn iterator_bound_elem(&self, ty: &Ty) -> Result<Option<Ty>, String> {
        let decl = self.declaration_of(ty).unwrap_or_else(|| ty.clone());
        let called = |hook: Hook| {
            self.declares_hook(&decl, hook)
                .then(|| self.hook_candidate(&decl, hook))
                .flatten()
        };
        let next = called(Hook::Next).and_then(|sig| Self::next_ret_elem(sig.ret));
        let iter = called(Hook::Iter).and_then(|sig| Self::iter_ret_elem(sig.ret));
        match (next, iter) {
            (Some(next), Some(iter)) if next != iter => Err(format!(
                "('next' yields {next}, 'iter' yields {iter}); the bound needs one element type. \
                 Bound the parameter `Iterable[{iter}]`, or make both hooks yield the same type"
            )),
            (Some(_) | None, Some(_) | None) => Ok(self.iterable_elem(ty)),
        }
    }

    /// The declaration that the declared type `ty` instantiates (`Key[int]` -> `Key[T]`), or
    /// `None` when `ty` is that declaration itself or is not a struct or an enum.
    fn declaration_of(&self, ty: &Ty) -> Option<Ty> {
        let own = |tps: &[TyParam]| tps.iter().map(|tp| Ty::Param(tp.name.clone())).collect();
        let decl = match ty {
            Ty::Struct(key, _) => {
                Ty::Struct(key.clone(), own(&self.struct_shape(key)?.type_params))
            }
            Ty::Enum(key, _) => Ty::enum_ty(key.clone(), own(self.enum_type_params_of(key)?)),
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
            | Ty::Param(_)
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Channel(_)
            | Ty::Shared(_)
            | Ty::Atomic(_)
            | Ty::AtomicInt
            | Ty::RwShared(_)
            | Ty::Fd
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => return None,
        };
        (decl != *ty).then_some(decl)
    }

    /// Does `ty`'s own declaration list `protocol`? The hook gate: a method is the hook of an
    /// operator, `print` or `for` only when the type wrote the hook's protocol in its list, or a
    /// protocol that embeds it. An unlisted method of the hook's name is an ordinary method (never a
    /// warning, never called by the VM). A `Ty::Param` forwards through its declared bounds. The
    /// protocol's type arguments are not part of a hook's identity (`Iterable[int]` lists
    /// `Iterable` for the `iter` hook), so the parent walk ignores them.
    pub(super) fn lists_protocol(&self, ty: &Ty, protocol: &str) -> bool {
        // A native struct dispatches no hook.
        let native = matches!(ty, Ty::Struct(k, _)
            if self.struct_shape(k).is_none_or(|info| info.field_slots.is_none()));
        !native && self.declares_protocol(ty, protocol)
    }

    /// [`Self::lists_protocol`], for a native struct (`Match`) too: its fields have the `==` and the
    /// display that its declaration lists.
    pub(super) fn declares_protocol(&self, ty: &Ty, protocol: &str) -> bool {
        let want = self.protocol_key(protocol);
        // A hook's protocol ARGUMENTS are not part of its identity, so the parent walk treats them
        // as open. The closure is the one `protocol_provides` satisfaction uses.
        let wildcard = vec![
            Ty::Unknown;
            self.protocol_shape(protocol)
                .map_or(0, |pi| pi.type_params.len())
        ];
        let has = |listed: &[TyBound]| {
            listed.iter().any(|b| {
                self.protocol_key(&b.name) == want
                    || self.protocol_provides(&b.name, &b.args, protocol, &wildcard)
            })
        };
        match ty {
            Ty::Param(name) => self.type_params.get(name).is_some_and(|bs| {
                bs.iter()
                    .any(|b| self.protocol_provides(&b.name, &b.args, protocol, &[]))
            }),
            Ty::Struct(k, _) => self.struct_shape(k).is_some_and(|info| has(&info.listed)),
            Ty::Enum(k, _) => self.enum_listed_of(k).is_some_and(|listed| has(listed)),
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
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Channel(_)
            | Ty::Shared(_)
            | Ty::Atomic(_)
            | Ty::AtomicInt
            | Ty::RwShared(_)
            | Ty::Fd
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => false,
        }
    }

    /// The type arguments with which `ty` is a `protocol`: the ONE owner that inference, bounds,
    /// `P.m(x)` and an inherited default read. The declaration's list says it (conformance is
    /// nominal), in `ty`'s own instantiation; a type parameter's bounds and a protocol value's own
    /// arguments are its list. One entry per distinct answer: empty when `ty` lists no such
    /// protocol, two for `struct S(P[int], P[str])`. It does not ask whether this instantiation
    /// conforms ([`Self::satisfies_args`] does).
    pub(super) fn protocol_args(&self, ty: &Ty, protocol: &str) -> Vec<Vec<Ty>> {
        let Some(pinfo) = self.protocol_shape(protocol) else {
            return Vec::new();
        };
        let ty = ty.scalar();
        // A type meets a bundle by its parts, so its parts give the bundle's arguments.
        if pinfo.is_bundle() && !matches!(ty, Ty::Param(_) | Ty::Protocol(..)) {
            // Each part may give several answers; the bundle's are the ones on which all parts agree.
            let mut maps: Vec<HashMap<String, Ty>> = vec![HashMap::new()];
            for e in &pinfo.embeds {
                let mut agreed = Vec::new();
                for map in &maps {
                    for args in self.protocol_args(ty, &e.name) {
                        let mut m = map.clone();
                        for (d, a) in e.args.iter().zip(&args) {
                            unify(d, a, &mut m);
                        }
                        if e.args.iter().zip(&args).all(|(d, a)| subst(d, &m) == *a) {
                            agreed.push(m);
                        }
                    }
                }
                if !agreed.is_empty() {
                    // Parts that share no argument multiply. A use needs one answer, or two to name.
                    agreed.truncate(64);
                    maps = agreed;
                }
            }
            let mut out: Vec<Vec<Ty>> = Vec::new();
            for map in &maps {
                let args: Option<Vec<Ty>> = pinfo
                    .type_params
                    .iter()
                    .map(|n| map.get(n).cloned())
                    .collect();
                if let Some(args) = args.filter(|a| !out.contains(a)) {
                    out.push(args);
                }
            }
            return out;
        }
        let want = self.protocol_key(protocol);
        let listed = self.listed_of(ty);
        let mut out: Vec<Vec<Ty>> = Vec::new();
        // A direct listing wins over one that a listed child brings: a type that lists
        // `Iterable[str], Iterator[int]` is iterated through its `iter`.
        for b in listed.iter().filter(|b| self.protocol_key(&b.name) == want) {
            if !out.contains(&b.args) {
                out.push(b.args.clone());
            }
        }
        if out.is_empty() {
            for b in &listed {
                self.parent_args(b, &want, &mut HashSet::new(), &mut out);
            }
        }
        out
    }

    /// [`Self::protocol_args`] when there is exactly one answer.
    pub(super) fn sole_protocol_args(&self, ty: &Ty, protocol: &str) -> Option<Vec<Ty>> {
        let mut all = self.protocol_args(ty, protocol);
        (all.len() == 1).then(|| all.remove(0))
    }

    /// The error of a use that needs `protocol`'s arguments from a `ty` that lists it more than once
    /// (Rust E0283). `None` when `ty` lists it once or not at all.
    pub(super) fn listing_choice_text(&self, ty: &Ty, protocol: &str) -> Option<String> {
        let all = self.protocol_args(ty, protocol);
        (all.len() > 1).then(|| {
            format!(
                "type {ty} does not satisfy {} in one way ({ty} lists {}): annotate the value or \
                 write the type arguments",
                crate::base::words::bare_display(protocol),
                listings_text(protocol, &all)
            )
        })
    }

    /// The type arguments with which `ty` answers a call of `sig`, a method of `protocol`, or why it
    /// answers none: `ty` is no such protocol (Rust E0277), or two listings type the call
    /// differently (E0283). `P.m(x)` and a direct call of a default read it.
    pub(super) fn call_args(
        &self,
        ty: &Ty,
        protocol: &str,
        sig: &FnSig,
    ) -> Result<Vec<Ty>, String> {
        let ptps = self
            .protocol_shape(protocol)
            .map(|p| p.type_params.clone())
            .unwrap_or_default();
        let found = if ptps.is_empty() {
            Vec::new()
        } else {
            self.protocol_args(ty, protocol)
        };
        let read = |args: &[Ty]| {
            let map = ptps.iter().cloned().zip(args.iter().cloned()).collect();
            let sig = subst_sig(sig, &map);
            (sig.params, sig.ret)
        };
        if let Some((first, rest)) = found.split_first()
            && rest.iter().any(|other| read(other) != read(first))
            && let Some(why) = self.listing_choice_text(ty, protocol)
        {
            return Err(why);
        }
        let args = found
            .into_iter()
            .next()
            .unwrap_or_else(|| vec![Ty::Unknown; ptps.len()]);
        self.satisfies_args(ty, protocol, &args)?;
        Ok(args)
    }

    /// [`Self::listing_choice_text`] for a value at a slot whose arguments the call has not solved
    /// (`x: P[T]`, `xs: List[P[T]]`).
    pub(super) fn slot_choice_text(&self, slot: &Ty, actual: &Ty) -> Option<String> {
        let mut choice = None;
        self.slot_view_noting(slot, actual, &mut choice);
        choice
    }

    /// `slot` with the open arguments of its protocols (`List[P[?]]`) read from the types of the
    /// values it takes: `List[P[int]]` for a `List[A]` with `struct A(P[int])`. `None` when one stays
    /// open.
    pub(super) fn fill_slot(&self, slot: &Ty, actuals: &[Ty]) -> Option<Ty> {
        let filled = actuals.iter().fold(slot.clone(), |s, t| {
            merge_unknown(&s, &self.slot_view(&s, &self.present_view(t)))
        });
        (!Self::has_open_protocol(&filled, &|t| !t.is_unknown() && !t.has_hole())).then_some(filled)
    }

    /// Is every part of `t` known, but for the type arguments of its protocols (`Bx[P[?]]`)?
    pub(super) fn known_but_protocol_args(&self, t: &Ty) -> bool {
        let closed = map_ty(t, &mut |x| {
            let open = matches!(x, Ty::Protocol(..))
                || matches!(x, Ty::Struct(n, args) if BuiltinType::is_cursor(n, args));
            open.then_some(Ty::Int)
        });
        self.known_here(&closed)
    }

    /// Does `t` hold a protocol, outside a fn type, with a type argument that is not `solved`?
    pub(super) fn has_open_protocol(t: &Ty, solved: &dyn Fn(&Ty) -> bool) -> bool {
        let mut open = false;
        let _ = map_ty(t, &mut |x| {
            if let Ty::Protocol(_, args) = x {
                open |= !args.iter().all(solved);
            } else if let Ty::Struct(n, args) = x
                && BuiltinType::is_cursor(n, args)
            {
                open |= !args.iter().all(solved);
            }
            // A fn's own type is no value to read `T` from.
            matches!(x, Ty::Func { .. }).then(|| x.clone())
        });
        open
    }

    /// The arguments that `b` gives the protocol `want` through its parents, transitively
    /// ([`is_subsumed`] included).
    fn parent_args(
        &self,
        b: &TyBound,
        want: &str,
        seen: &mut HashSet<String>,
        out: &mut Vec<Vec<Ty>>,
    ) {
        let key = self.protocol_key(&b.name);
        if (key == want || is_subsumed(&key, want)) && !out.contains(&b.args) {
            out.push(b.args.clone());
        }
        let Some(pinfo) = self.protocol_shape(&b.name) else {
            return;
        };
        if !seen.insert(super::hoist::bound_text(b)) {
            return;
        }
        let map: HashMap<String, Ty> = pinfo
            .type_params
            .iter()
            .cloned()
            .zip(b.args.iter().cloned())
            .collect();
        for e in &pinfo.embeds {
            let e = TyBound {
                name: e.name.clone(),
                args: e.args.iter().map(|t| subst(t, &map)).collect(),
            };
            self.parent_args(&e, want, seen, out);
        }
    }

    /// The protocols `ty` lists, in its own instantiation.
    fn listed_of(&self, ty: &Ty) -> Vec<TyBound> {
        let inst = |listed: &[TyBound], tps: &[TyParam], targs: &[Ty]| -> Vec<TyBound> {
            let map: HashMap<String, Ty> = tps
                .iter()
                .map(|tp| tp.name.clone())
                .zip(targs.iter().cloned())
                .collect();
            listed
                .iter()
                .map(|b| TyBound {
                    name: b.name.clone(),
                    args: b.args.iter().map(|a| subst(a, &map)).collect(),
                })
                .collect()
        };
        match ty {
            Ty::Param(name) => self.type_params.get(name).cloned().unwrap_or_default(),
            Ty::Protocol(name, args) => vec![TyBound {
                name: name.clone(),
                args: args.clone(),
            }],
            Ty::Struct(k, targs) if BuiltinType::is_cursor(k, targs) => vec![TyBound {
                name: k.clone(),
                args: targs.clone(),
            }],
            Ty::Struct(k, targs) => self
                .struct_shape(k)
                .map(|i| inst(&i.listed, &i.type_params, targs))
                .unwrap_or_default(),
            Ty::Enum(k, targs) => match (self.enum_listed_of(k), self.enum_type_params_of(k)) {
                (Some(listed), Some(tps)) => inst(listed, tps, targs),
                (Some(_) | None, Some(_) | None) => Vec::new(),
            },
            // A built-in's list is its std `native struct` decl's.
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
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Channel(_)
            | Ty::Shared(_)
            | Ty::Atomic(_)
            | Ty::AtomicInt
            | Ty::RwShared(_)
            | Ty::Fd
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => self
                .builtin_decl_name(ty)
                .and_then(|n| self.struct_shape(n))
                .map(|i| inst(&i.listed, &i.type_params, &own_type_args(ty)))
                .unwrap_or_default(),
        }
    }

    /// `actual` as the argument inference of the slot `decl` reads it: where the slot is a protocol
    /// (`P[T]`, `Iterator[T]`) and the value another type that is one, the value's view as that
    /// protocol, so `unify` solves `T` from the value's listing.
    pub(super) fn slot_view(&self, decl: &Ty, actual: &Ty) -> Ty {
        self.slot_view_noting(decl, actual, &mut None)
    }

    /// [`Self::slot_view`], which also notes in `choice` a value that two listings leave with no
    /// view ([`Self::listing_choice_text`]).
    fn slot_view_noting(&self, decl: &Ty, actual: &Ty, choice: &mut Option<String>) -> Ty {
        match (decl, actual) {
            (Ty::Protocol(p, dargs), Ty::Protocol(a, _)) if p == a || dargs.is_empty() => {
                actual.clone()
            }
            (Ty::Protocol(p, dargs), a) if !dargs.is_empty() => {
                if let Some(args) = self.sole_protocol_args(a, p) {
                    return Ty::Protocol(p.clone(), args);
                }
                if !dargs.iter().all(|t| self.known_here(t)) {
                    *choice = self.listing_choice_text(a, p).or(choice.take());
                }
                a.clone()
            }
            (Ty::Struct(n, dargs), a)
                if BuiltinType::is_cursor(n, dargs) && !Self::is_cursor_ty(a) =>
            {
                self.sole_protocol_args(a, n)
                    .map_or_else(|| a.clone(), |args| Ty::Struct(n.clone(), args))
            }
            // A closure's own parameters are kept: only its result is a value the slot reads.
            (
                Ty::Func { ret: dr, .. },
                Ty::Func {
                    params,
                    ret,
                    labels,
                    variadic,
                },
            ) => Ty::Func {
                params: params.clone(),
                ret: Box::new(self.slot_view_noting(dr, ret, choice)),
                labels: labels.clone(),
                variadic: *variadic,
            },
            _ => actual
                .zip_children(decl, &mut |a, d| self.slot_view_noting(d, a, choice))
                .unwrap_or_else(|| actual.clone()),
        }
    }

    /// The one decider: the protocol's own requirement run through
    /// [`Self::requirement_matches_at`]. An `Err` says why the method is not the hook.
    ///
    /// There is one verdict per (declared type, hook), and the DECLARATION decides it
    /// (`Key[T]`, never `Key[int]`): the hook table has one bit per declared type. A method
    /// whose signature conforms for one instantiation only (`fn hash(self) -> T`, an operand
    /// `Box[int]`) is the hook of no instantiation. An instantiation adds one question, the
    /// method's own `where` bound (`HookMiss::Bound`), and recovers the substituted types.
    pub(super) fn hook_verdict(
        &self,
        ty: &Ty,
        hook: Hook,
    ) -> Result<(FnSig, HashMap<String, Ty>), HookMiss> {
        let (protocol, method) = (hook.protocol(), hook.method());
        // Every hook needs its protocol on the declaration. An unlisted method of a hook's name stays
        // ordinary.
        if !self.lists_protocol(ty, protocol) {
            return Err(HookMiss::Absent);
        }
        if let Some(decl) = self.declaration_of(ty) {
            match self.hook_verdict(&decl, hook) {
                Ok(_) | Err(HookMiss::Bound(_)) => {}
                Err(miss @ (HookMiss::Absent | HookMiss::Static | HookMiss::Shape(_))) => {
                    return Err(miss);
                }
            }
        }
        let methods = self.nominal_method_table(ty).ok_or(HookMiss::Absent)?;
        let actual = methods.get(method).ok_or(HookMiss::Absent)?;
        let pinfo = self.protocol_shape(protocol).ok_or(HookMiss::Absent)?;
        let (_, req) = pinfo
            .methods
            .iter()
            .find(|(n, _)| n == method)
            .ok_or(HookMiss::Absent)?;
        let tymap = self.nominal_param_map(ty);
        let sig = FnSig {
            params: actual.params.iter().map(|t| subst(t, &tymap)).collect(),
            ret: subst(&actual.ret, &tymap),
            ..actual.clone()
        };
        let self_map = HashMap::from([("Self".to_string(), ty.clone())]);
        let mut bound: HashMap<String, Ty> = HashMap::new();
        if req.params.len() == sig.params.len() {
            for (want, got) in req.params.iter().zip(&sig.params) {
                unify(&subst(want, &self_map), got, &mut bound);
            }
            unify(&subst(&req.ret, &self_map), &sig.ret, &mut bound);
        }
        bound.retain(|name, _| pinfo.type_params.contains(name));
        let args: Vec<Ty> = pinfo
            .type_params
            .iter()
            .map(|name| bound.get(name).cloned().unwrap_or(Ty::Unknown))
            .collect();
        match self.requirement_matches_at(ty, protocol, &args, pinfo, method, methods) {
            Ok(()) => Ok((sig, bound)),
            Err(_) if actual.is_static => Err(HookMiss::Static),
            Err(ReqMiss::Bound { why, .. }) => Err(HookMiss::Bound(why)),
            Err(miss @ (ReqMiss::Shape(_) | ReqMiss::Names(_))) => {
                Err(HookMiss::Shape(miss.text()))
            }
        }
    }

    /// TICKET-250 — fill [`HookTable`] for every struct and enum this module declares: one
    /// `hook_method` question per `HOOKS` row, asked inside the owner's type-parameter scope.
    /// Runs after `infer_returns`, so an inferred return type is final.
    pub(super) fn record_hook_table(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            let (name, type_params, methods, is_struct) = match &s.kind {
                StmtKind::Struct {
                    name,
                    type_params,
                    methods,
                    ..
                } => (name, type_params, methods, true),
                StmtKind::Enum {
                    name,
                    type_params,
                    methods,
                    ..
                } => (name, type_params, methods, false),
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
                | StmtKind::Fn(_)
                | StmtKind::Protocol { .. }
                | StmtKind::TypeAlias { .. }
                | StmtKind::If { .. }
                | StmtKind::For { .. }
                | StmtKind::While { .. }
                | StmtKind::Match { .. }
                | StmtKind::Return(_)
                | StmtKind::Yield(_)
                | StmtKind::Defer(_)
                | StmtKind::Parallel { .. }
                | StmtKind::Spawn(_)
                | StmtKind::Wait { .. }
                | StmtKind::Break
                | StmtKind::Continue
                | StmtKind::Import(_)
                | StmtKind::Extern { .. }
                | StmtKind::Native(_)
                | StmtKind::NativeStruct { .. }
                | StmtKind::NativeEnum { .. }
                | StmtKind::NativeType { .. }
                | StmtKind::Assert { .. }
                | StmtKind::Expr(_) => continue,
            };
            let saved = self.enter_type_params(type_params);
            let ty = if is_struct {
                self.struct_self_ty(name)
            } else {
                self.enum_self_ty(name)
            };
            let mut set = HookSet::default();
            for row in HOOKS {
                // A conditional method (`fn compare(..) where T: Comparable`) is the hook of the
                // declaration: the table has one bit per declared type, and `HookMiss::Bound`
                // makes an operator on an instantiation that fails the bound a check error.
                match self.hook_verdict(&ty, row.hook) {
                    // The same two verdicts `declares_hook` answers `true` for.
                    Ok(_) | Err(HookMiss::Bound(_)) => {
                        set.insert(row.hook);
                    }
                    // An unlisted method of the hook's name is ordinary; a listed one with the
                    // wrong shape is a declaration error. Neither is a hook.
                    Err(HookMiss::Absent | HookMiss::Static | HookMiss::Shape(_)) => {}
                }
            }
            self.warn_unlisted_str(&ty, name, methods);
            if self.range_key_conflict(&ty) {
                let span = methods
                    .iter()
                    .find(|m| m.name == Hook::Index.method())
                    .map_or(s.span, |m| m.name_span);
                self.error(span, Self::range_key_conflict_text(name));
            }
            self.exit_type_params(saved);
            if let Ty::Struct(key, _) | Ty::Enum(key, _) = ty {
                self.hook_table.insert((self.graph_module_idx, key), set);
            }
        }
    }

    /// A `str(self) -> str` of a type that does not list `Stringable`: `print` and `"{x}"` show the
    /// fields and never call it. Silent when a protocol that the type lists asks for the method.
    fn warn_unlisted_str(&mut self, ty: &Ty, name: &str, methods: &[FnDecl]) {
        let (protocol, method) = (Hook::Str.protocol(), Hook::Str.method());
        if self.lists_protocol(ty, protocol) {
            return;
        }
        let Some(decl) = methods.iter().find(|m| m.name == method) else {
            return;
        };
        let asked = self.listed_of(ty).iter().any(|b| {
            self.protocol_shape(&b.name)
                .is_some_and(|p| p.methods.iter().any(|(m, _)| m == method))
        });
        let (Some(pinfo), Some(table)) =
            (self.protocol_shape(protocol), self.nominal_method_table(ty))
        else {
            return;
        };
        let is_hook_shape = matches!(
            self.requirement_matches(ty, protocol, &[], pinfo, method, table),
            Ok(()) | Err(ReqMiss::Bound { .. })
        );
        if is_hook_shape && !asked {
            self.warn(
                decl.name_span,
                format!(
                    "'{name}' writes `str` but does not list Stringable, so print and \"{{x}}\" do \
                     not use it: list Stringable{}",
                    self.bound_hint(protocol)
                ),
            );
        }
    }

    /// TICKET-250 (D4) — ask a conformance question a type spelling raises. Inside `hoist` it is
    /// deferred until every type of the module is inserted; anywhere else it is answered now.
    /// A new conformance report inside `resolve_type` goes through here, never to `self.error`.
    pub(super) fn conformance_obligation(&mut self, ob: Obligation) {
        match &mut self.deferred_obligations {
            Some(list) => list.push((ob, self.type_params.clone())),
            None => self.discharge_obligation(ob),
        }
    }

    pub(super) fn discharge_obligation(&mut self, ob: Obligation) {
        match ob {
            Obligation::Hashable { ty, what, span } => {
                if let Some(why) = self.key_ty_reject(&ty) {
                    self.error(span, format!("{what} {why}"));
                    // The literal sites read this right after `resolve_type` to skip their own
                    // copy of the report; a deferred obligation has no such reader.
                    if self.deferred_obligations.is_none() {
                        self.pending_key_reject = Some(why);
                    }
                }
            }
            Obligation::Bound {
                name,
                key,
                is_struct,
                args,
                span,
            } => {
                let tps = if is_struct {
                    self.structs.get(&key).map(|i| i.type_params.clone())
                } else {
                    self.enum_type_params.get(&key).cloned()
                };
                self.check_type_arity_and_bounds(&name, tps, &args, span);
            }
            Obligation::AtomicPayload { elem, span } => self.reject_eq_atomic_payload(&elem, span),
            Obligation::ErrorType { ty, span } => {
                if !matches!(ty, Ty::Unknown) && self.satisfies(&ty, "Error").is_err() {
                    self.error(span, format!("{ty} does not satisfy Error"));
                }
            }
            Obligation::ExternMarshal {
                ty,
                name,
                span,
                allow_void,
            } => self.assert_marshallable(&ty, &name, span, allow_void),
        }
    }

    /// The declared method of `ty` that carries `hook`'s name, hook or not. It decides nothing:
    /// its readers need the candidate's own `where` bounds, and ask [`Self::hook_method`] for the
    /// verdict.
    pub(super) fn hook_candidate(&self, ty: &Ty, hook: Hook) -> Option<FnSig> {
        self.nominal_method_table(ty)?.get(hook.method()).cloned()
    }

    /// The hook a call to `method` through `protocol` is: `Some` when the nearest protocol that
    /// declares `method` (`protocol` itself, or one it embeds) is a reserved one. A requirement a
    /// user protocol declares itself is an ordinary method call.
    pub(super) fn hook_requirement(&self, protocol: &str, method: &str) -> Option<Hook> {
        let owner = self.requirement_owner(protocol, method, &mut HashSet::new())?;
        Hook::of_method(method).filter(|hook| hook.protocol() == owner)
    }

    fn requirement_owner(
        &self,
        pname: &str,
        method: &str,
        seen: &mut HashSet<String>,
    ) -> Option<String> {
        if !seen.insert(pname.to_string()) {
            return None;
        }
        let pinfo = self.protocol_shape(pname)?;
        if pinfo.methods.iter().any(|(n, _)| n == method) {
            return Some(pname.to_string());
        }
        pinfo
            .embeds
            .iter()
            .find_map(|e| self.requirement_owner(&e.name, method, seen))
    }

    /// Record a method call typed through `protocol`'s requirement for the backend, when that
    /// requirement is a hook ([`Self::hook_requirement`]).
    pub(super) fn record_hook_call(
        &mut self,
        name_span: Span,
        protocol: &str,
        method: &str,
        span: Span,
    ) {
        let Some(hook) = self.hook_requirement(protocol, method) else {
            return;
        };
        let key = crate::checker::carrier_key(
            self.graph_module_idx,
            self.kw_frag_ctx,
            self.kw_frag_ord,
            name_span,
        );
        crate::checker::record_call_table_entry(
            &mut self.hook_calls,
            &mut self.table_conflicts,
            key,
            hook,
            "hook call",
            span,
        );
    }

    /// One requirement of [`Self::requirement_matches`]: does `methods` carry `mname` with the
    /// signature `protocol` declares for it? A default's name asks the same: is it overridden? A
    /// requirement that is a `HOOKS` row is the hook of the declaration or of no instantiation
    /// ([`Self::hook_verdict`]), so an instantiation of a declared type takes the declaration's shape
    /// verdict before its own arguments are compared.
    pub(super) fn requirement_matches(
        &self,
        ty: &Ty,
        protocol: &str,
        args: &[Ty],
        pinfo: &ProtocolInfo,
        mname: &str,
        methods: &HashMap<String, FnSig>,
    ) -> Result<(), ReqMiss> {
        if let Some(row) = HOOKS
            .iter()
            .find(|row| row.protocol == protocol && row.hook.method() == mname)
            && let Some(decl) = self.declaration_of(ty)
            && let Err(HookMiss::Shape(why)) = self.hook_verdict(&decl, row.hook)
        {
            return Err(ReqMiss::Shape(why));
        }
        self.requirement_matches_at(ty, protocol, args, pinfo, mname, methods)
    }

    /// [`Self::requirement_matches`] for `ty` as written, with no question to its declaration.
    fn requirement_matches_at(
        &self,
        ty: &Ty,
        protocol: &str,
        args: &[Ty],
        pinfo: &ProtocolInfo,
        mname: &str,
        methods: &HashMap<String, FnSig>,
    ) -> Result<(), ReqMiss> {
        // TICKET-027: `protocol` may carry a module-qualified KEY — render the BARE name in messages.
        let protocol_display = crate::base::words::bare_display(protocol);
        // An Eq/Stringable hook matches the requirement's TYPES; a parameter name is
        // surface-only (labels). The rule belongs to the protocol, so EVERY reader — the hook,
        // a listing (`struct P(Eq)`) and a bound — agrees; a user protocol of the same name keeps
        // the exact-name rule.
        let required = pinfo.methods.iter().find(|(n, _)| n == mname);
        let names_ignored =
            pinfo.is_std && matches!(protocol_display.as_str(), "Eq" | "Stringable");
        let pmap: HashMap<String, Ty> = pinfo
            .type_params
            .iter()
            .cloned()
            .zip(args.iter().cloned())
            .collect();
        // The RECEIVING type's own param→arg substitution (e.g. `T→int` from `Box[int]`). The user's
        // stored methods carry the struct/enum's type params UNsubstituted (a method on
        // `Box[T]` is stored as `add(self, o: Box[T]) -> Box[T]`), so for a generic instantiation we
        // must bind those params to the instantiation's args before comparing against the (Self-bound)
        // protocol signature — otherwise `compatible(Box[int], Box[T])` fails and a perfectly good
        // operator method is rejected as "wrong signature". Non-generic types yield an empty map (no
        // params), and checking inside the generic's own def (`ty = Box[T]`) yields an identity map
        // `{T→T}` — both are no-op substitutions, so this only ever binds concrete args.
        // Each arm resolves the receiving type's params through the miss-only identity-key helpers
        // (gap #4), so a generic named-fn-imported instantiation (`Box[int]` from a factory whose TYPE
        // name is not imported) binds its params here identically to a whole-module import.
        let tymap: HashMap<String, Ty> = match ty {
            // A protocol existential witnessing another protocol (M22): bind its OWN params to its
            // carried args, and `Self` to the existential itself — its sigs spell `Self` exactly as
            // the requirement's do, and only the requirement side is `Self`-bound by `method_matches`.
            Ty::Protocol(name, targs) => {
                let mut m: HashMap<String, Ty> = self
                    .protocol_shape(name)
                    .map(|p| {
                        p.type_params
                            .iter()
                            .cloned()
                            .zip(targs.iter().cloned())
                            .collect()
                    })
                    .unwrap_or_default();
                m.insert("Self".to_string(), ty.clone());
                m
            }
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
            | Ty::Fd
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => self.nominal_param_map(ty),
        };
        let default = || pinfo.defaults.iter().find(|d| d.name == mname);
        let Some(msig) = required
            .map(|(_, sig)| sig)
            .or_else(|| default().map(|d| &d.sig))
        else {
            return Ok(());
        };
        {
            let subst_params: Vec<Ty> = msig.params.iter().map(|t| subst(t, &pmap)).collect();
            let min_params = subst_params.len();
            let want = FnSig {
                labels: msig.labels.clone(),
                params: subst_params,
                ret: subst(&msig.ret, &pmap),
                type_params: Vec::new(),
                where_bounds: Vec::new(),
                min_params,
                // Carry the protocol requirement's static-ness (e.g. `From`'s `from(x: S)` is
                // STATIC) so `method_matches` can reject an instance/self-slot witness of a static slot.
                // Instance-method requirements keep `is_static == false`, so this is inert for them.
                is_static: msig.is_static,
                doc: None,
                is_macro: false,
                witness_params: Vec::new(),
                variadic: None,
                slots: None,
                native: None,
                c_variadic: false,
            };
            let msig = &want;
            // Pre-substitute the receiving type's params into the ACTUAL (user) method signature so
            // its `Box[T]` becomes `Box[int]` before the comparison. Only the actual side is bound —
            // a genuinely wrong sig (`add(self, o: int) -> int`) stays a mismatch, no laundering.
            // An overloaded name witnesses with THE pick (`witness_overload`, the record's too);
            // no unique pick is the bound's miss, never a fall back to the last overload.
            let actual = match self.witness_overload(ty, mname, &want.params) {
                Some(Ok(sig)) => Some(sig),
                Some(Err(why)) => {
                    return Err(ReqMiss::Shape(format!(
                        "type {ty} does not satisfy {protocol_display} ({why})"
                    )));
                }
                None => methods.get(mname),
            };
            let actual_owned = actual.map(|actual| {
                if tymap.is_empty() {
                    actual.clone()
                } else {
                    FnSig {
                        params: actual.params.iter().map(|t| subst(t, &tymap)).collect(),
                        ret: subst(&actual.ret, &tymap),
                        ..actual.clone()
                    }
                }
            });
            match actual_owned.as_ref() {
                Some(actual) if self.method_matches(msig, actual, ty) => {
                    // An Eq/Stringable hook matches the requirement's TYPES; a parameter name
                    // is surface-only (labels), so `fn eq(self, o: P)` is the hook of `Eq.eq`.
                    if !names_ignored && let Some(mm) = param_name_mismatch(msig, actual) {
                        return Err(ReqMiss::Names(format!(
                            "type {ty} does not satisfy {protocol_display} ({})",
                            name_mismatch_text(&protocol_display, mname, mm)
                        )));
                    }
                    // Conditional conformance: a method whose `where` bounds the RECEIVER's own type
                    // param (e.g. `compare(self, o: Box[T]) -> int where T: Comparable` on `Box[T]`)
                    // only makes the type satisfy `protocol` when that bound HOLDS for this concrete
                    // instantiation. Enforce it structurally here — so EVERY satisfies-based consumer
                    // (operator dispatch, generic bounds, protocol-typed params, `for`) is sound, not
                    // just explicit `.method()` calls (which enforce at the call site). `tymap` maps the
                    // receiver param (`T`) to the concrete arg; `Ty::Unknown` args defer (satisfies_args
                    // returns `Ok` on Unknown), matching `List.sort`'s late-inference behaviour.
                    // Recursion terminates by structural descent (each level checks a smaller type arg).
                    // Pre-conditional-methods code has no `where_bounds` on any method, so this loop is a
                    // no-op there — zero effect on existing structural conformance.
                    for wb in &actual.where_bounds {
                        let Some(concrete) = tymap.get(&wb.name) else {
                            continue;
                        };
                        for bound in &wb.bounds {
                            let bargs: Vec<Ty> =
                                bound.args.iter().map(|a| subst(a, &tymap)).collect();
                            if self.satisfies_args(concrete, &bound.name, &bargs).is_err() {
                                return Err(ReqMiss::Bound {
                                    ty: ty.to_string(),
                                    protocol: protocol_display,
                                    why: format!(
                                        "method '{mname}' requires {}: {}",
                                        concrete,
                                        crate::base::words::bare_display(&bound.name)
                                    ),
                                });
                            }
                        }
                    }
                }
                // Name the REAL reason when the witness is generic, rather than blaming a signature
                // that is otherwise correct — the same message the built-in path gives for a generic
                // native method. See `method_matches` for why a generic method cannot witness.
                Some(actual) if !actual.type_params.is_empty() => {
                    return Err(ReqMiss::Shape(format!(
                        "type {ty} does not satisfy {protocol_display} (method '{mname}' is generic \
                         and cannot witness a protocol requirement)"
                    )));
                }
                Some(_) => {
                    return Err(ReqMiss::Shape(format!(
                        "type {ty} does not satisfy {protocol_display} (method '{mname}' has the wrong signature)"
                    )));
                }
                None => {
                    return Err(ReqMiss::Shape(format!(
                        "type {ty} does not satisfy {protocol_display} (missing method '{mname}')"
                    )));
                }
            }
        }
        Ok(())
    }
}
