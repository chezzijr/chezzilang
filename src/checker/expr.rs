// checker::expr — split out of checker/mod.rs. `super::*` == the `checker` module.
// Expression & call inference, keyword calls, type application, indexing.

use super::fn_value::WrittenTypeArgs;
use super::setup::{HeadBinding, TypeHead, TypeHeadKind};
use super::*;
use crate::base::builtin_method::RwSharedPrim;

/// Result of resolving a bodied/native method on one of the reserved native handles
/// (`Shared`/`RwShared`/`Atomic`/`Socket`/`Listener`/`Writer`/`Reader`). The shared
/// `resolve_native_handle_method` helper folds the byte-identical lookup + hover + generic branch;
/// each arm keeps ITS residual (numeric gate, submit capture-floor, `read` R-recovery) inline.
pub(super) enum NativeHandleMethod {
    /// A harvested method carrying its OWN `[U]` params — already routed through the generic
    /// solver; the returned `Ty` is the arm's result.
    Generic(Ty),
    /// A non-generic sig, its arguments bound and checked; the caller runs any special case on the
    /// bound argument list.
    Concrete(Box<FnSig>, Vec<Expr>),
    /// Lookup miss; the caller runs `infer_all(args)` + "no method" error.
    Miss,
}

/// TICKET-239 — how [`Checker::infer_generic_arg_tys`] inferred one generic-call argument. The one
/// answer to "was this argument prepassed, and is its prepass return a guess": every later reader
/// (`check_generic_arg`, the return-mask sites) reads this, never the node kind — an owned-slot
/// closure is a closure node too, and its return type is real.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ArgPass {
    /// Inferred once, against its slot or bottom-up; its type and its diagnostics stand.
    Checked,
    /// A closure whose slot depends on a sibling argument: inferred in a rolled-back prepass, to
    /// be re-inferred against its substituted slot. `ret_inferred` — its return was not written.
    Prepass { ret_inferred: bool },
    /// An overloaded method value (`Rat.from`) whose fn slot's param types depend on another
    /// argument or the receiver (`.map`'s `fn(T) -> U`): not inferred in the first pass, its slot
    /// picks the overload at the re-inference, and that type is the one checked.
    Deferred,
}

impl ArgPass {
    /// Whether the argument must be re-inferred against its substituted slot.
    pub(super) fn deferred(self) -> bool {
        matches!(self, ArgPass::Prepass { .. } | ArgPass::Deferred)
    }
    /// Whether the argument's prepass return type is a guess that unification must not read.
    pub(super) fn masks_ret(self) -> bool {
        matches!(self, ArgPass::Prepass { ret_inferred: true })
    }
}

/// The container primitives of an `RwShared` box (TICKET-243), one row per element head:
/// `(head, the std.concurrency.collection type that owns the surface, the primitive names)`.
/// The `Ty::RwShared` arm types exactly these names, and only inside std (`std_internal_hidden`);
/// a Miss on one names the collection.
pub(super) const RWSHARED_VIEWS: &[(&str, &str, &[RwSharedPrim])] = &[
    (
        "List",
        "ConcurrentList",
        &[
            RwSharedPrim::Len,
            RwSharedPrim::At,
            RwSharedPrim::Slice,
            RwSharedPrim::Push,
        ],
    ),
    (
        "Map",
        "ConcurrentMap",
        &[
            RwSharedPrim::Len,
            RwSharedPrim::GetKey,
            RwSharedPrim::Has,
            RwSharedPrim::SetKey,
            RwSharedPrim::RemoveKey,
            RwSharedPrim::GetOrInsert,
        ],
    ),
    (
        "Set",
        "ConcurrentSet",
        &[
            RwSharedPrim::Len,
            RwSharedPrim::Contains,
            RwSharedPrim::Add,
            RwSharedPrim::Remove,
        ],
    ),
];

/// Does the std.concurrency.collection type `coll` (`ConcurrentMap`, ...) declare method `name`?
/// Read from that file's decls, so an `RwShared` miss on any method of the collection (a walk such
/// as `fold`, `contains`, `snapshot`) names the type that has it.
pub(super) fn concurrent_type_has(coll: &str, name: &str) -> bool {
    static DECLS: std::sync::OnceLock<Vec<(String, Vec<String>)>> = std::sync::OnceLock::new();
    let decls = DECLS.get_or_init(|| {
        let std = crate::native::std_embed::STD_FILES
            .iter()
            .position(|(k, _)| *k == "concurrency/collection.chz")
            .and_then(crate::native::std_embed::decode_ast);
        let Some((module, _)) = std else {
            return Vec::new();
        };
        module
            .stmts
            .iter()
            .filter_map(|s| {
                let crate::ast::StmtKind::Struct { name, methods, .. } = &s.kind else {
                    return None;
                };
                Some((
                    name.clone(),
                    methods.iter().map(|m| m.name.clone()).collect(),
                ))
            })
            .collect()
    });
    decls
        .iter()
        .any(|(n, ms)| n == coll && ms.iter().any(|m| m == name))
}

impl Checker {
    #[allow(clippy::too_many_arguments)] // the call node's parts, its bracket reading, span and id
    pub(super) fn infer_call(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        named: &[(String, Expr)],
        type_args: &[Type],
        bracket: Option<&Expr>,
        span: Span,
        call_id: crate::ast::NodeId,
    ) -> Ty {
        let ctx = CallCtx {
            id: call_id,
            named: named.to_vec(),
            pack_origin: crate::checker::witness_key_span(callee, span),
            consumed: false,
            bracket: bracket.cloned(),
            payload_hint: self.expected_hint.as_ref().is_some_and(|h| h.payload),
            recv: None,
        };
        let saved = self.call_ctx.replace(ctx);
        let t = self.infer_call_dispatch(callee, args, named, type_args, span);
        // TICKET-269: a handed receiver lives for this call only; a later pass re-infers the node.
        self.handed_recv = None;
        let ctx = std::mem::replace(&mut self.call_ctx, saved);
        let (consumed, recv) = ctx.map_or((false, None), |c| (c.consumed, c.recv));
        if t == Ty::Nil {
            self.note_unit_call(callee, call_id, recv.as_ref());
        }
        // A call whose named arguments no binder and no refusal consumed: its callee binds none.
        if !named.is_empty() && !consumed {
            self.error(
                span,
                "named arguments are only supported on functions, struct constructors, and struct methods"
                    .to_string(),
            );
            for (_, v) in named {
                self.infer_value(v);
            }
        }
        t
    }

    /// Record the call `call_id`, which typed to `()`, when its callee's DECLARATION says so: a
    /// generic `T` that is `()` here is a value the caller asked for.
    fn note_unit_call(&mut self, callee: &Expr, call_id: crate::ast::NodeId, recv: Option<&Ty>) {
        let indexed = self.resolutions.get(&(self.graph_module_idx, call_id.0))
            == Some(&Resolution::IndexCall);
        let name = if indexed {
            None
        } else if let ExprKind::Field { obj, name, .. } = &callee.kind {
            // The `$opt.m(..)` of a `u?.m(..)` lowering: the user wrote no direct call.
            if obj
                .kind
                .as_ident()
                .is_some_and(|n| crate::ast::is_private_name(n))
            {
                return;
            }
            Some(name)
        } else {
            callee.kind.as_ident()
        };
        if indexed || self.declares_unit(callee, recv) {
            self.unit_call = Some((call_id, name.cloned()));
        }
    }

