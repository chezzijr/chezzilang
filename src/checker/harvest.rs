//! Checker: seeding the stdlib structs and harvesting native modules, enums and protocol shapes.
//! Split out of `src/checker/setup.rs`. `super::*` is the parent module.

use super::setup::variant_import_binds;
use super::setup::{TypeHead, TypeHeadKind};
use super::sig::TypePos;
use super::*;

impl Checker {
    /// Re-seed every harvested native struct ([`Checker::native_struct_seeds`]: `Match`'s layout,
    /// `Socket`'s method table, …) and the prelude containers' method tables into `self.structs`,
    /// then the carrier enums. Only the LAYOUT/METHOD table is seeded (so `regex.find(...).text`
    /// resolves with no import, keyed by the name the native return's `Ty::Struct("Match", ...)`
    /// carries); the BARE TYPE NAME (`m: Match` / `Match(...)`) is licensed ONLY by importing the
    /// owning module, whose `struct_defs` flow into `struct_names`/`bare_types` on import. So a user
    /// `struct Response` (with no `import std.request`) is their OWN type: the `Builtin`-origin seed
    /// is overwritten (see the already-defined gate in the hoist pass).
    pub(super) fn seed_stdlib_structs(&mut self) {
        for (name, info) in &self.native_struct_seeds {
            self.structs.insert(name.clone(), info.clone());
        }
        // Phase 5a-containers — re-seed the always-linked prelude's `List`/`Map`/`Set` METHOD tables
        // (harvested from `std/prelude.chz`) under their bare names so `xs.push(...)`/`m.get(...)`/
        // `s.insert(...)` resolve via the normal method path (the `Ty::List`/`Ty::Map`/`Ty::Set` method arms
        // look the table up here, substituting the value's element/key/value type for the sig's
        // `Ty::Param`). Like `Socket`/`Shared` above — and UNLIKE `Ref` — NO `struct_names`/`bare_types`
        // licensing is added: the three resolve to the RESERVED `Ty::List`/`Ty::Map`/`Ty::Set` via
        // `resolve_type`'s reserved arms (universe types — always in scope). The `Builtin` origin means
        // `unique_member_owner`'s owner scan skips them (no mis-pin). The method table is reached only
        // from a value whose `Ty` is already a container, and the literal/ctor stay compiler-wired.
        for (name, info) in &self.container_seeds {
            self.structs.insert(name.clone(), info.clone());
        }
        self.seed_carrier_enums();
    }

    /// Phase 4b — harvest a native std module's whole SIGNATURE from its parsed in-module
    /// `native struct` / `native fn` decls into its [`ModuleSig`]. Every native module goes through
    /// here (the resolver loads its real `std/<M>.chz` while keeping the `native` marker); its runtime
    /// member VALUES come from the native registry (`native_members`) — this supplies only the
    /// checker sig.
    ///
    /// Two passes so a `native fn`'s return type can reference the module's own `native struct` (regex's
    /// `find -> Result[Option[Match]]`): pass 1 harvests every `native struct` (into `sig.struct_defs`/
    /// `sig.types`, origin FORCED [`StructOrigin::Builtin`]) and TRANSIENTLY inserts each name into
    /// `self.struct_names` (so pass 2's `resolve_type` sees the bare type) AND transiently installs THIS
    /// module's harvested layout into `self.structs` (save+restore). The native branch's entry `begin_module` cleared `self.structs` and re-seeded the
    /// stdlib structs; the transient install puts THIS module's harvested layout in place of the seeded
    /// one. Without it, pass 2's
    /// `resolve_type` would key off that generic arity and spuriously reject with `type 'Match' expects 1
    /// type argument(s), got 0`. With it, the name resolves against its own (nparams-0) shape — byte-
    /// identical to the old hand-built `Ty::Struct("Match", vec![])` and immune to sibling-module /
    /// graph-traversal-order state. Pass 2 harvests every `native fn` sig via the native-decl dynamic
    /// convention (unannotated param → `Ty::Unknown`; no `-> ret` → `Ty::Unknown`). The transient
    /// `struct_names` inserts and `self.structs` overwrites are then REVERTED so IMPORT-GATING is
    /// preserved (a bare unimported `m: Match` still errors) and this arm leaves NO residue.
    /// Export a protocol's shape from its module: the name joins `sig.types` and the shape joins
    /// `sig.protocol_defs`. A file module and a native module both export through here.
    pub(super) fn export_protocol(
        sig: &mut ModuleSig,
        name: &str,
        info: ProtocolInfo,
        doc: Option<String>,
    ) {
        sig.types.insert(name.to_string());
        sig.protocol_defs
            .insert(name.to_string(), ProtocolSigInfo { info, doc });
    }

