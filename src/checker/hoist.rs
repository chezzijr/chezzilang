//! Checker: collecting names, docs and widths, hoisting declarations, native decls, the native
//! prelude, marshalling checks.
//! Split out of `src/checker/setup.rs`. `super::*` is the parent module.

use super::sig::TypePos;
use super::*;
use std::collections::BTreeMap;

impl Checker {
    /// First sub-pass: learn every struct/enum *name* so `resolve_type` can recognize them even
    /// when used before their definition (or inside each other).
    pub(super) fn collect_names(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            match &s.kind {
                // A second declaration of a type name is reported by `GlobalBinding::clashes`.
                StmtKind::Struct { name, .. } => {
                    self.struct_names.insert(name.clone());
                }
                StmtKind::Enum { name, .. } => {
                    self.enum_names.insert(name.clone());
                }
                // A file-backed native std module (`std/regex.chz`) checked STANDALONE as the ENTRY
                // (`chezzi check std/regex.chz` / editor/LSP) goes through this normal module path
                // (native:None), unlike the import path (native:Some → `harvest_native_module`). Register
                // the `native struct`'s bare name so a later same-file `native fn` return type that
                // references it (e.g. `find -> Result[Option[Match]]`) resolves — `check_module`
                // installs its fields and methods after the hoist. Stdlib-only (a user-file `native
                // struct` is rejected downstream in the hoist pass); the import path never reaches here.
                StmtKind::NativeStruct { name, .. } if self.current_module_is_stdlib => {
                    self.struct_names.insert(name.clone());
                    // A handle type (`Shared`) keeps its builtin identity, as `bind_own_builtins` gives it
                    // on the import path.
                    if BuiltinType::from_name(name).is_some_and(|b| b.owner().is_some()) {
                        self.builtin_binds.insert(name.clone(), name.clone());
                    }
                }
                StmtKind::TypeAlias { name, ty, .. } => {
                    // Only keywords are reserved: an alias named after a builtin type shadows it in
                    // this module (`tests/shadowing_grid.rs`).
                    if !self.aliases.contains_key(name) {
                        self.aliases.insert(name.clone(), ty.clone());
                        // TICKET-262: a width type describes the C boundary only, and an alias body
                        // expands at any use, so an alias body never carries one.
                        let mut widths = Vec::new();
                        Self::collect_width_names(ty, &mut widths);
                        for w in widths {
                            self.error(s.span, super::sig::width_outside_c_msg(&w));
                        }
                    }
                }
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
                | StmtKind::Fn(_)
                | StmtKind::Protocol { .. }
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
                | StmtKind::Expr(_) => {}
            }
        }
    }

    /// Collect doc-comments for the module's top-level NON-fn declarations (struct/enum/protocol/
    /// type-alias names + top-level `let` bindings) into `name_docs`, keyed by simple name.
    /// Free fns and methods carry their doc on `FnSig::doc` instead (handled in `fn_sig`). Purely for
    /// LSP hover — never consulted by checking/codegen, so it is behavior-neutral.
    pub(super) fn collect_docs(&mut self, stmts: &[Stmt]) {
        for s in stmts {
            match &s.kind {
                StmtKind::Struct {
                    name, doc: Some(d), ..
                }
                | StmtKind::Enum {
                    name, doc: Some(d), ..
                }
                | StmtKind::Protocol {
                    name, doc: Some(d), ..
                }
                | StmtKind::TypeAlias {
                    name, doc: Some(d), ..
                } => {
                    self.name_docs.insert(name.clone(), d.clone());
                }
                // A top-level `let` binds (possibly multiple) names; surface the doc on each.
                StmtKind::Let {
                    target,
                    doc: Some(d),
                    ..
                } => {
                    for n in target.binder_names() {
                        self.name_docs.insert(n, d.clone());
                    }
                }
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
                | StmtKind::Fn(_)
                | StmtKind::Struct { .. }
                | StmtKind::Protocol { .. }
                | StmtKind::Enum { .. }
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
                | StmtKind::Expr(_) => {}
            }
        }
    }

    /// Collect every fixed-width FFI type name (`int8`..`uint64`) referenced anywhere in `ty`,
    /// recursing through composites (`Generic` args, `Func` params/return, `Tuple` elements). Used
    /// to license a width-alias only when its defining module imported all the widths it embeds.
    pub(super) fn collect_width_names(ty: &Type, out: &mut Vec<String>) {
        match ty {
            Type::Nil(_) => {}
            Type::Named { name: n, .. } => {
                if crate::native::ffi::is_width(n) {
                    out.push(n.clone());
                }
            }
            Type::Generic(_, args, ..) => {
                for a in args {
                    Self::collect_width_names(a, out);
                }
            }
            Type::Func { params, ret, .. } => {
                for p in params {
                    Self::collect_width_names(p, out);
                }
                Self::collect_width_names(ret, out);
            }
            Type::Tuple(elems) => {
                for e in elems {
                    Self::collect_width_names(e, out);
                }
            }
            // A module-qualified head can be a width (`ffi.int8`); its type arguments are walked too.
            Type::Qualified { name, args, .. } => {
                if crate::native::ffi::is_width(name) {
                    out.push(name.clone());
                }
                for a in args {
                    Self::collect_width_names(a, out);
                }
            }
        }
    }

    /// Second sub-pass: resolve and register signatures, fields, and variants. Redeclarations
    /// (a name defined twice) are reported here — otherwise "last write wins" would silently
    /// mis-type or, for struct methods, panic in pass 2 on a key that no longer exists.
    pub(super) fn hoist(&mut self, stmts: &[Stmt]) {
        // Protocols first: function/struct signatures may reference them in type-parameter bounds.
        // Two passes, so a protocol's method signature may name itself or a later protocol.
        self.insert_protocols_in_two_passes(|c| {
            for s in stmts {
                if let StmtKind::Protocol {
                    name,
                    type_params,
                    methods,
                    embeds,
                    ..
                } = &s.kind
                {
                    c.hoist_protocol(name, type_params, methods, embeds, s.span);
                }
            }
        });
        // TICKET-202 — resolve every embed's args once, in its own protocol's scope, now that a
        // forward protocol name resolves, and before any reader (validation included) runs.
        for s in stmts {
            if let StmtKind::Protocol {
                name,
                type_params,
                embeds,
                ..
            } = &s.kind
            {
                self.resolve_protocol_embeds(name, type_params, embeds, s.span);
            }
        }
        // M22 — validate embeds in a SECOND pass, now that every protocol is registered, so a forward
        // (or cyclic) embed reference resolves. Collision/cycle detection lives here (declare-time,
        // authoritative — before any satisfaction check can recurse into a cycle).
        for s in stmts {
            if let StmtKind::Protocol {
                name,
                type_params,
                methods,
                embeds,
                ..
            } = &s.kind
            {
                self.validate_protocol_embeds(name, type_params, methods, embeds, s.span);
            }
        }
        // Extern param/return marshallability is validated AFTER this loop (collected here), so a
        // struct passed/returned BY VALUE may be DECLARED AFTER the extern block: `self.structs`
        // (field info, which `assert_marshallable` inspects for a flat-scalar struct) is only fully
        // populated once every struct in the module has been hoisted. `collect_names` already
        // pre-registered struct *names*, so `resolve_type` accepts the forward reference inline.
        // TICKET-250 (D4): the same holds for every conformance question a type spelling asks
        // (`Set[Node]` inside `Node`, `Map[R, _]` before `R`, `Box[A]` with a bounded `Box`).
        // Each is deferred here and discharged at the end of this function.
        let outer_obligations = self.deferred_obligations.replace(Vec::new());
        for s in stmts {
            match &s.kind {
                StmtKind::Fn(decl) => {
                    // Only keywords are reserved: a fn named after a builtin fn or constructor (`ord`,
                    // `range`, `Range`) shadows it in this module; the name resolves to the user fn
                    // first (`resolve::classify_ident`). A second declaration of the name is
                    // reported by `GlobalBinding::clashes`.
                    let sig = self.fn_sig(decl, decl.name_span, None);
                    self.note_decl_span(decl.name_span);
                    self.functions.insert(decl.name.clone(), sig);
                    // Same-module fn name (top-level `fn` only, NOT an import) — licenses the
                    // generic-fn-as-value turbofish B-path in `infer_index`; the compiler reads
                    // the head's recorded `Resolution`.
                    self.local_fn_names.insert(decl.name.clone());
                }
                StmtKind::Struct {
                    name,
                    name_span,
                    type_params,
                    protocols,
                    fields,
                    methods,
                    ..
                } => {
                    self.note_decl_span(*name_span);
                    for m in methods {
                        self.note_decl_span(m.name_span);
                    }
                    // Only keywords are reserved: a struct named after a builtin type shadows it in
                    // this module (the hoist insert below overwrites a pre-seeded stdlib layout). A
                    // second declaration of the name is reported by `GlobalBinding::clashes`.
                    // The struct's type parameters are in scope across its field and method
                    // signatures (so `first: A` and `fn push(self, x: T)` resolve `A`/`T`).
                    let saved = self.declare_type_params(type_params, s.span);
                    let listed = self.resolve_listed(protocols, name);
                    // A repeated field name adds a dead-but-still-positionally-required ctor slot
                    // (ctor is positional over the field Vec; field lookup is first-wins) — reject it.
                    self.report_dup_names(
                        fields.iter().map(|f| (f.name.as_str(), f.name_span)),
                        "field",
                    );
                    // A repeated method name silently last-wins (the HashMap collapses it) — reject at
                    // hoist so the dup is the headline error, not a downstream return-type mismatch.
                    // A repeat a protocol slot keys (static `from`s) is kept as overloads.
                    let slots = self.report_dup_methods(methods, &listed);
                    // A field and a method may not share a name on the same struct (mirrors the enum
                    // variant/static disjointness below): `p.f` would be ambiguous between the two.
                    let field_names: std::collections::HashSet<&str> =
                        fields.iter().map(|f| f.name.as_str()).collect();
                    for m in methods {
                        if field_names.contains(m.name.as_str()) {
                            self.error(
                                m.name_span,
                                format!(
                                    "'{}' is declared as both a field and a method of '{name}'",
                                    m.name
                                ),
                            );
                        }
                    }
                    let field_slots =
                        crate::desugar::field_slots(fields, s.span.file, name, type_params);
                    let defaulted_fields: Vec<String> = fields
                        .iter()
                        .filter(|f| f.default.is_some())
                        .map(|f| f.name.clone())
                        .collect();
                    // `Self` names this concrete struct in a field type and in a method sig alike
                    // (parameterized by its own type params — the layout isn't inserted yet, so build
                    // the self-ty directly from the in-scope `type_params`, matching
                    // `struct_self_ty`'s shape). Installed across the field annotations too: a
                    // recursive `next: Self?` is the same `Self` a method returns.
                    let self_ty = Ty::Struct(
                        self.bare_key(name),
                        type_params
                            .iter()
                            .map(|tp| Ty::Param(tp.name.clone()))
                            .collect(),
                    );
                    let saved_self = self.current_self_ty.replace(self_ty.clone());
                    let fields: Vec<(String, Ty)> = fields
                        .iter()
                        .map(|f| {
                            (
                                f.name.clone(),
                                self.resolve_type_at(&f.ty, s.span, TypePos::Field),
                            )
                        })
                        .collect();
                    let sigs: Vec<(String, FnSig)> = (0..methods.len())
                        .map(|i| {
                            let sig = self.method_sig_at(methods, i, &self_ty);
                            (methods[i].name.clone(), sig)
                        })
                        .collect();
                    let overloads = super::from_overload::overload_sets(slots, &sigs);
                    self.record_overload_names(methods, &overloads);
                    let methods = sigs.into_iter().collect();
                    self.current_self_ty = saved_self;
                    self.exit_type_params(saved);
                    let origin = if self.current_module_is_stdlib {
                        StructOrigin::Builtin
                    } else {
                        StructOrigin::User
                    };
                    // Register the LAYOUT under this module's runtime key (bare unless a genuine
                    // cross-module clash disambiguated it), so a value of this type — whose `Ty` also
                    // carries the key — resolves its fields/methods here and across the module
                    // boundary. `struct_names` (bare-visibility) stays bare; only the layout is keyed.
                    let key = self.bare_key(name);
                    self.note_field_widths(&key, &fields);
                    let rtps = self.resolve_bounds(type_params, s.span);
                    self.structs.insert(
                        key,
                        Rc::new(StructInfo {
                            // TICKET-027 + TICKET-202: each stored bound is keyed and its args
                            // resolved in the declaring scope.
                            type_params: rtps,
                            fields,
                            methods,
                            overloads,
                            origin,
                            // Decl docstring is attached later in `capture_sig` (from `name_docs`),
                            // only for the module's exported sig; the in-checker layout doesn't need it.
                            doc: None,
                            defaulted_fields,
                            field_slots: Some(field_slots),
                            listed,
                            module_idx: self.graph_module_idx,
                            private_methods: Default::default(),
                        }),
                    );
                }
                StmtKind::Enum {
                    name,
                    name_span,
                    type_params,
                    protocols,
                    variants,
                    methods,
                    ..
                } => {
                    self.note_decl_span(*name_span);
                    for v in variants {
                        self.note_decl_span(v.name_span);
                    }
                    for m in methods {
                        self.note_decl_span(m.name_span);
                    }
                    // The LAYOUT tables (`enums`/`variants`/`enum_type_params`) are keyed by this
                    // module's runtime key (bare unless disambiguated), so a value's `Ty::Enum(key)`
                    // resolves its variants here and across module boundaries. `enum_names`/
                    // `variant_owners` (bare-visibility + qualify-hint) stay bare.
                    let key = self.bare_key(name);
                    // The enum's type parameters are in scope across its variant payloads (so a
                    // `Node(T, Tree[T])` resolves `T`). Validate each bound names a known protocol.
                    let saved = self.declare_type_params(type_params, s.span);
                    let listed = self.resolve_listed(protocols, name);
                    self.enum_listed.insert(key.clone(), listed.clone());
                    // `Self` names this concrete enum in a payload and in a method sig alike
                    // (parameterized by its own type params — the enum tables aren't inserted yet,
                    // so build the self-ty directly from the in-scope `type_params`, matching
                    // `enum_self_ty`'s shape). Installed across the payloads too: a recursive
                    // `Cons(T, Self)` is the same `Self` a method returns.
                    let self_ty = Ty::Enum(
                        key.clone(),
                        type_params
                            .iter()
                            .map(|tp| Ty::Param(tp.name.clone()))
                            .collect(),
                    );
                    let saved_self = self.current_self_ty.replace(self_ty.clone());
                    let mut names = Vec::new();
                    for v in variants {
                        // Variants are scoped under their enum, so two *different* enums may share a
                        // variant name. A repeat *within the same* enum is still a collision.
                        if self.variants.contains_key(&(key.clone(), v.name.clone())) {
                            self.error(
                                v.name_span,
                                format!("variant '{}' is already defined in enum '{name}'", v.name),
                            );
                        }
                        names.push(v.name.clone());
                        let payload = v
                            .payload
                            .iter()
                            .map(|t| self.resolve_type(t, s.span))
                            .collect();
                        self.variants.insert(
                            (key.clone(), v.name.clone()),
                            VariantInfo {
                                enum_name: key.clone(),
                                payload,
                            },
                        );
                        self.variant_owners
                            .entry(v.name.clone())
                            .or_default()
                            .push(name.clone());
                    }
                    // Methods see the enum's type parameters in scope (like the struct path), so a
                    // generic `fn get(self) -> T` resolves `T`. Name-keyed exactly like struct methods.
                    // A repeated method name silently last-wins (the HashMap collapses it) — reject,
                    // except a repeat a protocol slot keys (static `from`s).
                    let slots = self.report_dup_methods(methods, &listed);
                    // `Self` in a method sig/build resolves to the same `self_ty` installed above.
                    let sigs: Vec<(String, FnSig)> = (0..methods.len())
                        .map(|i| {
                            let sig = self.method_sig_at(methods, i, &self_ty);
                            (methods[i].name.clone(), sig)
                        })
                        .collect();
                    let overloads = super::from_overload::overload_sets(slots, &sigs);
                    self.record_overload_names(methods, &overloads);
                    let method_sigs: HashMap<String, FnSig> = sigs.into_iter().collect();
                    self.current_self_ty = saved_self;
                    // Variant names and STATIC-method names must be DISJOINT: `Enum.name` always
                    // resolves the variant first (see `infer_call`), so a static method named after a
                    // variant could never be reached — a collision is an error, not a silent shadow.
                    for m in methods {
                        if names.contains(&m.name) {
                            self.error(
                                s.span,
                                format!("'{}' is already a variant of enum '{name}'", m.name),
                            );
                        }
                    }
                    self.exit_type_params(saved);
                    self.enums.insert(key.clone(), names);
                    // TICKET-027 + TICKET-202: keyed bounds, args resolved in the declaring scope.
                    let rtps = self.resolve_bounds(type_params, s.span);
                    self.enum_type_params.insert(key.clone(), rtps);
                    self.enum_methods.insert(key.clone(), Rc::new(method_sigs));
                    self.enum_overloads.insert(key, overloads);
                }
                StmtKind::Extern { fns, .. } => {
                    // Dynamic C-ABI FFI (`dlopen`/libffi) is unix-only — `int` marshals as C `long`,
                    // which is 64-bit on every supported (LP64) unix target. On a non-unix target
                    // (e.g. LLP64 Windows, where C `long` is 32-bit) `extern` is unavailable; reject
                    // it here so the `MakeCffi`/`dlopen` + `as c_long` truncation path is statically
                    // unreachable off-unix.
                    #[cfg(not(unix))]
                    for ef in fns {
                        self.error(
                            ef.span,
                            format!(
                                "extern FFI is only supported on unix targets ('{}')",
                                ef.name
                            ),
                        );
                    }
                    // Each extern C fn becomes a plain module-global signature, hoisted exactly like
                    // a top-level `fn` so calls type-check through the normal `infer_named_call` path.
                    // v1 marshals scalars only — every resolved param + return type must be
                    // C-marshallable (int/float/bool/str, or void return).
                    #[cfg(unix)]
                    for ef in fns {
                        // An extern fn named after a builtin shadows it, as a `fn` does; a second
                        // declaration of the name is reported by `GlobalBinding::clashes`.
                        // `owned_str` is a return-only extern marshalling form — license its
                        // `resolve_type` arm only while resolving THIS signature's params + return
                        // (and the harvested C signature below), then reset so a bare non-extern use
                        // is rejected.
                        self.in_extern_sig = true;
                        self.receiver_or_report(&ef.params, None, ef.span);
                        let params: Vec<Ty> = ef
                            .params
                            .iter()
                            .map(|p| match &p.ty {
                                Some(t) => {
                                    // RETURN-ONLY surface forms (`owned_str`, `str?`/`owned_str?`)
                                    // must be rejected as PARAMS on the SURFACE Type, before
                                    // `resolve_type` collapses `owned_str` to a plain `Str` (which
                                    // would otherwise sail past `assert_marshallable`).
                                    if self.is_return_only_extern_type(t) {
                                        self.error(
                                            ef.span,
                                            format!(
                                                "type '{}' is not C-marshallable in extern fn '{}' \
                                                 (owned_str / str? are return-only)",
                                                describe_extern_type(t),
                                                ef.name
                                            ),
                                        );
                                    }
                                    let ty = self.resolve_type_at(t, ef.span, TypePos::CParam);
                                    // A parameter must be a real C scalar — `nil` (void) is a
                                    // return-only sentinel and would panic the backend's `ctype_of`.
                                    // Deferred to the post-loop sweep (a by-value struct param may be
                                    // declared after this extern block).
                                    self.conformance_obligation(Obligation::ExternMarshal {
                                        ty: ty.clone(),
                                        name: ef.name.clone(),
                                        span: ef.span,
                                        allow_void: false,
                                    });
                                    ty
                                }
                                None => {
                                    self.error(
                                        ef.span,
                                        format!(
                                            "extern parameter '{}' needs a type annotation",
                                            p.name
                                        ),
                                    );
                                    Ty::Unknown
                                }
                            })
                            .collect();
                        let ret = match &ef.ret {
                            Some(t) => {
                                let ty = self.resolve_type_at(t, ef.span, TypePos::CRet);
                                // The return slot may be `nil` (void) in addition to the C scalars.
                                // Deferred to the post-loop sweep (a by-value struct return may be
                                // declared after this extern block).
                                self.conformance_obligation(Obligation::ExternMarshal {
                                    ty: ty.clone(),
                                    name: ef.name.clone(),
                                    span: ef.span,
                                    allow_void: true,
                                });
                                ty
                            }
                            // A void extern returns nothing observable; model it as `Nil`.
                            None => Ty::Nil,
                        };
                        let mut sig = FnSig::plain(params, ret);
                        sig.c_variadic = ef.c_variadic;
                        self.functions.insert(ef.name.clone(), sig);
                        // ROOT FIX (fix4): harvest the FULLY-RESOLVED, width-bearing C signature for
                        // each extern fn, resolved here in THIS module's import/alias scope (the same
                        // scope `resolve_type` used to accept it). Both backends consume this instead
                        // of re-resolving alias names themselves — closing every spelling at once.
                        // Keyed by `(graph module index, fn name)`, the index both backends derive.
                        let cparams: Vec<Option<CType>> = ef
                            .params
                            .iter()
                            .map(|p| p.ty.as_ref().and_then(|t| self.resolve_ctype(t)))
                            .collect();
                        let cret = ef.ret.as_ref().and_then(|t| self.resolve_ctype(t));
                        self.extern_sigs.insert(
                            (self.graph_module_idx, ef.name.clone()),
                            ExternCSig {
                                params: cparams,
                                ret: cret,
                                c_variadic: ef.c_variadic,
                            },
                        );
                        self.in_extern_sig = false;
                    }
                }
                StmtKind::Native(decl) => {
                    // `native fn`/`native ctor` is PRELUDE/STD-ONLY (a user program can't bind a name to
                    // a nonexistent intrinsic — a footgun). Reject it in a non-stdlib module; register
                    // its signature into `native_prelude_sigs` (the single source of truth for the eight
                    // migrated universe builtins) in a stdlib module. The id, lowering and first-classness
                    // live in the `Builtin` table (`base/builtin.rs`, read by the backends, which have
                    // no graph); this only moves the FnSig into the `.chz` decl (drift-guarded).
                    if !self.current_module_is_stdlib {
                        self.error(
                            decl.span,
                            "native fn/ctor declarations are only allowed in standard-library modules"
                                .to_string(),
                        );
                    } else {
                        self.register_native_decl(decl);
                        // W7-8 — a HYBRID std module's bodied fn may CALL a `native fn` sibling
                        // (`std.fs`'s `exists` wrapper calls `_exists`). The graph path repopulates
                        // `functions` from the harvested `ModuleSig`, but the SINGLE-MODULE path
                        // (standalone `chezzi check <std file>`) only had `native_prelude_sigs`, which
                        // bare-name resolution does not consult — the call read `unknown name`.
                        // Register the sig as an ordinary module function so both paths agree.
                        // Skipped for a `native ctor` (not first-class), for a universe builtin (its
                        // dispatch is its `Builtin` id's, not a module function's).
                        if decl.kind == crate::ast::NativeKind::Fn
                            && crate::checker::prelude_fn(&decl.name).is_none()
                        {
                            let fsig = self.harvest_native_fn_sig(decl, false);
                            self.functions.insert(decl.name.clone(), fsig);
                        }
                    }
                }
                StmtKind::NativeStruct { span, .. } => {
                    // `native struct` is PRELUDE/STD-ONLY, the type-level analog of `native fn`/`native
                    // ctor` (a user program can't declare a native type whose layout the runtime doesn't
                    // know). Reject it in a non-stdlib module. In a stdlib module it is a no-op here: the
                    // ONLY native struct is regex.Match (in the file-backed `std/regex.chz`), whose
                    // SIGNATURE is harvested via `harvest_native_module` off the native-module arm — this
                    // hoist arm is reached only by non-native modules, so a native struct here is a user
                    // file → the guard always fires there.
                    if !self.current_module_is_stdlib {
                        self.error(
                            *span,
                            "native struct declarations are only allowed in standard-library modules"
                                .to_string(),
                        );
                    }
                }
                // `native enum` is PRELUDE/STD-ONLY: reject it in a non-stdlib module. In a stdlib
                // module this arm does nothing; the prelude's `Option` / `Result` decls ARE the
                // registered carrier enums, harvested by `harvest_native_enums` and put into the
                // enum tables of every module by `seed_carrier_enums`.
                StmtKind::NativeEnum { span, .. } if !self.current_module_is_stdlib => {
                    self.error(
                        *span,
                        "native enum declarations are only allowed in standard-library modules"
                            .to_string(),
                    );
                }
                // TICKET-218 — `native type` is STD-ONLY. In a std module its underlying type is
                // `int`/`float` (a C width) or absent (an opaque handle), and the declaring file sees
                // its own type (the single-module `chezzi check std/ffi.chz` path; the graph path
                // licenses it in `harvest_native_module`).
                StmtKind::NativeType {
                    name,
                    underlying,
                    span,
                    ..
                } => {
                    if !self.current_module_is_stdlib {
                        self.error(
                            *span,
                            "native type declarations are only allowed in standard-library modules"
                                .to_string(),
                        );
                    } else {
                        let scalar = match underlying {
                            None => true,
                            Some(Type::Named { name, .. }) => name == "int" || name == "float",
                            Some(_) => false,
                        };
                        if !scalar {
                            self.error(
                                *span,
                                "a native type's underlying type must be int or float".to_string(),
                            );
                        }
                        self.builtin_binds.insert(name.clone(), name.clone());
                    }
                }
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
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
                | StmtKind::NativeEnum { .. }
                | StmtKind::Assert { .. }
                | StmtKind::Expr(_) => {}
            }
        }
        // M24-2 — index the MEMBER names some declaration takes a witness for BEFORE either loop
        // below. It is the NECESSARY half of the member-forward charge (`witness_member_names`): a
        // `recv.m(x)` whose name is nowhere declared witness-taking is a builtin or a plain method
        // and can forward nothing. Reading the DECLARATION rather than the derived `witness_params`
        // is what makes it legal here — it needs no fixpoint of its own, so the free-fn loop can
        // consult it while method charges are still unfinished.
        for s in stmts {
            let methods = match &s.kind {
                StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. } => methods,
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
            for m in methods {
                if !self.static_bounded_type_params(m).is_empty() {
                    self.witness_member_names.insert(m.name.clone());
                }
            }
        }
        // M24 slice 2 — witness FORWARDING makes "does this fn need hidden witness params" depend on
        // its CALLEES' answers, and a fn is hoisted before them. Re-run the ONE derivation
        // (`witness_params_of`) over this module's free fns to a fixpoint, so the answer is
        // order-independent (`a` → `b` → `c` charges `a` even with `c` declared last, and mutual
        // recursion converges).
        //
        // A pass ADDS and REMOVES charges — it is NOT monotone, and the seed is not a lower bound.
        // `fn_sig` ran mid-hoist against tables that still lacked every declaration below the fn, so
        // it is wrong in both directions: a later-declared callee was not yet in `self.functions`
        // (under-charge), and a later-declared struct was not yet in `self.structs`, so
        // `Checker::concrete_ctor_head`'s shape lookup missed and a concrete-argument forward read as
        // a real one (over-charge). Pass 1 sees the complete tables and DROPS that over-charge —
        // measured: `fn a[T: Default](x: T) -> int: b(Later(1))` beside a witness-taking
        // `fn b[T: Default]`, with `struct Later` declared LAST, is accepted as a function value,
        // which happens only because the charge `fn_sig` installed is removed here.
        //
        // What makes it settle: from pass 1 on, every input `witness_params_of` reads EXCEPT the
        // witness sets is frozen (structs, protocols, imports, and each signature's params/ret), and
        // in the witness sets alone the derivation only grows — a callee that gains a charge can make
        // `call_forwards_a_witness` answer yes for its callers, never stop it — over a finite lattice
        // (each fn's charge ⊆ its own static-bounded type params). The `fn_decls.len()` bound is the
        // unconditional backstop, not the argument: were some future edit to break that one-way
        // property too, this loop would still EXIT — with the last pass's state, which need not be a
        // fixpoint — rather than spin.
        let fn_decls: Vec<&crate::ast::FnDecl> = stmts
            .iter()
            .filter_map(|s| match &s.kind {
                StmtKind::Fn(d) => Some(d),
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
                | StmtKind::Struct { .. }
                | StmtKind::Protocol { .. }
                | StmtKind::Enum { .. }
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
                | StmtKind::Expr(_) => None,
            })
            .collect();
        for _ in 0..fn_decls.len() {
            let mut changed = false;
            for d in &fn_decls {
                let names = self.witness_params_of(d);
                let w = match self.functions.get(&d.name) {
                    Some(sig) => self.witness_reqs(&names, &sig.type_params),
                    None => continue,
                };
                if let Some(sig) = self.functions.get_mut(&d.name)
                    && sig.witness_params != w
                {
                    sig.witness_params = w;
                    // `min_params` is DERIVED from the witness set, so it is re-derived with it. The
                    // seed `fn_sig` computed is mid-hoist, and this loop adds AND removes charges, so
                    // leaving it behind means the checker's accepted arity and the compiler's
                    // `Proto::min_arity` — which reads the FINAL set through the same
                    // `min_callable_params` — disagree by construction. That is the divergence the
                    // one-source-of-truth predicate exists to prevent.
                    sig.min_params =
                        crate::ast::min_callable_params(&d.params, !sig.witness_params.is_empty());
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        // M24 Task 5 — a MEMBER's own `[T]` can be witnessed too, and its forwarding charge reads the
        // free fns' answers, which the fixpoint above just finalized. ONE re-pass is enough (no second
        // fixpoint): a method is never a forwarding TARGET — it cannot be called by bare name — so no
        // member's answer depends on another member's.
        for s in stmts {
            let (methods, key) = match &s.kind {
                StmtKind::Struct { name, methods, .. } | StmtKind::Enum { name, methods, .. } => {
                    (methods, self.bare_key(name))
                }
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
            for m in methods {
                let names = self.witness_params_of(m);
                let is_struct = matches!(s.kind, StmtKind::Struct { .. });
                let tps = if is_struct {
                    self.structs.get(&key).and_then(|s| s.methods.get(&m.name))
                } else {
                    self.enum_methods.get(&key).and_then(|ms| ms.get(&m.name))
                }
                .map(|sig| sig.type_params.clone());
                let Some(tps) = tps else {
                    continue;
                };
                let w = self.witness_reqs(&names, &tps);
                let slot = if is_struct {
                    self.structs
                        .get_mut(&key)
                        .and_then(|s| Rc::make_mut(s).methods.get_mut(&m.name))
                } else {
                    self.enum_methods
                        .get_mut(&key)
                        .and_then(|ms| Rc::make_mut(ms).get_mut(&m.name))
                };
                if let Some(sig) = slot {
                    sig.witness_params = w;
                    // …and its derived arity floor with it (see the free-fn loop above).
                    sig.min_params =
                        crate::ast::min_callable_params(&m.params, !sig.witness_params.is_empty());
                }
            }
        }
        // Now every type of the module is inserted: discharge what the loop deferred, each in the
        // type-parameter scope it was asked in.
        let deferred = std::mem::replace(&mut self.deferred_obligations, outer_obligations);
        for (ob, scope) in deferred.unwrap_or_default() {
            let saved = std::mem::replace(&mut self.type_params, scope);
            self.discharge_obligation(ob);
            self.type_params = saved;
        }
        // Every method sig is final and every conformance question discharged: the member rule,
        // and each listed protocol is met.
        for s in stmts {
            self.check_default_members(s);
            self.check_listed_protocols(s);
        }
    }

    /// Whether a protocol-list entry names a protocol this module sees, with as many type
    /// arguments as it takes: the entries [`Self::resolve_listed`] keeps, in list order.
    fn listed_entry_ok(&self, entry: &ListedProtocol) -> bool {
        self.user_protocol_shape(&entry.bound.name)
            .is_some_and(|p| p.type_params.len() == entry.bound.args.len())
    }

    /// Resolve a struct's or enum's protocol list in the declaring scope (its type parameters in
    /// scope), reporting each entry that is not a protocol, is unknown, or has the wrong number of
    /// type arguments at the entry. The bad entries are dropped.
    fn resolve_listed(&mut self, protocols: &[ListedProtocol], owner: &str) -> Vec<TyBound> {
        let mut out = Vec::new();
        for entry in protocols {
            let b = &entry.bound;
            match self
                .user_protocol_shape(&b.name)
                .map(|p| p.type_params.len())
            {
                Some(arity) if arity == b.args.len() => out.push(self.resolve_bound(b, entry.span)),
                Some(arity) => {
                    let shown = crate::base::words::bare_display(&b.name).to_string();
                    let msg = match (arity, b.args.len()) {
                        (0, _) => format!(
                            "'{owner}' lists {shown} with type arguments, but {shown} takes none"
                        ),
                        (_, 0) => format!(
                            "'{owner}' lists {shown} with no type arguments, but {shown} takes \
                             {arity} (`{shown}[..]`)"
                        ),
                        (_, n) => format!(
                            "'{owner}' lists {shown} with {n} type argument(s), but {shown} takes \
                             {arity}"
                        ),
                    };
                    self.error(entry.span, msg);
                }
                None if !is_std_protocol(&b.name)
                    && (self.struct_names.contains(&b.name)
                        || self.enum_names.contains(&b.name)
                        || self.aliases.contains_key(&b.name)
                        || BuiltinType::from_name(&b.name).is_some()) =>
                {
                    self.error(
                        entry.span,
                        format!(
                            "'{}' is a type, not a protocol: '{owner}' can list only protocols",
                            b.name
                        ),
                    );
                }
                None => {
                    if self.private_qualified_name_error(&b.name, entry.span) {
                        continue;
                    }
                    let msg = self.unknown_protocol_msg(
                        &b.name,
                        &format!("in the protocol list of '{owner}'"),
                    );
                    self.error(entry.span, msg);
                }
            }
        }
        out
    }

    /// Editor hover: each listed protocol at its entry, as its existential type (`Shape`).
    pub(super) fn hover_record_listed(&mut self, protocols: &[ListedProtocol]) {
        for entry in protocols {
            if let Some(key) = self.user_protocol_key(&entry.bound.name)
                && self.protocol_shape(&key).is_some()
            {
                let ty = Ty::Protocol(key, Vec::new());
                self.hover_record_at(entry.span, &ty, HoverKind::Struct, None);
            }
        }
    }

    /// [`Self::resolve_listed`] for a std `native struct`, harvested once per checker: silent, since
    /// the std file's own check reports.
    pub(super) fn resolve_listed_silent(&mut self, protocols: &[ListedProtocol]) -> Vec<TyBound> {
        let mark = self.diag_mark();
        let mut out = Vec::new();
        for e in protocols {
            if self.listed_entry_ok(e) {
                out.push(self.resolve_bound(&e.bound, e.span));
            }
        }
        self.diag_rollback(mark);
        out
    }

    /// The declaration check of a protocol list (Rust: `impl P for T` must provide every item of
    /// `P`, and `T` must meet `P`'s supertraits): each listed protocol has its own methods written
    /// on the type with the protocol's signature, and the type satisfies each of its parents. A
    /// bundle (parents, no own method) cannot be listed. A miss is an error at the entry. A
    /// method's own `where` bound is a condition of the instantiation (`Box[T](Comparable)` with
    /// `compare .. where T: Comparable`), not a miss.
    fn check_listed_protocols(&mut self, s: &Stmt) {
        let (name, type_params, protocols, ty, is_struct) = match &s.kind {
            StmtKind::Struct {
                name,
                type_params,
                protocols,
                ..
            } => (
                name,
                type_params,
                protocols,
                self.struct_self_ty(name),
                true,
            ),
            StmtKind::Enum {
                name,
                type_params,
                protocols,
                ..
            } => (name, type_params, protocols, self.enum_self_ty(name), false),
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
            | StmtKind::Expr(_) => return,
        };
        let saved = self.enter_type_params(type_params);
        self.record_default_overrides(s, &self.bare_key(name), &ty);
        self.exit_type_params(saved);
        if protocols.is_empty() {
            return;
        }
        let key = self.bare_key(name);
        let (listed, mut methods) = if is_struct {
            let Some(info) = self.structs.get(&key) else {
                return;
            };
            (info.listed.clone(), HashMap::clone(&info.methods))
        } else {
            (
                self.enum_listed.get(&key).cloned().unwrap_or_default(),
                self.enum_methods
                    .get(&key)
                    .map(|m| HashMap::clone(m))
                    .unwrap_or_default(),
            )
        };
        // The compiler's default-inheritance source: the RESOLVED protocol keys this type lists,
        // keyed by its runtime identity. A from-imported or qualified protocol is already a key
        // here, so the backend never re-resolves a spelling.
        if !listed.is_empty() {
            self.listed_protocols
                .insert(key.clone(), listed.iter().map(|b| b.name.clone()).collect());
        }
        let entries: Vec<&ListedProtocol> = protocols
            .iter()
            .filter(|e| self.listed_entry_ok(e))
            .collect();
        // The owner's own list, for the supertrait rule below: a parent the type LISTS is met by the
        // declaration, not re-derived structurally (a conditional `eq` is the case that needs this).
        let owner_listed = listed.clone();
        // Rust's derive rule for a generic owner: `Box[X]` meets the listed protocol when `X`
        // does, so each type parameter carries the listed protocol while its parents are asked.
        let saved = self.enter_type_params(type_params);
        let mut seen: HashSet<(String, Vec<String>)> = HashSet::new();
        for (entry, top) in entries.into_iter().zip(listed) {
            let shown = crate::base::words::bare_display(&top.name).to_string();
            // Rust E0119: the same impl twice is an error at the repeated entry. Keyed by the
            // resolved protocol and its type arguments, so `From[int], From[str]` stays legal and a
            // module-qualified spelling of the same protocol is still the same protocol.
            let identity = (
                top.name.clone(),
                top.args.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
            );
            if !seen.insert(identity) {
                self.error(
                    entry.span,
                    format!(
                        "'{name}' lists {} twice; remove the repeated entry",
                        bound_text(&top)
                    ),
                );
                continue;
            }
            let Some(pinfo) = self.protocol_shape(&top.name).cloned() else {
                continue;
            };
            if pinfo.is_bundle() {
                let parts: Vec<String> = pinfo.embeds.iter().map(bound_text).collect();
                self.error(
                    entry.span,
                    format!(
                        "'{name}' lists {shown}, but {shown} is a bundle; list its parts: ({})",
                        parts.join(", ")
                    ),
                );
                continue;
            }
            // A field-wise derive: the std `Hashable`/`Comparable`, listed with no method of its
            // name, gets one built from the type's fields or payloads. The checker decides (every member
            // satisfies the protocol, and no custom `eq` disagrees); the compiler writes the body.
            let derive = match shown.as_str() {
                "Hashable" if pinfo.is_std => Some(DerivedMethod::Hash),
                "Comparable" if pinfo.is_std => Some(DerivedMethod::Compare),
                _ => None,
            };
            // `Eq` and `Stringable`, listed with no method of its name: the VM's own walk over the
            // members answers, so there is no body to write and no signature to install.
            if let Some(walked) = self.walked_protocol(&top.name, &methods) {
                self.check_walked_members(s, walked, &top);
                continue;
            }
            let written = derive.is_some_and(|m| methods.contains_key(m.name()));
            if let Some(method) = derive
                && !written
            {
                let mut ok = true;
                let parts = if is_struct { "fields" } else { "payloads" };
                if methods.contains_key("eq") {
                    let span = method_name_span(s, "eq").unwrap_or(entry.span);
                    self.error(
                        span,
                        format!(
                            "'{name}' lists {shown} but writes `eq`: a custom `eq` needs a custom \
                             `{}` — the derived one would disagree with it",
                            method.name()
                        ),
                    );
                    ok = false;
                }
                for (label, member, span) in self.derive_members(s) {
                    if let Err(why) = self.satisfies_args(&member, &top.name, &[]) {
                        self.error(
                            span,
                            format!(
                                "'{name}' lists {shown}, so it derives `{}` from its {parts}, but \
                                 {label} is not {shown}: {why}",
                                method.name()
                            ),
                        );
                        ok = false;
                    }
                }
                // Install the derived signature either way: the conformance loop below must not
                // report a second error for the method the derive owes. A generic owner whose
                // argument is still a rigid param is exactly the invalid case above, so build the
                // sig from the requirement directly (no `satisfies` gate).
                if let Some(req) = pinfo
                    .methods
                    .iter()
                    .find(|(n, _)| n == method.name())
                    .map(|(_, sig)| sig.clone())
                {
                    let mut map: HashMap<String, Ty> = pinfo
                        .type_params
                        .iter()
                        .cloned()
                        .zip(top.args.iter().cloned())
                        .collect();
                    map.insert("Self".to_string(), ty.clone());
                    let mut sig = subst_sig(&req, &map);
                    if let Some(recv) = sig.params.first_mut() {
                        *recv = ty.clone();
                    }
                    methods.insert(method.name().to_string(), sig.clone());
                    if is_struct {
                        if let Some(info) = self.structs.get_mut(&key) {
                            Rc::make_mut(info)
                                .methods
                                .insert(method.name().to_string(), sig);
                        }
                    } else {
                        let ms = self.enum_methods.entry(key.clone()).or_default();
                        Rc::make_mut(ms).insert(method.name().to_string(), sig);
                    }
                }
                if ok {
                    self.derived.entry(key.clone()).or_default().push(method);
                }
            }
            let pmap: HashMap<String, Ty> = pinfo
                .type_params
                .iter()
                .cloned()
                .zip(top.args.iter().cloned())
                .collect();
            // The protocol's own methods, each written with its signature.
            for (mname, req) in pinfo.methods.iter() {
                // A TARGET-KEYED requirement (`Into[T]`'s `into(self) -> T`) is met by the
                // overload whose return is the listed target (`Into[float]` -> the `into` that
                // returns `float`); `requirement_matches` is source-keyed, so it cannot pick it.
                if self.requirement_slot(&top.name, mname)
                    == Some(super::from_overload::OverloadSlot::Ret)
                {
                    let want_ret = subst(&req.ret, &pmap);
                    let ok = self
                        .nominal_overloads(&ty)
                        .and_then(|o| o.get(mname))
                        .is_some_and(|set| {
                            set.iter().any(|s| {
                                s.ret == want_ret
                                    || self.assignable(&want_ret, &s.ret)
                                    || self.assignable(&s.ret, &want_ret)
                            })
                        });
                    if ok {
                        continue;
                    }
                }
                let miss = match self
                    .requirement_matches(&ty, &top.name, &top.args, &pinfo, mname, &methods)
                {
                    Ok(()) | Err(super::proto::ReqMiss::Bound { .. }) => continue,
                    Err(
                        miss @ (super::proto::ReqMiss::Shape(_) | super::proto::ReqMiss::Names(_)),
                    ) => miss.text(),
                };
                let prefix = format!("type {ty} does not satisfy {shown} ");
                let why = miss.strip_prefix(&prefix).unwrap_or(&miss).to_string();
                let sig = requirement_text(mname, req, &pmap);
                self.error(
                    entry.span,
                    format!(
                        "'{name}' lists {shown} but does not satisfy it {why}: {shown} needs `{sig}`"
                    ),
                );
            }
            // The supertrait rule: each parent is met too (listing a protocol does not list its
            // parents).
            let carried = self.type_params.clone();
            for bounds in self.type_params.values_mut() {
                bounds.push(top.clone());
            }
            for e in &pinfo.embeds {
                let parent = TyBound {
                    name: e.name.clone(),
                    args: e.args.iter().map(|t| subst(t, &pmap)).collect(),
                };
                // A parent the owner lists is met by that entry (Task 1's list is the owner of
                // conformance here); asking the structural path again would reject a conditional
                // method the bound does not carry. Listing the CHILD does not count: the match is
                // exact, not `protocol_provides` (which would close over Greeter's own parents).
                if owner_listed
                    .iter()
                    .any(|b| b.name == parent.name && b.args == parent.args)
                {
                    continue;
                }
                // A parent that asks no method (`Hashable` brings `Eq`) is answered over the members,
                // as when it is listed. A derived `hash`/`compare` has checked each one already.
                if let Some(walked) = self.walked_protocol(&parent.name, &methods) {
                    if derive.is_none() || written {
                        self.check_walked_members(s, walked, &top);
                    }
                    continue;
                }
                if self
                    .satisfies_args(&ty, &parent.name, &parent.args)
                    .is_err()
                {
                    let p = bound_text(&parent);
                    self.error(
                        entry.span,
                        format!("'{name}' lists {shown}, which needs {p}: list ({p})"),
                    );
                }
            }
            self.type_params = carried;
        }
        self.exit_type_params(saved);
    }

    /// Which own methods of the declared type `ty` override a default of a protocol it lists, or of
    /// the `Eq` that a listed one brings: the one owner of what a default call through the protocol runs. A type has one
    /// answer per default, so an override has the default's signature for EVERY listing of the
    /// protocol (`P[int], P[str]`) and for every instantiation: a `where` bound that the type's own
    /// parameters do not already meet makes it an ordinary method (Rust E0276). One that differs in a
    /// parameter's name alone is an error, as for a requirement: a labelled call would bind by the
    /// protocol's names on one path and by the type's on the other.
    fn record_default_overrides(&mut self, s: &Stmt, key: &str, ty: &Ty) {
        let (listed, methods) = if matches!(ty, Ty::Enum(..)) {
            (
                self.enum_listed.get(key),
                self.enum_methods.get(key).map(Rc::as_ref),
            )
        } else {
            let info = self.structs.get(key);
            (info.map(|i| &i.listed), info.map(|i| &i.methods))
        };
        let Some(methods) = methods else {
            return;
        };
        // `Eq` through a listed `Hashable` or `Comparable`.
        let brought = self.lists_protocol(ty, "Eq").then(|| TyBound {
            name: "Eq".to_string(),
            args: Vec::new(),
        });
        let mut found: BTreeMap<(String, String), Result<bool, String>> = BTreeMap::new();
        for b in listed.into_iter().flatten().chain(&brought) {
            let Some(pinfo) = self.protocol_shape(&b.name) else {
                continue;
            };
            for d in pinfo.defaults.iter() {
                if methods.contains_key(&d.name) {
                    let hit = (self.protocol_key(&b.name), d.name.clone());
                    // A value whose `iter` hook fails its `where` is no `Iterator` at all
                    // ([`Self::user_nominal_satisfies`]), so for every `Iterator` the bound holds.
                    let bound_holds = pinfo.is_std && b.name == "Iterator";
                    let verdict = found.entry(hit).or_insert(Ok(true));
                    match self.requirement_matches(ty, &b.name, &b.args, pinfo, &d.name, methods) {
                        Ok(()) => {}
                        Err(super::proto::ReqMiss::Bound { .. }) if bound_holds => {}
                        Err(
                            super::proto::ReqMiss::Bound { .. } | super::proto::ReqMiss::Shape(_),
                        ) => *verdict = Ok(false),
                        Err(miss @ super::proto::ReqMiss::Names(_)) if *verdict != Ok(false) => {
                            *verdict = Err(miss.text());
                        }
                        Err(super::proto::ReqMiss::Names(_)) => {}
                    }
                }
            }
        }
        let mut overrides: Vec<(String, String)> = Vec::new();
        for (hit, verdict) in found {
            match verdict {
                Ok(true) => overrides.push(hit),
                Ok(false) => {}
                Err(why) => {
                    if let Some(span) = method_name_span(s, &hit.1) {
                        self.error(span, why);
                    }
                }
            }
        }
        if !overrides.is_empty() {
            self.default_overrides.insert(key.to_string(), overrides);
        }
    }

    /// `Eq` or `Stringable`, when `protocol` is that std protocol and `methods` has no method of it:
    /// the VM's walk over the members then answers `==` or `str`.
    fn walked_protocol(
        &self,
        protocol: &str,
        methods: &HashMap<String, FnSig>,
    ) -> Option<&'static str> {
        let pinfo = self.protocol_shape(protocol).filter(|p| p.is_std)?;
        let shown = crate::base::words::bare_display(protocol);
        let walked = ["Eq", "Stringable"].into_iter().find(|p| *p == shown)?;
        let written = pinfo.methods.iter().any(|(m, _)| methods.contains_key(m));
        (!written).then_some(walked)
    }

    /// Reports each member of `s` that does not satisfy `walked` (`Eq` or `Stringable`), which `s`
    /// has through its list entry `listed` with no method of its own. A type parameter is taken to
    /// satisfy `listed`: `Box[X]` has it when `X` does.
    fn check_walked_members(&mut self, s: &Stmt, walked: &str, listed: &TyBound) {
        let (StmtKind::Struct { name, .. } | StmtKind::Enum { name, .. }) = &s.kind else {
            return;
        };
        let carried = self.type_params.clone();
        for bounds in self.type_params.values_mut() {
            bounds.push(listed.clone());
        }
        let shown = crate::base::words::bare_display(&listed.name).to_string();
        let (what, parts) = (
            if walked == "Eq" {
                "`==` compares"
            } else {
                "`str` shows"
            },
            if matches!(s.kind, StmtKind::Struct { .. }) {
                "fields"
            } else {
                "payloads"
            },
        );
        self.checking_eq_listing = walked == "Eq";
        for (label, member, span) in self.derive_members(s) {
            if let Err(why) = self.satisfies_args(&member, walked, &[]) {
                self.error(
                    span,
                    format!(
                        "'{name}' lists {shown}, so {what} its {parts}, but {label} is not \
                         {walked}: {why}"
                    ),
                );
            }
        }
        self.checking_eq_listing = false;
        self.type_params = carried;
    }

    /// Every member a field-wise derive must check: each struct field, or each enum payload
    /// element, as (`label`, resolved type, source span). A bad member errors at its own line.
    fn derive_members(&self, s: &Stmt) -> Vec<(String, Ty, Span)> {
        match &s.kind {
            StmtKind::Struct { name, fields, .. } => {
                let key = self.bare_key(name);
                let Some(info) = self.structs.get(&key) else {
                    return Vec::new();
                };
                fields
                    .iter()
                    .zip(&info.fields)
                    .map(|(f, (_, ty))| (format!("field '{}'", f.name), ty.clone(), f.name_span))
                    .collect()
            }
            StmtKind::Enum { name, variants, .. } => {
                let key = self.bare_key(name);
                let mut out = Vec::new();
                for v in variants {
                    let Some(info) = self.variants.get(&(key.clone(), v.name.clone())) else {
                        continue;
                    };
                    for (i, ty) in info.payload.iter().enumerate() {
                        out.push((
                            format!("variant '{}' payload {i}", v.name),
                            ty.clone(),
                            v.name_span,
                        ));
                    }
                }
                out
            }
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
            | StmtKind::Expr(_) => Vec::new(),
        }
    }

    /// The member rule (Rust: a trait's provided method): a struct or enum that LISTS a protocol
    /// may declare a method named after one of that protocol's defaults. An own method of ANY
    /// signature — even one that differs from the default — is the type's method for the `d.m()`
    /// spelling; [`Self::record_default_overrides`] decides whether it also answers a call through
    /// the protocol. A FIELD of the name is not a method at all: a data field does not occupy the
    /// method-table slot, so `d.m` is the field and `d.m()` still reaches the default. Two listed
    /// protocols that default one name, with the type writing no method of it, is an ambiguity
    /// error here: there is no declaration to pick one.
    fn check_default_members(&mut self, s: &Stmt) {
        let (name, name_span, methods, ty) = match &s.kind {
            StmtKind::Struct {
                name,
                name_span,
                methods,
                ..
            } => (name, *name_span, methods, self.struct_self_ty(name)),
            StmtKind::Enum {
                name,
                name_span,
                methods,
                ..
            } => (name, *name_span, methods, self.enum_self_ty(name)),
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
            | StmtKind::Expr(_) => return,
        };
        let mut protocols: Vec<String> = self
            .protocols
            .iter()
            .filter(|(_, p)| !p.defaults.is_empty())
            .map(|(n, _)| n.clone())
            .collect();
        protocols.sort();
        // Defaults inherited by this declaration, by name: more than one protocol offering the
        // same name (and the type writing neither) is the ambiguity below. Each source carries its
        // RENDERED signature, so an ambiguity whose signatures differ gets the drop-a-protocol
        // advice instead of an override that cannot satisfy both.
        let mut inherited: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for protocol in protocols {
            // Gate on the declaration's list, not on `satisfies`: only a listing makes a type subject
            // to a protocol's member rule.
            if !self.lists_protocol(&ty, &protocol) {
                continue;
            }
            let pinfo = &self.protocols[&protocol];
            let defaults = pinfo.defaults.clone();
            let listed_args = self
                .protocol_args(&ty, &protocol)
                .into_iter()
                .next()
                .unwrap_or_default();
            let mut map: HashMap<String, Ty> =
                pinfo.type_params.iter().cloned().zip(listed_args).collect();
            map.insert("Self".to_string(), ty.clone());
            let shown = crate::base::words::bare_display(&protocol).to_string();
            for d in defaults.iter() {
                let dname = &d.name;
                let dsig = subst_sig(&d.sig, &map);
                let sig = {
                    let rest: Vec<String> = dsig
                        .params
                        .iter()
                        .skip(1)
                        .map(|p| format!(", {p}"))
                        .collect();
                    format!("fn {dname}(self{}){}", rest.concat(), dsig.ret.arrow())
                };
                // An own method of the name (any signature) is the `d.m()` answer; the default is
                // still inherited and reachable as `Protocol.m(d)`.
                if methods.iter().any(|m| m.name == *dname) {
                    continue;
                }
                inherited
                    .entry(dname.clone())
                    .or_default()
                    .push((shown.to_string(), sig.clone()));
            }
        }
        let mut ambiguous: Vec<(String, Vec<(String, String)>)> = inherited
            .into_iter()
            .filter(|(_, sources)| sources.len() > 1)
            .collect();
        ambiguous.sort();
        for (dname, mut sources) in ambiguous {
            sources.sort();
            sources.dedup();
            let names: Vec<&str> = sources.iter().map(|(n, _)| n.as_str()).collect();
            let mut shapes: Vec<&str> = sources.iter().map(|(_, s)| s.as_str()).collect();
            shapes.sort();
            shapes.dedup();
            if shapes.len() > 1 {
                // No single override can satisfy two different signatures; writing one leaves the
                // other protocol's default still conflicting. Only dropping a list entry can.
                self.error(
                    name_span,
                    format!(
                        "'{name}' inherits '{dname}' from {} with different signatures ({}): no \
                         single `fn {dname}` can override both — drop one protocol from the list",
                        names.join(" and "),
                        shapes.join(", ")
                    ),
                );
            } else {
                self.error(
                    name_span,
                    format!(
                        "'{name}' inherits '{dname}' from both {}: two listed protocols default it, \
                         and '{name}' writes neither — write `fn {dname}` to choose one",
                        names.join(" and ")
                    ),
                );
            }
        }
    }

    /// Register one `native fn`/`native ctor` decl's signature into [`Checker::native_prelude_sigs`]
    /// (the single source of truth for the eight migrated universe builtins), from the `hoist` pass
    /// of the prelude module. Applies the
    /// native-decl dynamic convention: an UNANNOTATED param → `Ty::Unknown`; no `-> ret` → `Ty::Unknown`
    /// return (native/never, how `panic` is spelled).
    pub(super) fn register_native_decl(&mut self, decl: &NativeDecl) {
        let sig = self.harvest_native_fn_sig(decl, false);
        self.native_prelude_sigs.insert(decl.name.clone(), sig);
    }

    /// Is this surface extern `Type` a RETURN-ONLY marshalling form (`owned_str`, `str?`, or
    /// `owned_str?`)? Checked on the SURFACE `Type` (pre-`resolve_type`) because `owned_str` collapses
    /// to a plain `Str` once resolved, losing its return-only-ness. (A plain `str?` param is also
    /// caught by `assert_marshallable`, but this gives it a clearer "return-only" message.)
    ///
    /// The answer is the C type `resolve_ctype` gives, so it reads the arm table (TICKET-281): a local
    /// or imported alias, a qualified `ffi.owned_str` and a user type that shadows `str` all get the
    /// answer the backends' `ctype_of` gets. A cyclic alias stops at `resolve_ctype`'s depth cap.
    pub(super) fn is_return_only_extern_type(&self, t: &Type) -> bool {
        matches!(
            self.resolve_ctype(t),
            Some(CType::OwnedStr | CType::OptStr | CType::OptOwnedStr)
        )
    }

    /// v1 C-ABI marshallability: an extern fn's param/return types must be C-scalar — `int`, `float`,
    /// `bool`, or `str` (`char*`). `Nil` (void) is accepted ONLY for the return slot (`allow_void`),
    /// never for a parameter: a `nil` param has no `CType` lowering and would panic the backend's
    /// `ctype_of`, while a void-returning extern's `Nil` value would otherwise satisfy it. Everything
    /// else (list/map/set/tuple/struct/enum/func/option/result/protocol/channel/…) is rejected with a
    /// single uniform error. Called on the **resolved** `Ty` (after `resolve_type`), so a transparent
    /// alias to a scalar is accepted. `Unknown` is already-errored and silently allowed (no cascade).
    ///
    /// RETURN-ONLY (`allow_void`) additionally accepts `Option[str]` (surface `str?`): the nullable
    /// opt-in where a NULL `char*` lowers to `None` instead of faulting. (`owned_str` resolves to a
    /// plain `Str` and so needs no special case here — its return-only-ness is guarded on the surface
    /// `Type` in the extern param loop, before `resolve_type` collapses it.)
    pub(super) fn assert_marshallable(
        &mut self,
        ty: &Ty,
        fn_name: &str,
        span: Span,
        allow_void: bool,
    ) {
        let scalar = matches!(
            ty.scalar(),
            Ty::Int | Ty::Float | Ty::Bool | Ty::Str | Ty::Ptr | Ty::Unknown
        );
        let ok = scalar
            || (allow_void
                && (matches!(ty, Ty::Nil)
                    || matches!(ty, Ty::Option(inner) if matches!(**inner, Ty::Str))));
        if ok {
            return;
        }
        // A sync callback (callbacks #4): a function-typed PARAM whose every param is a C scalar
        // (`int`/`float`/`bool`/`ptr`; widths resolve to those) or a borrowed `str` (`const char*`
        // copied into an owned Chezzi str for the call). PARAM-ONLY — a function-typed RETURN
        // (`allow_void`) is rejected (no C marshalling for a returned function pointer in v1).
        // A non-scalar part (struct/nested callback) or a `str` RETURN falls through to the uniform
        // error below, which names the offending function type.
        //
        // The callback's own RETURN slot additionally accepts `nil` (void) — mirroring the top-level
        // `allow_void` split above, but scoped to the return only: a `nil` callback PARAM has no
        // `CType` lowering and would panic the backend's `ctype_of`, so it stays rejected.
        // A variadic fn type (`fn(...int)`, a C `...`) has no C callback shape, so it falls through too.
        if let Ty::Func {
            params,
            ret,
            variadic: crate::ast::Variadic::No,
            ..
        } = ty
            && !allow_void
        {
            let param_ok = |t: &Ty| {
                matches!(
                    t.scalar(),
                    Ty::Int | Ty::Float | Ty::Bool | Ty::Ptr | Ty::Str | Ty::Unknown
                )
            };
            let ret_ok = |t: &Ty| {
                matches!(
                    t.scalar(),
                    Ty::Int | Ty::Float | Ty::Bool | Ty::Ptr | Ty::Unknown
                )
            };
            if params.iter().all(param_ok) && (ret_ok(ret) || matches!(**ret, Ty::Nil)) {
                return;
            }
        }
        // A struct BY VALUE: every field must be a C scalar or a C-marshallable struct, recursively
        // (no str/owned_str). Generic structs (non-empty type args) have no fixed C layout — reject
        // them. `visited` rejects a struct cycling back through its own fields. The built-in
        // cursor `Iterator[E]` always has its element argument, so `args.is_empty()` excludes it.
        if let Ty::Struct(name, args) = ty
            && args.is_empty()
            && self.structs.contains_key(name)
        {
            let mut visited = std::collections::HashSet::new();
            // The recursion emits field-level errors itself; either way return (no generic error).
            self.struct_fields_marshallable(name, fn_name, span, &mut visited);
            return;
        }
        self.error(
            span,
            format!(
                "type '{ty}' is not C-marshallable in extern fn '{fn_name}' \
                 (v1 supports only int, float, bool, str, ptr, and a struct of those)"
            ),
        );
    }

    /// Whether struct `name` is C-marshallable by value — the one recursive rule: every field is a C
    /// scalar or itself a C-marshallable (non-generic) struct, to any depth. On any other field
    /// (str/owned_str, a generic `Ty::Param`, a list/map/…) emits a clear error naming the struct AND
    /// the offending field, and returns `false`. A ZERO-field struct is rejected outright (libffi
    /// cannot build a CIF for an empty aggregate — it panics). `visited` is the current struct path:
    /// a struct reached again through its own fields is recursively defined and rejected.
    pub(super) fn struct_fields_marshallable(
        &mut self,
        name: &str,
        fn_name: &str,
        span: Span,
        visited: &mut std::collections::HashSet<String>,
    ) -> bool {
        if !visited.insert(name.to_string()) {
            self.error(
                span,
                format!(
                    "struct '{}' is recursively defined and cannot be C-marshallable in extern \
                     fn '{fn_name}'",
                    crate::base::words::bare_display(name)
                ),
            );
            return false;
        }
        // Clone the field list to drop the immutable borrow on `self` before emitting errors.
        let fields = match self.structs.get(name) {
            Some(info) => info.fields.clone(),
            None => return false,
        };
        // A ZERO-field struct has no C counterpart — C has no empty struct (GCC/Clang give it size 1
        // as an extension) and libffi's `prep_cif` errors `Typedef` on an empty element list, which
        // libffi-rs `unwrap`s into a Rust PANIC (unrecoverable — `recover` can't catch it). Reject it
        // here, alongside the other marshalling rejects, so the panic path is statically unreachable.
        if fields.is_empty() {
            self.error(
                span,
                format!(
                    "struct '{}' has no fields and cannot be C-marshallable (an extern struct \
                     requires at least one C-marshallable field) in extern fn '{fn_name}'",
                    crate::base::words::bare_display(name)
                ),
            );
            visited.remove(name);
            return false;
        }
        let mut all_ok = true;
        for (fname, fty) in &fields {
            // A nested non-generic struct recurses with the same `visited` path, so it reports its
            // own offending field, or the recursion if it cycles back (no by-value C layout exists).
            if let Ty::Struct(inner, args) = fty
                && args.is_empty()
                && self.structs.contains_key(inner)
            {
                all_ok &= self.struct_fields_marshallable(inner, fn_name, span, visited);
                continue;
            }
            // Otherwise only true C *scalars* are valid struct fields (NOT `Str`: whether C may hold
            // a `char*` into Chezzi memory is an ownership question, out of scope).
            let ok = matches!(
                fty.scalar(),
                Ty::Int | Ty::Float | Ty::Bool | Ty::Ptr | Ty::Unknown
            );
            if !ok {
                all_ok = false;
                self.error(
                    span,
                    format!(
                        "struct '{}' field '{fname}' of type '{fty}' is not C-marshallable \
                         (extern struct fields must be C scalars or C-marshallable structs; str \
                         fields are not supported) in extern fn '{fn_name}'",
                        crate::base::words::bare_display(name)
                    ),
                );
            }
        }
        visited.remove(name);
        all_ok
    }
}

/// A protocol requirement as the user writes it, its protocol's type arguments substituted:
/// `fn str(self) -> str`, `fn from(x: int) -> Self`.
fn requirement_text(mname: &str, req: &FnSig, pmap: &HashMap<String, Ty>) -> String {
    let params: Vec<String> = req
        .params
        .iter()
        .enumerate()
        .map(|(i, t)| {
            if i == 0 && !req.is_static {
                return crate::ast::SELF.to_string();
            }
            let t = subst(t, pmap);
            match req.labels.get(i).cloned().flatten() {
                Some(label) => format!("{label}: {t}"),
                None => t.to_string(),
            }
        })
        .collect();
    format!(
        "fn {mname}({}){}",
        params.join(", "),
        subst(&req.ret, pmap).arrow()
    )
}

/// A protocol reference as written: `Index[K, V]`, `Add`.
pub(super) fn bound_text(b: &TyBound) -> String {
    super::satisfies::applied_text(&b.name, &b.args)
}

/// The source span of a struct/enum method's NAME token, for a diagnostic about that method.
fn method_name_span(s: &Stmt, name: &str) -> Option<Span> {
    let methods = match &s.kind {
        StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. } => methods,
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
        | StmtKind::Expr(_) => return None,
    };
    methods.iter().find(|m| m.name == name).map(|m| m.name_span)
}

impl Checker {
    /// Record a declaration's name token for the references probe (find-references / rename). Off
    /// probe a branch; a declaration that starts at a synthesized position (`line == 0`) is never a
    /// target, because no cursor can sit there.
    pub(super) fn note_decl_span(&mut self, span: Span) {
        if self.refs_probe && span.line != 0 {
            self.decl_spans
                .insert((span.source_file(), span.line, span.col));
        }
    }
}