    /// Is the declared return of `callee`, before any type argument is put in, `()`? `recv` is the
    /// receiver's type of a method call. A function VALUE has no declaration but its type, which is
    /// already `fn(..)` here.
    fn declares_unit(&mut self, callee: &Expr, recv: Option<&Ty>) -> bool {
        let unit = |sig: &FnSig| sig.ret == Ty::Nil;
        let Some(res) = self.resolve_path(callee) else {
            return true;
        };
        let field = if let ExprKind::Field { obj, name, .. } = &callee.kind {
            Some((obj, name))
        } else {
            None
        };
        match res {
            Resolution::Local
            | Resolution::Global { .. }
            | Resolution::ParamMethodFn { .. }
            | Resolution::IndexCall
            | Resolution::TypeArgsCall => true,
            Resolution::Builtin(b) => self.builtin_sig(b.name()).as_ref().is_some_and(unit),
            Resolution::Fn { .. } => match field {
                Some((obj, name)) => self
                    .head_name(obj)
                    .and_then(|m| self.module_fn(&m, name))
                    .is_some_and(|(_, sig)| unit(&sig)),
                None => callee
                    .kind
                    .as_ident()
                    .and_then(|n| self.functions.get(n))
                    .is_some_and(unit),
            },
            Resolution::MethodFn { type_key, method } => {
                let of = |ms: Option<&HashMap<String, FnSig>>| {
                    ms.and_then(|ms| ms.get(&method)).is_some_and(unit)
                };
                of(self.struct_shape(&type_key).map(|i| &i.methods))
                    || of(self.enum_methods_of(&type_key))
            }
            Resolution::ProtocolMember {
                protocol, method, ..
            } => self
                .protocol_method_sig(&protocol, &method)
                .as_ref()
                .is_some_and(unit),
            Resolution::WitnessStatic(t) => field
                .and_then(|(_, name)| self.bound_method(&t, name, &|_| true))
                .is_some_and(|(_, sig, _)| unit(&sig)),
            Resolution::Member | Resolution::ModuleMember { .. } => field
                .zip(recv)
                .is_some_and(|((_, name), recv)| self.method_declares_unit(recv, name)),
            Resolution::StructCtor(_)
            | Resolution::Provider
            | Resolution::Variant { .. }
            | Resolution::NativeStatic(_)
            | Resolution::VariantFn { .. }
            | Resolution::Module(_)
            | Resolution::PatBinding
            | Resolution::PatStruct(_)
            | Resolution::Decode(_) => false,
        }
    }

    fn method_declares_unit(&self, recv: &Ty, method: &str) -> bool {
        let unit = |sig: &FnSig| sig.ret == Ty::Nil;
        if let Ty::Protocol(p, _) = recv {
            return self
                .protocol_method_sig(p, method)
                .as_ref()
                .is_some_and(unit);
        }
        if let Ty::Param(t) = recv {
            return self
                .bound_method(t, method, &|_| true)
                .is_some_and(|(_, sig, _)| unit(&sig));
        }
        let declared = self.nominal_method_table(recv).or_else(|| {
            BuiltinType::of(recv)
                .and_then(|b| self.struct_shape(b.name()))
                .map(|info| &info.methods)
        });
        if let Some(sig) = declared.and_then(|ms| ms.get(method)) {
            return unit(sig);
        }
        if self.intrinsic_method(recv, method).is_some() {
            return self.protocols.iter().any(|(protocol, p)| {
                let default = p.defaults.iter().any(|d| d.name == method && unit(&d.sig));
                let required = p.methods.iter().any(|(n, sig)| n == method && unit(sig));
                default && self.inherits_default(recv, protocol)
                    || required && Self::has_intrinsic_row(protocol, recv)
            });
        }
        // A field that holds a function: its declared type decides, so a `fn() -> T` field does not.
        if let Ty::Struct(key, _) = recv {
            return self
                .struct_shape(key)
                .and_then(|info| info.fields.iter().find(|(n, _)| n == method))
                .is_some_and(|(_, t)| matches!(t, Ty::Func { ret, .. } if **ret == Ty::Nil));
        }
        // A module global: its type says so.
        matches!(recv, Ty::Module(_))
    }

    fn infer_call_dispatch(
        &mut self,
        callee: &Expr,
        args: &[Expr],
        named: &[(String, Expr)],
        type_args: &[Type],
        span: Span,
    ) -> Ty {
        // Consume the expected-type hint FIRST (before any argument is inferred): it belongs to THIS
        // call only. `take()` clears the slot so a nested arg call (inferred later inside the ctor/call
        // dispatchers) sees `None` — the hint never leaks past the outermost call it was set for. It is
        // threaded into the generic ctor / generic fn-call dispatchers below to pre-seed `T`.
        let expected = self.expected_hint.take().map(|h| h.ty);
        let expected = expected.as_ref();
        // What the callee names: ONE answer from the rule table (`resolve.rs`). Every arm below takes
        // its branch from it and none re-decides what the path is.
        let res = self.resolve_path(callee);
        // An **out-of-closure default provider** call. `desugar` lowers every omitted non-literal
        // default to a call on the hidden zero-arg provider `fn` its defining module declares. When
        // the definer IS in this module's transitive import closure a synthetic `from` import binds
        // that name into `self.functions` (`setup.rs`'s `Import::From` arm), and the call resolves
        // on the ordinary, fully-typed path below. When it is NOT — the name-keyed METHOD path can
        // reach a definer this module has no relation to at all, which is the ordinary
        // protocol/implementation split — no import may be synthesized (it would outrun load order),
        // so there is no local symbol and the compiler emits a direct, call-time reference to the
        // definer's proto instead. Type it as the parameter slot it fills: `infer_arg` has already
        // threaded that slot's declared type in as the expected-type hint.
        //
        // **Sound, not a bypass.** The two checks that matter have already run, elsewhere: the
        // DEFINER's own module type-checks the default expression against the declared parameter
        // type (`check_fn_body`'s decl-site copy — *"default value for parameter 'x': expected …,
        // found …"*), and protocol conformance forces the protocol's declared parameter type to
        // match the implementor's (`method_matches`). A provider name is unspellable by a user
        // (`$def$…`), so this arm can only ever see an expression `desugar` synthesized.
        if let Some(Resolution::Provider) = res {
            return expected.cloned().unwrap_or(Ty::Unknown);
        }
        // `head[k](args)` with a head that denotes data: index, then call the element (Go,
        // CPython). The one choice between that reading and the type-argument reading.
        if type_args.len() == 1
            && let Some(ix) = self.call_ctx.as_ref().and_then(|c| c.bracket.clone())
        {
            let mark = self.errors.len();
            let index = self.bracket_is_index(callee, res.as_ref());
            if let Some(id) = self.call_ctx.as_ref().map(|c| c.id) {
                self.record_bracket_reading(id, index, span);
            }
            if index {
                let callee_ty = self.index_value_since(callee, &ix, true, mark);
                return self.apply_value_call(None, None, callee_ty, args, named, span);
            }
        }
        // Explicit call-site type arguments `name[T, …](…)`. Resolved once here; only generic
        // by-name calls (fn / struct / variant constructors) can consume them.
        let targs: Vec<Ty> = type_args
            .iter()
            .map(|t| self.resolve_type(t, span))
            .collect();
        // TICKET-187: `.decode[T](s)` is an ordinary member call; only `decode` on the `std.json`
        // module is JSON decode, recorded as `Resolution::Decode` on the callee for the compiler.
        // The rule table leaves it unnamed (its entry is the descriptor, DEC-214).
        if res.is_none()
            && let ExprKind::Field { obj, name, .. } = &callee.kind
            && let Some(m) = self.head_name(obj)
            && self.json_decode_member(&m, name)
        {
            let sig = super::infer_access::json_decode_sig();
            if args.len() != sig.params.len()
                || type_args.len() != sig.type_params.len()
                || !named.is_empty()
            {
                self.consume_named();
                self.infer_all(args);
                self.error(
                    span,
                    "decode takes one type argument and one str argument: `json.decode[T](s)`"
                        .to_string(),
                );
                return Ty::Unknown;
            }
            return self.infer_decode(callee.id, obj, &type_args[0], &args[0], span);
        }
        // Method call: `obj.method(args)`.
        if let ExprKind::Field {
            obj,
            name,
            name_span,
        } = &callee.kind
            && !crate::ast::is_tuple_index(name)
        {
            return self.infer_member_path_call(
                callee, res, obj, name, *name_span, args, named, &targs, span, expected,
            );
        }
        if let ExprKind::Ident(name) = &callee.kind {
            match &res {
                // A type parameter: the one bare name the rule table leaves unnamed. It is erased at
                // runtime and has no constructor; rustc rejects the shape too (E0308 `expected type
                // parameter Item, found struct Item` on `let _y: Item = Item(99)`).
                None => {
                    self.infer_all(args);
                    return self.type_param_shadow_error(
                        name,
                        &format!(
                            "a type parameter is erased at runtime, so it has no constructor; take a factory function (a `fn(...) -> {name}` parameter), or bound '{name}' by a protocol with a static requirement and call `{name}.<method>(...)`"
                        ),
                        span,
                    );
                }
                Some(
                    r
                    @ (Resolution::Builtin(_) | Resolution::StructCtor(_) | Resolution::Fn { .. }),
                ) => {
                    if let Some(ty) =
                        self.infer_item_call(callee, name, r, args, &targs, span, expected)
                    {
                        return ty;
                    }
                }
                // A bare imported variant (`Som(5)` after `import Som from Opt1`, or the prelude's
                // `Some` / `Ok` / `Err`): the variant constructor of its enum. A NULLARY variant is a
                // value, so calling it (`None(1)`) is the value call's `is not callable` below
                // (Rust: E0618).
                Some(Resolution::VariantFn {
                    enum_key, variant, ..
                }) => {
                    if self.reject_item_targs(name, args, &targs, span) {
                        return Ty::Unknown;
                    }
                    if let Some(v) = self.variants.get(&(enum_key.clone(), variant.clone())) {
                        let v = v.clone();
                        let pinned = self
                            .imported_variants
                            .get(name)
                            .and_then(|iv| iv.head.pinned.clone())
                            .unwrap_or_default();
                        for (_, a) in named {
                            self.infer_value(a);
                        }
                        return self.infer_variant_call(
                            &v,
                            name,
                            args,
                            &pinned,
                            callee.span,
                            span,
                            expected,
                        );
                    }
                }
                // A bare user-variant constructor (`Circle(5)`) is no longer allowed — variants are
                // scoped under their enum and must be written qualified (`Shape.Circle(5)`). The
                // table answers `Global` for a name no scope binds.
                Some(Resolution::Global { .. })
                    if self.lookup(name).is_none() && self.variant_owners.contains_key(name) =>
                {
                    let hint = self.qualify_hint(name);
                    self.error(span, hint);
                    for a in args {
                        self.infer_value(a);
                    }
                    return Ty::Unknown;
                }
                // A value the scopes hold, a module-level binding outside them, or `None`: the
                // value call below.
                Some(_) => {}
            }
        }
        // A value-call (closure / arbitrary expr) cannot take explicit type arguments.
        if !targs.is_empty() {
            let label = match callee.kind.as_ident() {
                Some(n) => format!("'{n}'"),
                None => "this expression".to_string(),
            };
            self.error(span, format!("{label} takes no type arguments"));
        }
        // Fall back: the callee is an arbitrary expression; it must evaluate to a function.
        let callee_ty = self.infer(callee);
        let name = callee.kind.as_ident().map(String::as_str);
        self.apply_value_call(Some(callee), name, callee_ty, args, named, span)
    }