    pub(super) fn harvest_native_module(&mut self, ast: &crate::ast::Module, sig: &mut ModuleSig) {
        // PASS 1 — native structs.
        let mut transient: Vec<String> = Vec::new();
        // Saved `self.structs` / `self.bare_types` entries so PASS 1's transient overwrites leave NO
        // residue.
        let mut saved_structs: Vec<(String, Option<StructInfo>)> = Vec::new();
        let mut saved_bare: Vec<(String, Option<String>)> = Vec::new();
        for s in &ast.stmts {
            if let StmtKind::NativeStruct {
                name,
                type_params,
                protocols,
                fields,
                span,
                ..
            } = &s.kind
            {
                let saved = self.enter_type_params(type_params);
                let listed = self.resolve_listed_silent(protocols);
                let harvested_fields: Vec<(String, Ty)> = fields
                    .iter()
                    .map(|f| {
                        (
                            f.name.clone(),
                            self.resolve_type_at(&f.ty, *span, TypePos::Field),
                        )
                    })
                    .collect();
                self.exit_type_params(saved);
                self.note_field_widths(name, &harvested_fields);
                let info = StructInfo {
                    type_params: self.resolve_bounds(type_params, *span),
                    fields: harvested_fields,
                    // Methods are harvested in PASS 1b below (after every native struct name is
                    // transiently visible so a method return type can reference a sibling native
                    // struct, e.g. `Listener.accept -> Result[Socket]`).
                    methods: HashMap::new(),
                    overloads: Default::default(),
                    origin: StructOrigin::Builtin,
                    doc: None,
                    defaulted_fields: Vec::new(),
                    field_slots: None,
                    listed,
                    module_idx: self.graph_module_idx,
                    private_methods: Default::default(),
                };
                sig.struct_defs.insert(name.clone(), info.clone());
                sig.types.insert(name.clone());
                // The native branch's entry `begin_module` cleared `self.structs` and re-seeded the stdlib
                // structs; the transient install puts THIS module's harvested layout in place of the
                // seeded one. PASS 2 below resolves this type's own name in the fns' return types
                // (`find -> Result[Option[Match]]`) via `resolve_type`,
                // whose struct arm keys on the layout's `type_params.len()` — so it would spuriously
                // reject with `type 'Match' expects 1 type argument(s), got 0`. Transiently install THIS
                // module's native layout under the BARE name AND point `bare_types[name]` at the bare
                // name, so PASS 2's `resolve_type` (which looks the layout up via `bare_key`) resolves
                // the name against its own (nparams-0) shape — immune to sibling-module / graph-order
                // state. Both are restored after PASS 2 (this arm mutates no committed table — the sig
                // is the source of truth). A sibling `struct Match[T]` disambiguates to a module-keyed
                // `bare_types` entry, so the bare-name override is load-bearing, not just the layout.
                saved_structs.push((name.clone(), self.structs.insert(name.clone(), info)));
                saved_bare.push((
                    name.clone(),
                    self.bare_types.insert(name.clone(), name.clone()),
                ));
                // Make the native type's bare name resolvable while harvesting the fn sigs below (so a
                // return type like `Result[Option[Match]]` resolves). Removed after pass 2.
                if self.struct_names.insert(name.clone()) {
                    transient.push(name.clone());
                }
            }
        }
        // PASS 1d — plain `struct` exports (TICKET-289; std.concurrency's `Task[T]`). A file-backed
        // native module may declare an ordinary struct with Chezzi methods beside its native ones.
        // It joins `sig.struct_defs` and `sig.types`, so `import Task from std.concurrency`
        // validates. The same transient installs as PASS 1 make its name resolvable in the native
        // structs' method sigs; PASS 3 below undoes them.
        let plain: Vec<crate::ast::Stmt> = ast
            .stmts
            .iter()
            .filter(|s| matches!(&s.kind, StmtKind::Struct { .. }))
            .cloned()
            .collect();
        let plain_names: Vec<String> = plain
            .iter()
            .filter_map(|s| {
                if let StmtKind::Struct { name, .. } = &s.kind {
                    Some(name.clone())
                } else {
                    None
                }
            })
            .collect();
        for name in &plain_names {
            saved_structs.push((name.clone(), self.structs.get(name).cloned()));
            saved_bare.push((
                name.clone(),
                self.bare_types.insert(name.clone(), name.clone()),
            ));
            if self.struct_names.insert(name.clone()) {
                transient.push(name.clone());
            }
        }
        self.hoist(&plain);
        for name in &plain_names {
            if let Some(info) = self.structs.get(name) {
                sig.struct_defs.insert(name.clone(), info.clone());
                sig.types.insert(name.clone());
            }
        }
        // PASS 1a — `native type` exports (TICKET-218; std.ffi's `ptr` and C widths). Each declared
        // name joins `sig.types`, so `import int32 from std.ffi` validates. The file's own sigs
        // (`native fn null() -> ptr`) resolve the name through the module's own builtin binds.
        for s in &ast.stmts {
            if let StmtKind::NativeType { name, .. } = &s.kind {
                sig.types.insert(name.clone());
            }
        }
        // PASS 1c — protocol exports (TICKET-250; std.concurrency's `StructuralEq`). A std protocol's
        // shape is already seeded from its declaration (`seed_std_protocols`), so the sig takes a
        // copy of that shape.
        for s in &ast.stmts {
            if let StmtKind::Protocol { name, .. } = &s.kind
                && let Some(info) = self.protocols.get(name).cloned()
            {
                Self::export_protocol(sig, name, info, None);
            }
        }
        // PASS 1b — native METHODS (phase 4c; self added 4c-followup). A `native fn` inside a `native
        // struct` body is an INSTANCE method when it declares a leading bare `self`, else a static one;
        // `harvest_native_method_sig` STRIPS that `self` so the harvested method-table sig is
        // byte-identical to the pre-`self` spelling, checked via the NORMAL method-resolution path
        // (retiring the bespoke `socket_method_sig`/`listener_method_sig` arms). Runs
        // after PASS 1 so every native struct name is transiently visible (a method return type can
        // reference a sibling native struct — `Listener.accept -> Result[Socket]`). For a generic native
        // struct the type params are in scope while resolving its method sigs.
        for s in &ast.stmts {
            if let StmtKind::NativeStruct {
                name,
                type_params,
                methods,
                bodied_methods,
                ..
            } = &s.kind
                && (!methods.is_empty() || !bodied_methods.is_empty())
            {
                let saved = self.enter_type_params(type_params);
                let mut table: HashMap<String, FnSig> = methods
                    .iter()
                    .map(|m| (m.name.clone(), self.harvest_native_method_sig(m)))
                    .collect();
                // Phase 4c-followup — a BODIED method (`fn lines(self) -> …: <body>`) is checked via
                // the same method-resolution path as a bodyless `native fn`, so its sig must land in the
                // SAME table with the SAME shape (leading `self` stripped). `fn_sig` leaves `self` on;
                // drop the first param to match `harvest_native_fn_sig(_, true)`. The body itself is
                // type-checked back in the graph loop's native arm (which now runs `check_fn_body` on a
                // FRESH self-carrying `fn_sig` — NOT this stripped table sig); this harvest only supplies
                // the call-arg method-table shape.
                let owner_args: Vec<Ty> = type_params
                    .iter()
                    .map(|tp| Ty::Param(tp.name.clone()))
                    .collect();
                let owner = self
                    .qualified_builtin_ty(name, &owner_args)
                    .unwrap_or_else(|| self.struct_self_ty(name));
                for m in bodied_methods {
                    let fsig = self.bodied_native_method_sig(m, &owner);
                    table.insert(m.name.clone(), fsig);
                }
                self.exit_type_params(saved);
                if let Some(info) = sig.struct_defs.get_mut(name) {
                    info.methods = table;
                }
            }
        }
        // PASS 2 — native fns (module members, sig from the parsed decl; runtime value name-keyed).
        for s in &ast.stmts {
            if let StmtKind::Native(decl) = &s.kind {
                let fsig = self.harvest_native_fn_sig(decl, false);
                sig.insert_fn(decl.name.clone(), fsig);
            }
        }
        // PASS 2b — module-level BODIED fns (the hybrid native+Chezzi module form). A `native` std
        // file may carry ordinary `fn foo(): <body>` alongside its bodyless `native fn` decls; harvest
        // its sig as a module member so `mod.foo()` / `from mod import foo` resolve. Runtime binding
        // comes from RUNNING the native module's toplevel (see `run_module`); the BODY is type-checked
        // back in the graph loop (the native arm now runs `check_fn_body` — this harvest only supplies
        // the member sig). Runs while PASS 1's transient struct visibility is still installed, so a
        // bodied fn may name a sibling native struct in its signature (`-> Reader`).
        for s in &ast.stmts {
            if let StmtKind::Fn(decl) = &s.kind {
                sig.insert_fn(decl.name.clone(), self.fn_sig(decl, decl.name_span, None));
            }
        }
        // PASS 2c — module CONSTANTS (TICKET-218): a top-level `NAME: const T = value` let is a const
        // member of type `T`. Its value is bound by running the module's toplevel, and type-checked
        // against `T` in the graph loop's bodied branch. Any other top-level binding is rejected: a
        // std module exports no mutable global.
        for s in &ast.stmts {
            if let StmtKind::Let {
                target,
                ty,
                is_const,
                doc,
                ..
            } = &s.kind
            {
                match (target.target_ident(), ty, is_const) {
                    (Some(name), Some(t), true) => {
                        let ty = self.resolve_type(t, s.span);
                        sig.members.insert(
                            name.to_string(),
                            MemberSig {
                                ty,
                                certain_fn: None,
                                is_const: true,
                                doc: doc.clone(),
                            },
                        );
                    }
                    _ => self.error(
                        s.span,
                        "a standard-library module's top-level binding must be NAME: const T = value"
                            .to_string(),
                    ),
                }
            }
        }
        // Preserve import-gating: drop the transient bare-name visibility.
        for name in transient {
            self.struct_names.remove(&name);
        }
        // Restore `self.bare_types` to its pre-harvest state (paired with the layout restore below).
        for (name, prev) in saved_bare {
            match prev {
                Some(key) => {
                    self.bare_types.insert(name, key);
                }
                None => {
                    self.bare_types.remove(&name);
                }
            }
        }
        // Restore `self.structs` to its pre-harvest state so this arm leaves no residue (the next
        // module re-seeds via `begin_module` anyway; this keeps the harvest a pure sig computation).
        for (name, prev) in saved_structs {
            match prev {
                Some(info) => {
                    self.structs.insert(name, info);
                }
                None => {
                    self.structs.remove(&name);
                }
            }
        }
    }

