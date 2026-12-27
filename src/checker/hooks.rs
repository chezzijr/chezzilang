//! Checker: operator hooks: hook verdicts and tables, conformance obligations, requirement
//! matching, native satisfaction.
//! Split out of `src/checker/proto.rs`. `super::*` is the parent module.

use super::proto::HookMiss;
use super::proto::ReqMiss;
use super::satisfies::own_type_args;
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
            | Ty::Socket
            | Ty::Udp
            | Ty::Listener
            | Ty::File
            | Ty::Child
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
            Ty::Struct(k, _) => {
                let Some(info) = self.struct_shape(k) else {
                    return false;
                };
                info.field_slots.is_some() && has(&info.listed)
            }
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
            | Ty::Socket
            | Ty::Udp
            | Ty::Listener
            | Ty::File
            | Ty::Child
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => false,
        }
    }

    /// `protocol`'s type arguments EXACTLY as `ty`'s declaration lists them, re-spelled in `ty`'s
    /// own instantiation: a struct/enum's or a built-in's bound args with the owner's parameters
    /// substituted, or a bound type parameter's bound args. `None` when `ty` does not list `protocol`; `Some([])` for
    /// a bare listing. [`Self::lists_protocol`] answers only the yes/no; this is the args half a
    /// default's signature (and an override's expected signature) is substituted with.
    pub(super) fn listed_protocol_args(&self, ty: &Ty, protocol: &str) -> Option<Vec<Ty>> {
        let want = self.protocol_key(protocol);
        let pick = |listed: &[TyBound], tps: &[TyParam], targs: &[Ty]| {
            let b = listed.iter().find(|b| self.protocol_key(&b.name) == want)?;
            let map: HashMap<String, Ty> = tps
                .iter()
                .map(|tp| tp.name.clone())
                .zip(targs.iter().cloned())
                .collect();
            Some(b.args.iter().map(|a| subst(a, &map)).collect())
        };
        match ty.scalar() {
            Ty::Param(name) => {
                let b = self
                    .type_params
                    .get(name)?
                    .iter()
                    .find(|b| self.protocol_key(&b.name) == want)?;
                Some(b.args.clone())
            }
            Ty::Struct(k, targs) => {
                let info = self.struct_shape(k)?;
                pick(&info.listed, &info.type_params, targs)
            }
            Ty::Enum(k, targs) => {
                let listed = self.enum_listed_of(k)?;
                let tps = self.enum_type_params_of(k)?;
                pick(listed, tps, targs)
            }
            // A built-in's list is its std `native struct` decl's. bytes and bytearray list `Contains`
            // once per needle type; this gives the first, and [`Self::builtin_contains`] decides a call.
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
            | Ty::Socket
            | Ty::Udp
            | Ty::Listener
            | Ty::File
            | Ty::Child
            | Ty::Ptr
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => {
                let info = self.struct_shape(self.builtin_decl_name(ty)?)?;
                pick(&info.listed, &info.type_params, &own_type_args(ty))
            }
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
        // Eq and Stringable are FREE grants: a type is `Eq`/`Stringable` with nothing listed, so an
        // exact-shape `eq`/`str` method is the hook without a listing. Every other hook needs its
        // protocol on the declaration. An unlisted method of another hook's name stays ordinary.
        let free_hook = matches!(hook, Hook::Eq | Hook::Str);
        if !free_hook && !self.lists_protocol(ty, protocol) {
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
            Err(miss @ ReqMiss::Shape(_)) => Err(HookMiss::Shape(miss.text())),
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
        // A free Eq/Stringable hook matches the requirement's TYPES; a parameter name is
        // surface-only (labels). The rule belongs to the protocol, so EVERY reader — the free hook,
        // a listing (`struct P(Eq)`) and a bound — agrees; a user protocol of the same name keeps
        // the exact-name rule. For a DEFAULT a miss is no error but another method, so a name alone
        // never decides it (Rust, Python).
        let required = pinfo.methods.iter().find(|(n, _)| n == mname);
        let names_ignored = required.is_none()
            || pinfo.is_std && matches!(protocol_display.as_str(), "Eq" | "Stringable");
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
            | Ty::Socket
            | Ty::Udp
            | Ty::Listener
            | Ty::File
            | Ty::Child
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
                    // A free Eq/Stringable hook matches the requirement's TYPES; a parameter name
                    // is surface-only (labels), so `fn eq(self, o: P)` is the hook of `Eq.eq`.
                    if !names_ignored && let Some(mm) = param_name_mismatch(msig, actual) {
                        return Err(ReqMiss::Shape(format!(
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