    /// A call whose callee is the member path `obj.name`, dispatched on `res`, the rule table's
    /// answer for the callee (`resolve.rs`).
    #[allow(clippy::too_many_arguments)] // callee shape + its resolution + call shape + hint
    fn infer_member_path_call(
        &mut self,
        callee: &Expr,
        res: Option<Resolution>,
        obj: &Expr,
        name: &str,
        name_span: Span,
        args: &[Expr],
        named: &[(String, Expr)],
        targs: &[Ty],
        span: Span,
        expected: Option<&Ty>,
    ) -> Ty {
        if self.is_placeholder(name) {
            self.record_members_of(obj);
            return Ty::Unknown;
        }
        // A module-member call of a compile-time macro (`lib.f()`): a Field callee takes this route
        // and never reaches `infer_item_call`'s bare-name arm, so the refusal is repeated here.
        if let ExprKind::Field { obj, .. } = &callee.kind
            && let Some(m) = self.head_name(obj)
            && self.module_fn_is_macro(&m, name)
        {
            self.infer_all(args);
            self.error(
                span,
                format!("`{m}.{name}` is a compile-time macro; call it with `@{name}(...)`"),
            );
            return Ty::Unknown;
        }
        // A type parameter under a TYPE-LEVEL turbofish (`Item[int].tag()`, in either carrier) is
        // the parameter, which takes no type arguments (rustc E0109). A reject before any reading.
        if let Some(tname) = self.applied_type_param(obj) {
            self.infer_all(args);
            return self.type_param_shadow_error(
                &tname,
                &format!(
                    "a type parameter takes no type arguments and cannot be indexed (`{tname}[…]`)"
                ),
                span,
            );
        }
        match res {
            // `module.Struct(args)` / `module.Alias(args)`: a struct constructed through a
            // whole-module import (TICKET-172 for the exported alias, with its pinned arguments).
            Some(Resolution::StructCtor(key)) => {
                let Some(mname) = self.head_name(obj) else {
                    self.infer_all(args);
                    return Ty::Unknown;
                };
                let spelled = format!("{mname}.{name}");
                if let Some(target @ Ty::Struct(..)) = self.qualified_alias_ty(&mname, name) {
                    return self
                        .infer_alias_ctor_call(&target, &spelled, args, targs, span, expected);
                }
                let Some(info) = self
                    .imported_modules
                    .get(&*mname)
                    .and_then(|mid| self.module_sigs.get(mid))
                    .and_then(|sig| sig.struct_defs.get(name))
                    .cloned()
                else {
                    self.infer_all(args);
                    return Ty::Unknown;
                };
                // Editor hover (probe-gated no-op): the ctor signature the bare `Point(...)` path
                // records, at the module-qualified name token (`lib.Point(1, 2)`). One builder
                // (`struct_ctor_display_ty`), so both spellings cannot disagree.
                if self.hover_probe.is_some() {
                    let fty = Self::struct_ctor_display_ty(&info, &key);
                    self.hover_record_at(name_span, &fty, HoverKind::Func, info.doc.clone());
                }
                self.infer_qualified_struct_call(&info, name, &key, args, targs, span, expected)
            }
            // `module.Ctor(args)` — a qualified native builtin CONSTRUCTOR (`concurrency.Shared(0)`,
            // aliased `c.Shared(0)`, `time.timer(100)`): the same inference and license check the
            // bare name takes.
            Some(Resolution::Builtin(b)) => {
                if self.reject_item_targs(b.name(), args, targs, span) {
                    return Ty::Unknown;
                }
                self.infer_builtin_call(b, args, targs, span, expected)
                    .unwrap_or(Ty::Unknown)
            }
            // `T.member(args)` where `T` is an in-scope generic TYPE PARAMETER and `member` is no
            // instance method of its bounds. M24 — the STATIC-WITNESS call: legal exactly when one
            // of `T`'s bounds declares `member` as a STATIC requirement AND the enclosing fn's
            // hidden `$w:T` witness local is reachable here; a miss reports itself.
            Some(Resolution::WitnessStatic(tname)) => {
                self.infer_witness_static_call(&tname, name, args, name_span, span)
            }
            // A bound's INSTANCE method through the parameter (`T.get(v)`, Rust's
            // `T::get(&v)`) is the path value `T.get` applied.
            Some(Resolution::ParamMethodFn { .. }) => {
                let callee_ty = self.infer(callee);
                self.apply_value_call(None, Some(name), callee_ty, args, named, span)
            }
            // UFCS: `P.m(receiver, …)` names a protocol member; the first argument is the receiver.
            Some(Resolution::ProtocolMember {
                protocol, method, ..
            }) => self.infer_protocol_member_ufcs(&protocol, &method, name_span, args, targs, span),
            // A call through a type path: a variant constructor or a method of the type.
            Some(
                r @ (Resolution::Variant { .. }
                | Resolution::VariantFn { .. }
                | Resolution::MethodFn { .. }
                | Resolution::NativeStatic(_)),
            ) => {
                let Some((th, head_args)) = self.peel_type_path(obj) else {
                    self.infer_all(args);
                    return Ty::Unknown;
                };
                let variant =
                    matches!(r, Resolution::Variant { .. } | Resolution::VariantFn { .. });
                self.infer_type_member_call(
                    obj, &th, head_args, name, variant, name_span, args, targs, span, expected,
                )
            }
            // `pkg.deep(…)` after `import pkg.deep`: the full path names the module, also where
            // `pkg` has a member `deep` (the longest imported prefix wins, as in `pkg.deep.f()`).
            Some(Resolution::Module(_)) => {
                self.infer_all(args);
                for (_, value) in named {
                    self.infer(value);
                }
                self.consume_named();
                let path = crate::ast::dotted_path(callee).unwrap_or_else(|| name.to_string());
                let hidden = self.head_name(obj).filter(|pkg| {
                    self.imported_sig(pkg).is_some_and(|sig| {
                        sig.members.contains_key(name) || sig.types.contains(name)
                    })
                });
                let help = hidden.map(|pkg| {
                    format!(
                        "`import {path}` hides the member '{name}' of module '{pkg}'; to use \
                         that member, write `import {name} as <name> from {pkg}`"
                    )
                });
                self.error_help(span, format!("module {path} is not callable"), help);
                Ty::Unknown
            }
            // A struct or enum type path the table found no member on: the static call reports
            // the miss ("type 'E' has no static method 'm'").
            None => {
                if let Some((th, head_args)) = self.peel_type_path(obj)
                    && matches!(th.kind, TypeHeadKind::Struct | TypeHeadKind::Enum)
                {
                    return self.infer_type_member_call(
                        obj, &th, head_args, name, false, name_span, args, targs, span, expected,
                    );
                }
                self.infer_method_call(obj, name, name_span, args, targs, span, expected)
            }
            Some(_) => {
                // A type-only native name (Socket/Listener/FFI width/ptr) — no from-nothing ctor.
                // Gated on the module's own `builtins` so this fires ONLY for genuine native types; a
                // (non-builtin) user `sig.types` name — e.g. an exported type alias used as a bogus
                // `mod.Alias(x)` ctor — falls through to `infer_method_call` (its original error),
                // not this native-specific message.
                if let Some(Resolution::ModuleMember { .. }) = res
                    && let Some(mname) = self.head_name(obj)
                    && self
                        .imported_modules
                        .get(&*mname)
                        .and_then(|mid| self.module_sigs.get(mid))
                        .is_some_and(|sig| sig.builtins.contains_key(name))
                {
                    self.infer_all(args);
                    self.error(
                        span,
                        format!(
                            "'{mname}.{name}' has no constructor — it is a type-only native type (a value is obtained from the module's functions, e.g. net.connect/net.listen for a Socket)"
                        ),
                    );
                    return Ty::Unknown;
                }
                self.infer_method_call(obj, name, name_span, args, targs, span, expected)
            }
        }
    }