    /// Lower one body-less `native fn`/`native ctor` (a free module member OR a native-struct method) to
    /// its [`FnSig`], per the native-decl dynamic convention: an unannotated param → `Ty::Unknown`; no
    /// `-> ret` → `Ty::Unknown` (a native-controlled return). A trailing `= default` marker lowers to an
    /// OPTIONAL tail (`min_params = len - trailing-defaults`) — the file-backed spelling of the net
    /// socket ops' optional `timeout_ms` (and std.request's `get`/`post`). `parse_params` guarantees any
    /// default is trailing, so a plain count is correct; the default EXPR is inert (desugar ignores
    /// `StmtKind::Native`, so it is never injected at a call site). Callers set any needed type-param
    /// scope (native-struct methods enter the struct's `type_params`).
    ///
    /// `skip_self` (true only for a native-struct INSTANCE method, PASS 1b) drops the leading bare
    /// `self` receiver BEFORE the param→`Ty` map (so `self` is never typed as a dynamic `Ty::Unknown`)
    /// AND before the optional-tail count — the resulting method-table sig (params/min_params/ret) is
    /// byte-identical to the pre-`self` (phase-4c) spelling, the behavior-preserving invariant.
    /// Module-level (free) native fns pass `skip_self=false` (the parser already forbids `self` there).
    pub(super) fn harvest_native_fn_sig(&mut self, decl: &NativeDecl, skip_self: bool) -> FnSig {
        let skip = if skip_self { 1 } else { 0 };
        // A native METHOD may declare its OWN `[U]` params (`map[U]`); enter them into scope (NESTED
        // inside the enclosing native struct's `[T]` scope, already entered by the caller) so `U` in
        // the method's params/ret resolves to `Ty::Param("U")` and does not read as an unknown type.
        // No-op when the decl has no type params (the common `native fn`/`native ctor`).
        let saved_tps = self.enter_type_params(&decl.type_params);
        let params: Vec<Ty> = decl
            .params
            .iter()
            .skip(skip)
            .map(|p| match &p.ty {
                // A variadic `...xs: T` collapses to the slot type `List[T]` (same as user `fn_sig`).
                Some(t) if p.is_variadic => Ty::List(Box::new(self.resolve_type_at(
                    t,
                    decl.span,
                    TypePos::CParam,
                ))),
                Some(t) => self.resolve_type_at(t, decl.span, TypePos::CParam),
                None => Ty::Unknown,
            })
            .collect();
        let ret = match &decl.ret {
            Some(t) => self.resolve_type_at(t, decl.span, TypePos::CRet),
            None => Ty::Unknown,
        };
        // TICKET-202: resolve the bounds BEFORE the scope closes, while the enclosing native
        // struct's `[T]` is still entered (`List.sort`'s `where T: Comparable`).
        let where_bounds = self.resolve_bounds(&decl.where_bounds, decl.span);
        let own_tps = self.resolve_bounds(&decl.type_params, decl.span);
        self.exit_type_params(saved_tps);
        let variadic = decl.params.iter().skip(skip).position(|p| p.is_variadic);
        let mut sig = FnSig::plain(params, ret);
        sig.min_params = crate::ast::min_callable_params(&decl.params[skip..], false);
        // The decl's own `#` comment above it in `std/*.chz` IS its one-line doc — the single source
        // every hover/completion path reads (`FnSig::doc`). Covers a module-level `native fn` and a
        // `native struct` method alike, since both harvest through here.
        sig.doc = decl.doc.clone();
        // Carry the `where T: Bound` clause onto the harvested sig — for a native METHOD (e.g.
        // `List.sort`'s `where T: Comparable`) it is enforced at each call site by the container
        // method-dispatch arm (the `T` names the enclosing native struct's type param, in scope here).
        sig.where_bounds = where_bounds;
        // A native method's OWN `[U]` params land on the sig so it routes through the generic-method
        // inference path (`infer_generic_method`), not the fixed-arity path (empty for the common case).
        sig.type_params = own_tps;
        sig.variadic = variadic;
        // A native binds named arguments and fills its defaults like a user fn: its slots are built
        // on first need from its parameter names (`labels`) and the build's table of its defaults.
        sig.native = Some(if decl.params.iter().any(|p| p.default.is_some()) {
            let names: Vec<&str> = decl.params[skip..]
                .iter()
                .map(|p| p.name.as_str())
                .collect();
            crate::base::builtin_method::native_decl_defaults(&decl.name, &names)
        } else {
            &crate::base::builtin_method::DeclDefaults::NONE
        });
        sig.labels = decl
            .params
            .iter()
            .skip(skip)
            .map(|p| Some(p.name.clone()))
            .collect();
        sig
    }