    /// A call through the type path `obj.name` whose head is `th`: a variant constructor when
    /// `variant` (the rule table answered `Variant`/`VariantFn`), else the static call, which also
    /// reports a miss. The head's written type arguments (`Box[int].Has(5)`), an alias head's pinned
    /// ones (`type IS = Box[str]; IS.of(3)`) and the member-level turbofish (`Box.make[U](x)`, the
    /// method's OWN `[U]`) compose here.
    #[allow(clippy::too_many_arguments)] // head + member + call shape + hint
    fn infer_type_member_call(
        &mut self,
        obj: &Expr,
        th: &TypeHead,
        head_args: Option<WrittenTypeArgs>,
        name: &str,
        variant: bool,
        name_span: Span,
        args: &[Expr],
        targs: &[Ty],
        span: Span,
        expected: Option<&Ty>,
    ) -> Ty {
        let vinfo = if variant {
            self.variants
                .get(&(th.key.clone(), name.to_string()))
                .cloned()
        } else {
            None
        };
        // `Type[T…].member(args)` — declaration-site turbofish for a generic TYPE.
        if let Some((type_exprs, _)) = head_args {
            let written: Vec<Ty> = type_exprs
                .iter()
                .map(|t| self.resolve_type(t, span))
                .collect();
            let Some(resolved) = self.written_head_args(
                &th.spelled,
                self.type_param_count(&th.key),
                th.pinned.clone(),
                written,
                span,
            ) else {
                self.infer_all(args);
                return Ty::Unknown;
            };
            if let Some(v) = vinfo {
                // A variant ctor takes NO method-level type args (`Box[int].Has[str](5)`).
                if !targs.is_empty() {
                    self.error(
                        span,
                        format!(
                            "variant '{name}' of '{}' takes no method type arguments",
                            th.name
                        ),
                    );
                }
                return self
                    .infer_variant_call(&v, name, args, &resolved, name_span, span, expected);
            }
            return self.infer_static_call(
                th, &th.name, name, args, &resolved, targs, name_span, span, expected,
            );
        }
        // An alias head (`Tone.Val(3)`, `lib.Tone.of(3)`, TICKET-172) threads the alias body's
        // pinned type arguments through both readings.
        if let Some(pinned) = th.pinned.clone() {
            if let Some(v) = vinfo {
                if !targs.is_empty() {
                    self.infer_all(args);
                    self.error(
                        span,
                        format!(
                            "variant '{name}' of '{}' takes no method type arguments",
                            th.spelled
                        ),
                    );
                    return Ty::Unknown;
                }
                return self.infer_variant_call(&v, name, args, &pinned, name_span, span, expected);
            }
            return self.infer_static_call(
                th,
                &th.spelled,
                name,
                args,
                &pinned,
                targs,
                name_span,
                span,
                expected,
            );
        }
        // Editor hover (probe-gated no-op): record the receiver `Col` of `Col.Val(3)` /
        // `Foo.default()` as its type.
        if self.hover_probe.is_some() && matches!(obj.kind, ExprKind::Ident(_)) {
            let ty = match th.kind {
                TypeHeadKind::Enum => Ty::enum_ty(th.key.clone(), Vec::new()),
                TypeHeadKind::Struct | TypeHeadKind::Protocol => {
                    Ty::Struct(th.key.clone(), Vec::new())
                }
            };
            self.hover_record_at(obj.span, &ty, HoverKind::Other, None);
        }
        if let Some(v) = vinfo {
            // The OLD gliding form `Enum.Variant[T](args)` (type args on the VARIANT) is removed —
            // explicit type args go on the TYPE: `Enum[T].Variant(args)`.
            if !targs.is_empty() {
                self.infer_all(args);
                self.error(
                    span,
                    format!(
                        "put the type arguments on the type: {}[{}].{name}(...)",
                        th.spelled,
                        render_targs(targs)
                    ),
                );
                return Ty::Unknown;
            }
            return self.infer_variant_call(&v, name, args, &[], name_span, span, expected);
        }
        // A STATIC (or receiver-first instance) method through the type. The member-level
        // turbofish is the bare carrier of the method's OWN `[U]` args (PART 2).
        self.infer_static_call(
            th,
            &th.spelled,
            name,
            args,
            &[],
            targs,
            name_span,
            span,
            expected,
        )
    }