    /// The sig of a `native fn` in a `native struct` body: an instance method (a leading bare
    /// `self`, which the sig drops) or a static one (no `self`, reached through the type).
    pub(super) fn harvest_native_method_sig(&mut self, decl: &NativeDecl) -> FnSig {
        let instance = decl.params.first().is_some_and(crate::ast::Param::is_self);
        let mut sig = self.harvest_native_fn_sig(decl, instance);
        sig.is_static = !instance;
        sig
    }

    /// The method-table sig of a BODIED method of a `native struct` whose type is `owner`: its
    /// [`Self::fn_sig`], with an instance method's leading `self` dropped (the shape of
    /// [`Self::harvest_native_method_sig`]). A method with no `self` is static (`int.from(x)`).
    fn bodied_native_method_sig(&mut self, m: &crate::ast::FnDecl, owner: &Ty) -> FnSig {
        let mut fsig = self.fn_sig(m, m.name_span, Some(owner));
        if !fsig.is_static {
            if !fsig.params.is_empty() {
                fsig.params.remove(0);
                fsig.min_params = fsig.min_params.saturating_sub(1);
            }
            if !fsig.labels.is_empty() {
                fsig.labels.remove(0);
            }
        }
        fsig
    }

    /// Harvest the METHOD table of every `native struct` of a parsed module AST, by bare name. The
    /// always-linked `std/prelude.chz` declares the reserved universe types this way (`List`, `Map`,
    /// `Set`, `Channel`, `str`, `bytes`, `bytearray`): their identity is the reserved `Ty` (not a
    /// nominal struct), so `fields` are empty and only the method table is kept. Type params (incl.
    /// `Map`/`Set`'s `Hashable`-bounded key/elem) are in scope while each method sig resolves.
    pub(super) fn harvest_native_struct_tables(
        &mut self,
        ast: &crate::ast::Module,
    ) -> Vec<(String, StructInfo)> {
        let mut out = Vec::new();
        for s in &ast.stmts {
            if let StmtKind::NativeStruct {
                name,
                type_params,
                protocols,
                methods,
                bodied_methods,
                ..
            } = &s.kind
            {
                let saved = self.enter_type_params(type_params);
                let listed = self.resolve_listed_silent(protocols);
                let mut table: HashMap<String, FnSig> = methods
                    .iter()
                    .map(|m| (m.name.clone(), self.harvest_native_method_sig(m)))
                    .collect();
                // A bodied method (`int.from(x: bool)`) is in the same table, as the native-module
                // harvest puts it.
                if !bodied_methods.is_empty() {
                    let owner_args: Vec<Ty> = type_params
                        .iter()
                        .map(|tp| Ty::Param(tp.name.clone()))
                        .collect();
                    let owner = self
                        .qualified_builtin_ty(name, &owner_args)
                        .unwrap_or_else(|| self.struct_self_ty(name));
                    for m in bodied_methods {
                        let fsig = self.bodied_native_method_sig(m, &owner);
                        table.insert(m.name.clone(), fsig);
                    }
                }
                self.exit_type_params(saved);
                // A bodied conversion (`int.from(x: bool)`) is a protocol slot, as a struct's: the
                // prelude is a std module, so it sees every std protocol.
                let slots = self.decl_slots(bodied_methods, &listed);
                out.push((
                    name.clone(),
                    StructInfo {
                        type_params: self.resolve_bounds(type_params, s.span),
                        fields: Vec::new(),
                        methods: table,
                        overloads: super::from_overload::overload_sets(slots, &[]),
                        origin: StructOrigin::Builtin,
                        doc: None,
                        defaulted_fields: Vec::new(),
                        field_slots: None,
                        listed,
                        module_idx: self.graph_module_idx,
                        private_methods: Default::default(),
                    },
                ));
            }
        }
        out
    }