    /// The "takes no type arguments" reject for a by-name item call (a builtin, a struct
    /// constructor, a fn). An alias of a struct passes: the constructor decides through
    /// `written_head_args` (TICKET-180 P2, TICKET-172). `true` when it reported.
    fn reject_item_targs(&mut self, name: &str, args: &[Expr], targs: &[Ty], span: Span) -> bool {
        let alias_takes_targs = matches!(self.alias_body_ty(name), Some(Ty::Struct(..)));
        if targs.is_empty() || self.name_is_generic(name) || alias_takes_targs {
            return false;
        }
        self.error(span, format!("'{name}' takes no type arguments"));
        for a in args {
            self.infer(a);
        }
        true
    }

    /// A call of the bare name `name` that the rule table answered `r` for: a builtin, a struct
    /// constructor or a module-level fn. `None` for a first-class builtin fn with no call arm of
    /// its own (the value call types it).
    #[allow(clippy::too_many_arguments)] // callee + resolution + call shape + hint
    fn infer_item_call(
        &mut self,
        callee: &Expr,
        name: &str,
        r: &Resolution,
        args: &[Expr],
        targs: &[Ty],
        span: Span,
        expected: Option<&Ty>,
    ) -> Option<Ty> {
        // A DIRECT call of a from-imported fn (`h()`) above its own `import` is the same
        // use-before-import as the bare read (`g := h`), but a direct callee never reaches
        // `infer_ident` — so the guard is repeated at this funnel, or the two spellings of one
        // concept would disagree. A same-module fn — never in `import_binds` — is untouched.
        if let Resolution::Fn { .. } = r {
            self.reject_read_above_import(name, true, callee.span);
            // A `@macro` fn runs in the compiler before this phase; it has no runtime entry point.
            if self.functions.get(name).is_some_and(|sig| sig.is_macro) {
                self.infer_all(args);
                self.error(
                    span,
                    format!("`{name}` is a compile-time macro; call it with `@{name}(...)`"),
                );
                return Some(Ty::Unknown);
            }
        }
        // Editor hover (probe-gated no-op): record a DISPLAY function type at the callee token so
        // hovering a CALL's callee yields its signature — the callee never reaches
        // `infer()`/`hover_record_expr`. A free fn → its declared `FnSig`; a struct ctor →
        // fields-to-`Struct`; a reserved builtin → its `builtin_sig` display sig. Emits no error.
        if self.hover_probe.is_some()
            && let Some(fty) = self.callee_display_ty(name)
        {
            // doc: a user-defined free fn owns its `FnSig::doc` and NOTHING else — an
            // undocumented user fn must NOT fall through to a builtin blurb.
            let doc = if let Some(sig) = self.functions.get(name) {
                sig.hover_doc()
            } else {
                self.name_docs
                    .get(name)
                    .cloned()
                    // A `native ctor` (`float()`, `bool()`) is not a first-class fn, so it is not
                    // in `functions`; its harvested sig is the only path to the `#` line above its
                    // `std/prelude.chz` decl. Prefer that over the builtin blurb, which documents
                    // the TYPE (`float` as an annotation), not the ctor call.
                    .or_else(|| self.builtin_sig(name).and_then(|sig| sig.doc))
                    .or_else(|| builtin_type_doc(name))
            };
            self.hover_record_at(callee.span, &fty, HoverKind::Func, doc);
        }
        if self.reject_item_targs(name, args, targs, span) {
            return Some(Ty::Unknown);
        }
        match r {
            Resolution::Builtin(b) => {
                // An alias of a builtin is its call head with the target's pinned type args
                // (`type L = List[int]; L()` is `List[int]()`); any args written on the alias call
                // come after, so a second application is rejected exactly as the spelled head's.
                // Only the alias resolve.rs actually chose supplies them — a same-named builtin
                // fn/type keeps its own (un)pinned args.
                let mut all = match self.alias_builtin_head(name) {
                    Some((ab, pinned)) if ab == *b => pinned,
                    _ => Vec::new(),
                };
                all.extend(targs.iter().cloned());
                self.infer_builtin_call(*b, args, &all, span, expected)
            }
            Resolution::StructCtor(key) => {
                Some(self.infer_struct_ctor_call(name, key, args, targs, span, expected))
            }
            Resolution::Local
            | Resolution::Global { .. }
            | Resolution::Fn { .. }
            | Resolution::Provider
            | Resolution::ParamMethodFn { .. }
            | Resolution::IndexCall
            | Resolution::TypeArgsCall
            | Resolution::Variant { .. }
            | Resolution::MethodFn { .. }
            | Resolution::NativeStatic(_)
            | Resolution::VariantFn { .. }
            | Resolution::WitnessStatic(_)
            | Resolution::ProtocolMember { .. }
            | Resolution::ModuleMember { .. }
            | Resolution::Module(_)
            | Resolution::Member
            | Resolution::PatBinding
            | Resolution::PatStruct(_)
            | Resolution::Decode(_) => {
                Some(self.infer_fn_call(name, args, targs, callee.span, span, expected))
            }
        }
    }