    /// Harvest every `native enum` of a parsed module (the prelude's `Option[T]` / `Result[T, E]`):
    /// its name, its type parameters and its variants in declaration order, each payload resolved
    /// with the enum's type parameters in scope (`Some(T)` holds `Ty::Param("T")`). These decls ARE
    /// the registered carrier enums: [`Checker::seed_carrier_enums`] puts them into the ordinary
    /// enum tables, and every variant, pattern and exhaustiveness reader answers from there.
    pub(super) fn harvest_native_enums(&mut self, ast: &crate::ast::Module) -> CarrierSeeds {
        let mut out = Vec::new();
        for s in &ast.stmts {
            if let StmtKind::NativeEnum {
                name,
                type_params,
                variants,
                ..
            } = &s.kind
            {
                let saved = self.enter_type_params(type_params);
                let variants = variants
                    .iter()
                    .map(|v| {
                        let payload = v
                            .payload
                            .iter()
                            .map(|t| self.resolve_type(t, v.name_span))
                            .collect();
                        (v.name.clone(), payload)
                    })
                    .collect();
                self.exit_type_params(saved);
                let type_params = self.resolve_bounds(type_params, s.span);
                out.push(NativeEnumSeed {
                    name: name.clone(),
                    type_params,
                    variants,
                    methods: HashMap::new(),
                });
            }
        }
        CarrierSeeds {
            enums: out,
            imports: variant_import_binds(&ast.stmts)
                .into_iter()
                .map(|(bind, en, variant, _)| (bind, en, variant))
                .collect(),
        }
    }