    /// A call of an arbitrary callee expression whose type is `callee_ty`: it must evaluate to a
    /// function. The value-call fallback of `infer_call_dispatch`, shared by the index-then-call
    /// reading of a call bracket and by a call through a type parameter's member (`T.get(v)`).
    pub(super) fn apply_value_call(
        &mut self,
        callee: Option<&Expr>,
        name: Option<&str>,
        callee_ty: Ty,
        args: &[Expr],
        named: &[(String, Expr)],
        span: Span,
    ) -> Ty {
        // The callee as written names it in an arity error (`h(1, 2)`: `'h' expects ...`); a callee
        // with no name (`fs[0](1, 2)`, `mk()(1, 2)`) is the generic `'closure'`.
        let head = name.unwrap_or("closure");
        match callee_ty {
            // A user fn / closure VALUE carrying keyword arguments (`g := greet; g(name="Bob")`):
            // resolve each label to a positional slot against the value's surface labels (Swift-style
            // keyword args through a value). Positional-only value calls skip this entirely (hot path).
            // TICKET-187: a variadic value packs its surplus the same way, under the same certainty.
            Ty::Func {
                params,
                ret,
                labels,
                variadic,
            } if !named.is_empty()
                || (variadic == crate::ast::Variadic::Pack
                    && callee
                        .and_then(|c| c.kind.as_ident())
                        .is_some_and(|n| self.labels_certain(n).is_some())) =>
            {
                // TICKET-139 (W14-2) — labels are surface-only (equality-neutral, DEC-108), so a
                // callee that is not certain to hold ONE known function may bind a permuted set of
                // names: `fs := [f, ren]; fs[1](a=1, b=2)` bound `a`/`b` by `f`'s labels and ran
                // `ren`. Only a `kw_certain` `Ident` binding keeps keyword calls; everything else
                // is a compile error (positional calls are unaffected).
                // TICKET-186: `labels_certain` is the one decider, shared with the by-name path.
                let key = callee
                    .and_then(|c| c.kind.as_ident())
                    .and_then(|n| self.labels_certain(n));
                let Some(key) = key else {
                    self.consume_named();
                    for a in args {
                        self.infer(a);
                    }
                    for (_, v) in named {
                        self.infer(v);
                    }
                    self.error(span, super::globals::KW_NOT_ONE_FN.to_string());
                    return *ret;
                };
                // Settled at the binding's `pop_scope` (a write may come after this call). Nothing
                // is recorded under the generic-arg prepass, and a closure body inferred more than
                // once (DEC-025) records each call once.
                let pending = (key, span);
                if !self.generic_arg_prepass && !self.kw_pending.contains(&pending) {
                    self.kw_pending.push(pending);
                }
                // A value binds the slots of the declaration it was read from (TICKET-197), so it
                // fills defaults and packs a variadic like a direct call. A value with no
                // declaration slots takes no keyword arguments, as the direct call does.
                let minp = labels.min_or(params.len());
                let all: Vec<Ty> = params.iter().chain(&labels.kw).cloned().collect();
                let Some(bound) = self.bind_call(
                    labels.slots.as_ref().map(|s| s.as_slice()),
                    head,
                    args,
                    0,
                    span,
                ) else {
                    return *ret;
                };
                self.check_args_range(head, &all, minp, &bound, span);
                *ret
            }
            Ty::Func {
                params,
                ret,
                labels,
                variadic,
            } => {
                // STRICT — an int never widens into a `float` param through a function VALUE (D3, like
                // every other sink) — write `f(1.0)`.
                //
                // Arity is a RANGE when the underlying declaration's trailing parameters carry
                // defaults: the callee fills the omitted ones itself, so `f := g; f()` is legal and so
                // is `f(1)`. `min_or` collapses to exact arity for everything else (a bare `fn(T)`
                // annotation, a closure, a builtin) — those carry no optional tail.
                let minp = labels.min_or(params.len());
                match variadic {
                    // A C `...` follows the params: the direct call's own check, no plan, so the VM
                    // hands the raw args to the extern as it does for a direct call.
                    crate::ast::Variadic::C => {
                        self.check_c_variadic_args(head, &params, args, span);
                    }
                    // The last param is the `List[T]` pack slot. Bind the surplus into it like a
                    // direct call; a keyword-only tail (`labels.kw`) is callee-filled when defaulted
                    // and a `missing required keyword argument` error when it is not.
                    crate::ast::Variadic::Pack => {
                        let all: Vec<Ty> = params.iter().chain(&labels.kw).cloned().collect();
                        let slots =
                            callable_slots(&labels.names, minp, all.len(), Some(params.len() - 1));
                        if let Some(bound) = self.bind_call(Some(&slots), head, args, 0, span) {
                            self.check_args_range(head, &all, minp, &bound, span);
                        }
                    }
                    crate::ast::Variadic::No => {
                        self.check_args_range(head, &params, minp, args, span);
                    }
                }
                *ret
            }
            Ty::Unknown => {
                self.consume_named();
                for a in args {
                    self.infer(a);
                }
                // An editor probe may stand in a keyword argument of a callee not declared yet.
                if self.placeholder_probe {
                    for (_, a) in named {
                        self.infer(a);
                    }
                }
                Ty::Unknown
            }
            Ty::Var(_) => {
                self.consume_named();
                for a in args {
                    self.infer(a);
                }
                self.unbound_use_error(span, &callee_ty)
            }
            other @ Ty::Int
            | other @ Ty::Float
            | other @ Ty::Bool
            | other @ Ty::Str
            | other @ Ty::Bytes
            | other @ Ty::ByteArray
            | other @ Ty::Nil
            | other @ Ty::Never
            | other @ Ty::List(_)
            | other @ Ty::Map(..)
            | other @ Ty::Set(_)
            | other @ Ty::Tuple(_)
            | other @ Ty::Struct(..)
            | other @ Ty::Enum(..)
            | other @ Ty::Param(_)
            | other @ Ty::Result(..)
            | other @ Ty::Option(_)
            | other @ Ty::Channel(_)
            | other @ Ty::Shared(_)
            | other @ Ty::Atomic(_)
            | other @ Ty::AtomicInt
            | other @ Ty::RwShared(_)
            | other @ Ty::Socket
            | other @ Ty::Udp
            | other @ Ty::Listener
            | other @ Ty::Writer
            | other @ Ty::Reader
            | other @ Ty::Child
            | other @ Ty::Ptr
            | other @ Ty::Width(_)
            | other @ Ty::Protocol(..)
            | other @ Ty::Module(_) => {
                for a in args {
                    self.infer(a);
                }
                self.error(span, format!("{other} is not callable"));
                Ty::Unknown
            }
        }
    }

    /// The one refusal for a callee that takes no named arguments: a native, builtin or `extern`
    /// callee, whose sig has no [`FnSig::slots`]. Infers each named value once (so its own errors
    /// still surface) and marks the call's named arguments consumed.
    pub(super) fn refuse_named(&mut self, head: &str, named: &[(String, Expr)], span: Span) {
        if !self.consume_named() {
            return;
        }
        self.error(
            span,
            format!("'{head}' takes no named arguments; pass its arguments positionally"),
        );
        for (_, v) in named {
            self.infer_value(v);
        }
    }