    /// Harvest the bodied methods of the prelude's `native enum`s into the seeds, each sig with its
    /// receiver as a user enum's table has it, and into this module's own table. Apart from
    /// [`Checker::harvest_native_enums`], because a bound (`where E: Error`) names a protocol of the
    /// prelude, and the enums are seeded before the prelude's protocols exist.
    pub(super) fn harvest_carrier_methods(&mut self, ast: &crate::ast::Module) {
        for s in &ast.stmts {
            let StmtKind::NativeEnum {
                name,
                type_params,
                bodied_methods,
                ..
            } = &s.kind
            else {
                continue;
            };
            let saved = self.enter_type_params(type_params);
            let owner = carrier_self_ty(name, type_params);
            let methods: HashMap<String, FnSig> = bodied_methods
                .iter()
                .map(|m| (m.name.clone(), self.fn_sig(m, m.name_span, Some(&owner))))
                .collect();
            self.exit_type_params(saved);
            self.enum_methods.insert(name.clone(), methods.clone());
            if let Some(seed) = self
                .carrier_seeds
                .enums
                .iter_mut()
                .find(|e| e.name == *name)
            {
                seed.methods = methods;
            }
        }
    }

    /// Register the prelude's carrier enums (`carrier_seeds`) in the ordinary enum tables of the
    /// current module, under their bare names, and bind the variant names the prelude imports
    /// from them, with the methods it declares (`unwrap`, `expect`).
    pub(super) fn seed_carrier_enums(&mut self) {
        let seeds = std::mem::take(&mut self.carrier_seeds);
        self.seed_carrier_enums_from(&seeds);
        self.carrier_seeds = seeds;
    }

    fn seed_carrier_enums_from(&mut self, seeds: &CarrierSeeds) {
        // The carriers behind `T?` and `T!E` are the prelude's own. A user module reaches them only
        // through that syntax: it gets no bare enum name, no bare variant owner, and the variant binds
        // only under their private spelling (`ast::private_name`, which desugar writes), except a
        // keyword (`None`). A std module (the prelude's own signatures) spells them by name.
        let public = self.current_module_is_stdlib;
        for seed in &seeds.enums {
            let key = seed.name.clone();
            let mut names = Vec::new();
            for (vname, payload) in &seed.variants {
                names.push(vname.clone());
                self.variants.insert(
                    (key.clone(), vname.clone()),
                    VariantInfo {
                        enum_name: key.clone(),
                        payload: payload.clone(),
                    },
                );
                let owners = self.variant_owners.entry(vname.clone()).or_default();
                owners.retain(|k| *k != key);
                if public {
                    owners.push(key.clone());
                }
                if owners.is_empty() {
                    self.variant_owners.remove(vname);
                }
            }
            self.enums.insert(key.clone(), names);
            self.enum_type_params
                .insert(key.clone(), seed.type_params.clone());
            self.enum_methods.insert(key.clone(), seed.methods.clone());
            if public {
                self.enum_names.insert(key);
            } else {
                self.enum_names.remove(&key);
            }
        }
        for (bind, en, variant) in &seeds.imports {
            // The carrier's key is its bare name (a std type keeps it); the head is built from it,
            // since a user module does not see the bare name.
            let head = TypeHead {
                kind: TypeHeadKind::Enum,
                key: en.clone(),
                name: en.clone(),
                spelled: en.clone(),
                pinned: None,
                native_handle: false,
            };
            let mut binds = vec![crate::ast::private_name(bind)];
            if public || crate::lexer::is_keyword(bind) {
                binds.push(bind.clone());
            } else if self
                .imported_variants
                .get(bind)
                .is_some_and(|iv| iv.prelude)
            {
                // A seed for a std module left the public bind; a user module does not see it.
                self.imported_variants.remove(bind);
            }
            for b in binds {
                self.imported_variants.insert(
                    b,
                    ImportedVariant {
                        head: head.clone(),
                        variant: variant.clone(),
                        prelude: true,
                    },
                );
            }
        }
    }