    /// **The one call binder.** Binds `args` and `named` against the slots of the declaration (or
    /// `kw_certain` function value) the checker's own dispatch already picked, and returns the
    /// positional argument list for the caller's existing arg check:
    ///
    /// * `Some(Borrowed(args))` — nothing to bind (a positional call that fills no default), or a
    ///   native callee (`slots` `None`), whose named arguments [`Self::refuse_named`] reports;
    /// * `Some(Owned(bound))` — the bound list: supplied arguments in slot order, each omitted
    ///   default as a synthetic fill node, the variadic surplus packed into one `List`. Its
    ///   [`ArgFill`] plan is recorded in [`Self::call_plans`] for the compiler;
    /// * `None` — a binding error was reported and every argument inferred once; the caller
    ///   returns `Ty::Unknown` and adds no arity error.
    ///
    /// The call's named arguments and NodeId come from [`Self::call_ctx`], which `infer_call` sets
    /// for the call it dispatches. `n_targs` is the count of type arguments the call forwards to a
    /// generic field provider (DEC-035): a `Dflt::GenericProvider` slot without a full turbofish
    /// stays unfilled.
    pub(super) fn bind_call<'a>(
        &mut self,
        slots: Option<&[crate::desugar::SlotSpec]>,
        head: &str,
        args: &'a [Expr],
        n_targs: usize,
        span: Span,
    ) -> Option<std::borrow::Cow<'a, [Expr]>> {
        use std::borrow::Cow;
        let (call_id, named, pack_origin) = match &self.call_ctx {
            Some(c) => (c.id, c.named.clone(), c.pack_origin),
            None => (crate::ast::NodeId::SYNTH, Vec::new(), span),
        };
        let named = &named[..];
        let Some(slots) = slots else {
            if !named.is_empty() {
                self.refuse_named(head, named, span);
            }
            return Some(Cow::Borrowed(args));
        };
        self.record_call_labels(slots, args);
        if !named.is_empty() {
            self.consume_named();
        }
        let plan = match self.plan_call(slots, args, named, n_targs, span) {
            Err((msg, at)) => {
                self.error(at, msg);
                for a in args {
                    self.infer_value(a);
                }
                for (_, v) in named {
                    self.infer_value(v);
                }
                return None;
            }
            Ok(None) => return Some(Cow::Borrowed(args)),
            Ok(Some(plan)) => plan,
        };
        let pick = |ci: usize| -> Expr {
            if ci < args.len() {
                args[ci].clone()
            } else {
                named[ci - args.len()].1.clone()
            }
        };
        let bound: Vec<Expr> = plan
            .iter()
            .map(|f| match f {
                ArgFill::Arg(ci) => pick(*ci),
                ArgFill::Pack(cis) => Expr {
                    id: crate::ast::NodeId::SYNTH,
                    kind: ExprKind::List(
                        cis.iter().map(|&ci| pick(ci)).collect(),
                        Some(pack_origin),
                    ),
                    span,
                },
                ArgFill::Provider(name) => Expr {
                    id: crate::ast::NodeId::SYNTH,
                    kind: ExprKind::Call {
                        callee: Box::new(Expr {
                            id: crate::ast::NodeId::SYNTH,
                            kind: ExprKind::Ident(name.clone()),
                            span,
                        }),
                        args: Vec::new(),
                        named: Vec::new(),
                        type_args: Vec::new(),
                        bracket: None,
                    },
                    span,
                },
                // The checker types a renumbered clone; the compiler compiles the declaration's
                // own node, in its declaring module.
                ArgFill::Inline { expr, .. } => {
                    let mut e = expr.clone();
                    crate::ast::renumber_expr(&mut e);
                    e
                }
                ArgFill::Literal(d) => Expr {
                    id: crate::ast::NodeId::SYNTH,
                    kind: literal_expr_kind(*d),
                    span,
                },
            })
            .collect();
        if let Some((from, _)) = self
            .current_provider
            .clone()
            .filter(|_| self.records_node(call_id))
        {
            for f in &plan {
                if let ArgFill::Provider(to) = f {
                    let e = self.provider_edges.entry(from.clone()).or_default();
                    if !e.0.contains(to) {
                        e.0.push(to.clone());
                    }
                }
            }
        }
        if self.records_node(call_id) {
            crate::checker::record_call_table_entry(
                &mut self.call_plans,
                &mut self.table_conflicts,
                (self.graph_module_idx, call_id.0),
                plan,
                "call-plan",
                span,
            );
        }
        Some(Cow::Owned(bound))
    }

    /// [`Self::bind_call`] against `sig`'s slots. A native sig builds its slots here, on first need:
    /// a named argument, a variadic, or a call that leaves out a parameter. A call that passes every
    /// parameter by position binds nothing, as `bind_call` would answer, without building them.
    pub(super) fn bind_sig<'a>(
        &mut self,
        sig: &FnSig,
        head: &str,
        args: &'a [Expr],
        n_targs: usize,
        span: Span,
    ) -> Option<std::borrow::Cow<'a, [Expr]>> {
        if sig.native.is_none() {
            return self.bind_call(sig.slots.as_deref(), head, args, n_targs, span);
        }
        let named = self.call_ctx.as_ref().is_some_and(|c| !c.named.is_empty());
        if !named
            && !self.placeholder_probe
            && sig.variadic.is_none()
            && args.len() >= sig.params.len()
        {
            return Some(std::borrow::Cow::Borrowed(args));
        }
        let slots = sig.native_slots();
        self.bind_call(slots.as_deref(), head, args, n_targs, span)
    }

    /// Mark the named arguments of the call being dispatched ([`Self::call_ctx`]) consumed: a binder
    /// or a refusal answered them. Returns `false` when they already were.
    pub(super) fn consume_named(&mut self) -> bool {
        match &mut self.call_ctx {
            Some(c) => !std::mem::replace(&mut c.consumed, true),
            None => true,
        }
    }

    /// The call-binding slots of `method` on a struct or enum receiver.
    pub(super) fn method_slots(
        &self,
        recv: &Ty,
        method: &str,
    ) -> Option<Vec<crate::desugar::SlotSpec>> {
        match recv {
            Ty::Struct(k, _) => self.struct_shape(k)?.methods.get(method)?.slots.clone(),
            Ty::Enum(..) | Ty::Option(_) | Ty::Result(..) => self
                .enum_methods_of(recv.as_enum()?.0)?
                .get(method)?
                .slots
                .clone(),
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
            | Ty::Var(_) => None,
        }
    }

    /// The ONE map from a classified default to its fill: `S(...)` and `json.decode[S]` both read
    /// it (TICKET-198). `None` is a hole the callee's prologue fills (legal only as a trailing run).
    pub(super) fn default_fill(&self, d: &crate::desugar::Dflt, n_targs: usize) -> Option<ArgFill> {
        use crate::desugar::Dflt;
        match d {
            Dflt::CalleeFilled => None,
            Dflt::GenericProvider { tps, .. } if n_targs != *tps => None,
            Dflt::Provider { name, .. } | Dflt::GenericProvider { name, .. } => {
                Some(ArgFill::Provider(name.clone()))
            }
            Dflt::Literal(d) => Some(ArgFill::Literal(*d)),
            Dflt::Inline(e) => Some(ArgFill::Inline {
                module: self
                    .module_idx_of_file
                    .get(&e.span.source_file())
                    .copied()
                    .unwrap_or(self.graph_module_idx),
                expr: e.clone(),
            }),
        }
    }

    /// [`Self::bind_call`]'s decision: `Ok(None)` when the call needs no binding (no named
    /// argument, not variadic, and some omitted slot has no default), else the slot plan, or the
    /// binding error and its span. A message about one named argument points at its value.
    fn plan_call(
        &self,
        slots: &[crate::desugar::SlotSpec],
        args: &[Expr],
        named: &[(String, Expr)],
        n_targs: usize,
        span: Span,
    ) -> Result<Option<Vec<ArgFill>>, (String, Span)> {
        let np = args.len();
        let n = slots.len();
        let slot_name = |i: usize| -> String {
            slots[i]
                .name
                .clone()
                .unwrap_or_else(|| format!("#{}", i + 1))
        };
        let unknown = |k: &str| -> String {
            let known: Vec<&str> = slots.iter().filter_map(|s| s.name.as_deref()).collect();
            unknown_named_arg(k, &known)
        };
        let variadic = slots.iter().position(|s| s.is_variadic);
        if variadic.is_none() {
            let fillable = np < n && (np..n).all(|i| slots[i].default.is_some());
            if named.is_empty() && !fillable {
                return Ok(None);
            }
            if np > n {
                return Err((
                    format!("too many arguments: expected at most {n}, got {np}"),
                    span,
                ));
            }
        }
        // `by_slot[i]` = the combined index (`args ++ named values`) supplied for slot `i`.
        let mut by_slot: Vec<Option<usize>> = vec![None; n];
        let pos_limit = variadic.unwrap_or(n);
        for (i, s) in by_slot.iter_mut().enumerate().take(np.min(pos_limit)) {
            *s = Some(i);
        }
        for (j, (k, v)) in named.iter().enumerate() {
            let Some(idx) = slots.iter().position(|s| s.name.as_deref() == Some(k)) else {
                return Err((unknown(k), v.span));
            };
            if Some(idx) == variadic {
                return Err((
                    format!(
                        "argument '{k}' is the variadic parameter and cannot be passed by name (it collects the surplus positionals)"
                    ),
                    v.span,
                ));
            }
            if idx < np.min(pos_limit) {
                return Err((
                    format!("argument '{k}' specified both positionally and by name"),
                    v.span,
                ));
            }
            if by_slot[idx].is_some() {
                return Err((format!("duplicate named argument '{k}'"), v.span));
            }
            by_slot[idx] = Some(np + j);
        }
        let mut out: Vec<Option<ArgFill>> = Vec::with_capacity(n);
        for (i, s) in by_slot.into_iter().enumerate() {
            if Some(i) == variadic {
                out.push(Some(ArgFill::Pack((i..np).collect())));
                continue;
            }
            match (s, &slots[i].default) {
                (Some(ci), _) => out.push(Some(ArgFill::Arg(ci))),
                (None, Some(d)) => out.push(self.default_fill(d, n_targs)),
                (None, None) => {
                    let kind = if variadic.is_some_and(|v| i > v) {
                        "missing required keyword argument"
                    } else {
                        "missing required argument"
                    };
                    return Err((format!("{kind} '{}'", slot_name(i)), span));
                }
            }
        }
        // A trailing run of callee-filled slots is what a short call encodes.
        while matches!(out.last(), Some(None)) {
            out.pop();
        }
        // Anything still unfilled sits BEFORE a supplied argument, which a short call cannot
        // express: it pushes fewer values, it cannot leave a gap.
        if let Some(i) = out.iter().position(Option::is_none) {
            let later = (i + 1..out.len())
                .find(|&j| out[j].is_some())
                .map(slot_name)
                .unwrap_or_default();
            let p = slot_name(i);
            return Err((
                format!(
                    "the default for '{p}' is filled by the callee and can only be omitted from the END of a call, but '{later}' is supplied after it — pass '{p}' explicitly"
                ),
                span,
            ));
        }
        Ok(Some(
            out.into_iter()
                .map(|f| f.expect("no hole remains"))
                .collect(),
        ))
    }

    /// The member a call `recv.member(..)` reads as data, not as a method: a struct field when the
    /// struct has no method of that name (a method wins), or a module global that holds no fn.
    /// `None` for every other receiver and member.
    pub(super) fn data_member_ty(&self, recv_ty: &Ty, member: &str) -> Option<Ty> {
        match recv_ty {
            Ty::Struct(sname, targs) => {
                if self
                    .struct_shape(sname)
                    .is_some_and(|info| info.methods.contains_key(member))
                {
                    return None;
                }
                self.struct_field_ty(sname, targs, member)
            }
            Ty::Module(mname) => self
                .module_slot(mname, member)
                .filter(|m| !m.holds_fn())
                .map(|m| m.ty.clone()),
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
            | Ty::Unknown
            | Ty::Var(_) => None,
        }
    }

    /// The type parameter a member call's receiver applies (`Item[int]` in `Item[int].tag()`), when
    /// that name is a shadowing type parameter here.
    fn applied_type_param(&self, obj: &Expr) -> Option<String> {
        type_apply_param_head(obj).filter(|t| self.shadowing_type_param(t))
    }

    /// The one answer to whether a call's one-arg bracket indexes its head (`fs[k](10)`) or passes
    /// a type argument (`idt[int](3)`). Never an index when the head is a fn-like path; a bare name
    /// indexes when it binds a local or a global; a member head indexes when its member is data
    /// ([`Self::data_member_ty`]) for the receiver's type: inferred once for a value receiver
    /// (`res` is `Member`), learned by a speculative probe for any other.
    fn bracket_is_index(&mut self, callee: &Expr, res: Option<&Resolution>) -> bool {
        if self.path_fn(callee).is_some() {
            return false;
        }
        match &callee.kind {
            ExprKind::Ident(n) => {
                matches!(
                    self.head_binding(n),
                    HeadBinding::Local | HeadBinding::Global
                )
            }
            ExprKind::Field { obj, name, .. } if !crate::ast::is_tuple_index(name) => {
                #[cfg(any(test, feature = "test-api"))]
                {
                    self.bracket_receivers += 1;
                }
                // TICKET-269: a value receiver both readings infer first is inferred once, here,
                // with its diagnostics, and the chosen reading's `infer(obj)` takes it from
                // `handed_recv`. A bare name stays a probe: it costs O(1), and a method call
                // reports its task write before it reads the name. An applied type parameter is
                // rejected before either reading infers it.
                if matches!(res, Some(Resolution::Member))
                    && obj.kind.as_ident().is_none()
                    && self.applied_type_param(obj).is_none()
                {
                    let recv = self.infer(obj);
                    self.handed_recv = Some((obj.id, recv.clone()));
                    return self.data_member_ty(&recv, name).is_some();
                }
                let mark = self.diag_mark();
                let recv = self.infer(obj);
                self.diag_rollback(mark);
                self.data_member_ty(&recv, name).is_some()
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Interp(_)
            | ExprKind::Bytes(_)
            | ExprKind::RawStr(_)
            | ExprKind::Bool(_)
            | ExprKind::NoneLit
            | ExprKind::Void
            | ExprKind::List(..)
            | ExprKind::Tuple(_)
            | ExprKind::Map(_)
            | ExprKind::Set(_)
            | ExprKind::Comprehension { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Compare { .. }
            | ExprKind::Range { .. }
            | ExprKind::Call { .. }
            | ExprKind::Field { .. }
            | ExprKind::Index { .. }
            | ExprKind::Try(_)
            | ExprKind::OptChain { .. }
            | ExprKind::NullCoalesce { .. }
            | ExprKind::Closure { .. }
            | ExprKind::Match { .. }
            | ExprKind::IfElse { .. }
            | ExprKind::Recover(..)
            | ExprKind::Quote(_)
            | ExprKind::Hole { .. }
            | ExprKind::MacroCall { .. }
            | ExprKind::ElseGuard { .. } => false,
        }
    }
}

/// TICKET-187 — the one slot builder for a callee with no declaration to bind against: a protocol
/// requirement (it binds by the PROTOCOL's parameter names and declares no defaults, so `min` is
/// its arity) and a fn value whose type carries no declaration slots (its labels and callee-filled
/// tail from `min`). Slot `i` is named `names[i]` and callee-filled from `min` on. The `variadic`
/// slot, when there is one, packs the surplus positionals and carries no default (`min` always
/// covers it, as `min_callable_params` counts the pack).
pub(super) fn callable_slots(
    names: &[Option<String>],
    min: usize,
    len: usize,
    variadic: Option<usize>,
) -> Vec<crate::desugar::SlotSpec> {
    (0..len)
        .map(|i| {
            let is_variadic = variadic == Some(i);
            crate::desugar::SlotSpec {
                name: names.get(i).cloned().flatten(),
                default: (i >= min && !is_variadic).then_some(crate::desugar::Dflt::CalleeFilled),
                is_variadic,
            }
        })
        .collect()
}

/// The bare head NAME of a type-level turbofish, in either carrier the parser produces:
/// `Type[int]` and `Type[int, str]` both arrive as an `Index` over an `Ident`. Syntax only —
/// whether that name is a shadowing type parameter is [`Checker::shadowing_type_param`]'s single
/// answer. That excludes a LOCAL binding (so `arr[i].len()` is untouched) but deliberately NOT a
/// module GLOBAL: a type parameter is the inner scope, so it shadows a global of the same name for
/// the whole body, and `g[0]` under `fn h[g](…)` is the parameter — Go answers the same.
fn type_apply_param_head(obj: &Expr) -> Option<String> {
    match &obj.kind {
        ExprKind::Index { obj: tobj, .. } => tobj.kind.as_ident().cloned(),
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Interp(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Void
        | ExprKind::Ident(_)
        | ExprKind::List(..)
        | ExprKind::Tuple(_)
        | ExprKind::Map(_)
        | ExprKind::Set(_)
        | ExprKind::Comprehension { .. }
        | ExprKind::Unary { .. }
        | ExprKind::Binary { .. }
        | ExprKind::Compare { .. }
        | ExprKind::Range { .. }
        | ExprKind::Call { .. }
        | ExprKind::Field { .. }
        | ExprKind::Try(_)
        | ExprKind::OptChain { .. }
        | ExprKind::NullCoalesce { .. }
        | ExprKind::Closure { .. }
        | ExprKind::Match { .. }
        | ExprKind::IfElse { .. }
        | ExprKind::Recover(..)
        | ExprKind::Quote(_)
        | ExprKind::Hole { .. }
        | ExprKind::MacroCall { .. }
        | ExprKind::ElseGuard { .. } => None,
    }
}

/// The one type argument of a `Shared[T](..)`-style turbofish, if exactly one was written.
pub(super) fn single_targ(targs: &[Ty]) -> Option<&Ty> {
    match targs {
        [t] => Some(t),
        _ => None,
    }
}

/// The expression a native decl's literal default spells, for the checker to type a filled slot.
fn literal_expr_kind(d: crate::base::builtin_method::DeclDefault) -> ExprKind {
    use crate::base::builtin_method::DeclDefault;
    match d {
        DeclDefault::Int(n) => ExprKind::Int(n),
        DeclDefault::Float(x) => ExprKind::Float(x),
        DeclDefault::Bool(b) => ExprKind::Bool(b),
        DeclDefault::Str(s) => ExprKind::Str(s.to_string()),
        DeclDefault::None => ExprKind::NoneLit,
    }
}

/// THE message for a keyword argument `k` that names no parameter; `known` are the callee's
/// parameter names.
pub(super) fn unknown_named_arg(k: &str, known: &[&str]) -> String {
    if known.is_empty() {
        format!("unknown named argument '{k}'")
    } else {
        format!(
            "unknown named argument '{k}' (its parameters are: {})",
            known.join(", ")
        )
    }
}