    /// Harvest the SHAPE of a `protocol` declaration (its `type_params`, `embeds` and method `FnSig`s)
    /// into a value, with the same `Self` and own-type-param scope [`Checker::hoist_protocol`] uses.
    /// `None` for a statement that is not a protocol. The caller inserts the result.
    pub(super) fn harvest_protocol_stmt(&mut self, s: &crate::ast::Stmt) -> Option<ProtocolInfo> {
        let StmtKind::Protocol {
            type_params,
            methods,
            embeds,
            ..
        } = &s.kind
        else {
            return None;
        };
        // Same scope hoist_protocol builds: swap in a clean map with only `Self` + the
        // protocol's own type params visible, resolve, then restore.
        let mut saved = self.type_params.clone();
        std::mem::swap(&mut self.type_params, &mut saved);
        self.type_params.insert("Self".to_string(), Vec::new());
        let resolved = self.resolve_bounds(type_params, s.span);
        for rtp in resolved {
            self.type_params.insert(rtp.name, rtp.bounds);
        }
        let sigs = self.protocol_method_sigs(methods, s.span);
        // TICKET-202: embeds resolve here, while the protocol's own params are in scope.
        let embeds: Vec<TyBound> = embeds
            .iter()
            .map(|b| self.resolve_bound(b, s.span))
            .collect();
        self.type_params = saved;
        Some(ProtocolInfo {
            type_params: type_params.iter().map(|tp| tp.name.clone()).collect(),
            methods: std::sync::Arc::new(sigs.required),
            defaults: std::sync::Arc::new(sigs.defaults),
            embeds,
            is_std: true,
        })
    }

    /// Insert a set of `protocol` declarations into `self.protocols` in two passes, so a protocol's
    /// method signature or embed may name itself or a protocol declared after it (Go
    /// `type item interface { eq(c item) bool }`). The first pass inserts every protocol and meets
    /// names not inserted yet, so its diagnostics are dropped; the second pass re-resolves each one
    /// with all of them in place. The loop for a user module's protocols; the std set, whose
    /// harvest reports nothing, seeds every name first instead (`seed_std_protocols`).
    pub(super) fn insert_protocols_in_two_passes(&mut self, mut insert_all: impl FnMut(&mut Self)) {
        for pass in 0..2 {
            let mark = self.diag_mark();
            insert_all(self);
            if pass == 0 {
                self.diag_rollback(mark);
            }
        }
    }

    /// Fill `self.protocols` from the `protocol` declarations in `std/*.chz` (`std_protocol_decls`),
    /// the one source of which protocols exist and their shapes. Runs as stdlib, so the declarations
    /// resolve names no user module sees; every std-declared nominal type name is made visible for
    /// the harvest only, so a sig may name a sibling module's struct/enum.
    ///
    /// The shapes depend only on the embedded std sources, so a process harvests them once and
    /// every later checker (`chezzi run` builds two) copies that table. A shape may name a
    /// protocol declared after it, so every name and arity is in the table before the one harvest
    /// pass (half the cost of two full passes).
    pub(super) fn seed_std_protocols(&mut self) {
        static SHAPES: std::sync::OnceLock<Vec<(String, ProtocolInfo)>> =
            std::sync::OnceLock::new();
        if let Some(shapes) = SHAPES.get() {
            self.protocols.extend(shapes.iter().cloned());
            self.keep_loaded_defaults();
            return;
        }
        let outer_std = std::mem::replace(&mut self.current_module_is_stdlib, true);
        // A protocol sig may name a nominal type declared in a sibling std module (`Schema` names
        // `Decoder`/`Encoder` from `std.codec`): the harvest runs with no declaring module's
        // scope, so make every embedded std struct/enum name visible for the harvest only (the
        // caller's sets are restored below; `begin_module` clears them per module regardless).
        let outer_struct_names = std::mem::take(&mut self.struct_names);
        let outer_enum_names = std::mem::take(&mut self.enum_names);
        for (rel, _) in crate::native::std_embed::STD_FILES {
            let Some(ast) = crate::resolver::std_module_ast(rel) else {
                continue;
            };
            for stmt in &ast.stmts {
                match &stmt.kind {
                    StmtKind::Struct { name, .. } | StmtKind::NativeStruct { name, .. } => {
                        if !is_module_private(name) {
                            self.struct_names.insert(name.clone());
                        }
                    }
                    StmtKind::Enum { name, .. } | StmtKind::NativeEnum { name, .. } => {
                        if !is_module_private(name) {
                            self.enum_names.insert(name.clone());
                        }
                    }
                    StmtKind::TypeAlias { .. }
                    | StmtKind::Protocol { .. }
                    | StmtKind::NativeType { .. }
                    | StmtKind::Let { .. }
                    | StmtKind::Assign { .. }
                    | StmtKind::Fn(_)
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
                    | StmtKind::Pass
                    | StmtKind::Import(_)
                    | StmtKind::Extern { .. }
                    | StmtKind::Native(_)
                    | StmtKind::Assert { .. }
                    | StmtKind::Expr(_) => {}
                }
            }
        }
        let mark = self.errors.len() + self.warnings.len();
        for d in super::graph_pass::std_protocol_decls() {
            if let StmtKind::Protocol { type_params, .. } = &d.stmt.kind {
                let info = ProtocolInfo {
                    type_params: type_params.iter().map(|tp| tp.name.clone()).collect(),
                    methods: std::sync::Arc::default(),
                    defaults: std::sync::Arc::default(),
                    embeds: Vec::new(),
                    is_std: true,
                };
                self.protocols.insert(d.name.clone(), info);
            }
        }
        for d in super::graph_pass::std_protocol_decls() {
            if let Some(info) = self.harvest_protocol_stmt(&d.stmt) {
                self.protocols.insert(d.name.clone(), info);
            }
        }
        self.current_module_is_stdlib = outer_std;
        self.struct_names = outer_struct_names;
        self.enum_names = outer_enum_names;
        // A diagnostic would be this checker's own; a clean harvest is the same for every checker.
        if self.errors.len() + self.warnings.len() == mark {
            let _ = SHAPES.set(
                super::graph_pass::std_protocol_decls()
                    .iter()
                    .filter_map(|d| Some((d.name.clone(), self.protocols.get(&d.name)?.clone())))
                    .collect(),
            );
        }
        self.keep_loaded_defaults();
    }

    /// Drop the DEFAULTS of a seeded std protocol whose declaring module is not loaded in the
    /// graph. The compiler compiles a default from its home module, so granting the call without
    /// that module would check clean and miss at run time. A source-less test graph
    /// ([`Self::loaded_std_modules`] is `None`) keeps every default; a graph built from source
    /// keeps the defaults of the modules it loads, which is only the prelude in a source-less
    /// standalone graph (`Error.origin`).
    fn keep_loaded_defaults(&mut self) {
        let Some(loaded) = &self.loaded_std_modules else {
            return;
        };
        for (name, info) in &mut self.protocols {
            let keep = match super::graph_pass::std_protocol_owner(name) {
                Some(home) => loaded.contains(home),
                None => true,
            };
            if !keep {
                info.defaults = std::sync::Arc::default();
            }
        }
    }

    /// Phase 4c — look up a method sig on a reserved native handle type in the harvested method table
    /// `seed_stdlib_structs` re-seeded into `self.structs[type]`. Replaces the retired bespoke
    /// `socket_method_sig`/`listener_method_sig` (net, non-generic) AND `shared_method_sig`/
    /// `rwshared_method_sig`/`atomic_method_sig`/`executor_method_sig` (concurrency); the sigs
    /// (params/min_params/ret) come verbatim from the `.chz` `native fn` decls. `targs` are the reserved
    /// GENERIC handle's element types (`&[elem]` for `Shared[T]`/`RwShared[T]`/`Atomic[T]`; `&[]` for the
    /// non-generic `Socket`/`Listener`), substituted into the sig's `Ty::Param`s — the same
    /// per-type param subst the generic-struct machinery uses, so `Shared[int].set` expects `int`. The
    /// harvested method sigs carry NO `self` receiver (the `.chz` decls declare a leading bare `self`
    /// that PASS 1b's `harvest_native_fn_sig(_, true)` STRIPS), so `params` are the call args directly —
    /// the arms pass them to `check_args_range` unchanged.
    pub(super) fn native_handle_method(
        &self,
        ty_name: &str,
        method: &str,
        targs: &[Ty],
    ) -> Option<FnSig> {
        if self.std_internal_hidden(method) {
            return None;
        }
        let info = self.structs.get(ty_name)?;
        let sig = info.methods.get(method)?;
        if targs.is_empty() || info.type_params.is_empty() {
            // Non-generic handle (Socket/Listener), or no element type to substitute — the
            // stored sig is already concrete (identity subst; behavior-preserving for net).
            return Some(sig.clone());
        }
        let map = struct_param_map(info, targs);
        Some(FnSig {
            ..instantiate_method(sig, &map)
        })
    }
}

/// The type of `self` in a method of the `native enum` `name`: the carrier type over the enum's own
/// type parameters (`T?` for `Option[T]`).
pub(super) fn carrier_self_ty(name: &str, type_params: &[crate::ast::TypeParam]) -> Ty {
    let args = type_params
        .iter()
        .map(|tp| Ty::Param(tp.name.clone()))
        .collect();
    Ty::enum_ty(name.to_string(), args)
}
