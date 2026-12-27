//! TICKET-222 (R1) — the one decider and the one writer of the resolutions table. What an
//! expression path (`f`, `lib.f`, `a.b.f`, `T.m`, `Bx[int].make`, `E.A`) denotes is decided by ONE
//! rule table, [`Checker::classify_path`], and written ONCE per NodeId by
//! [`Checker::resolve_path`], which returns the answer. The call side (`infer_call_dispatch`), the
//! value side (`infer_ident`, `infer_field`, the type-applied fn value) and the compiler take their
//! branch from that answer and never re-decide. A path keeps ONE kind whatever position reads it:
//! a module fn is `Fn`, a type method `MethodFn`, a payload variant `VariantFn`; the compiler
//! derives the opcode from the position.
//!
//! [`Checker::commit_resolution`] is private here and has exactly four callers: `resolve_path`,
//! `record_pattern_head`, `record_bracket_reading` and `record_decode`. A new path form adds a rule to
//! `classify_path`; never add a `commit_resolution` call elsewhere or a `record_*` helper outside
//! this file.

use super::setup::{HeadBinding, TypeHeadKind};
use super::*;

impl Checker {
    /// The one table write, on the recording walk only. A second, different write for one NodeId is
    /// a checker bug (`debug_assert` here, `reject_table_conflicts` in release).
    fn commit_resolution(&mut self, id: crate::ast::NodeId, r: Resolution, span: Span) {
        if !self.records_node(id) {
            return;
        }
        // One writer per NodeId: a second, different write means a second decider came back.
        if let Some(prev) = self.resolutions.get(&(self.graph_module_idx, id.0)) {
            debug_assert!(
                *prev == r,
                "NodeId {} resolved twice: {prev:?} then {r:?}",
                id.0
            );
        }
        crate::checker::record_call_table_entry(
            &mut self.resolutions,
            &mut self.table_conflicts,
            (self.graph_module_idx, id.0),
            r,
            "name resolution",
            span,
        );
    }

    /// What the path `e` denotes, from the one rule table, memoised per NodeId
    /// on the recording walk. A non-recording walk (a SYNTH id, the generic-arg prepass,
    /// `resolving_returns`) classifies afresh and writes nothing (DEC-180, DEC-025). `None` when `e`
    /// names nothing this table classifies (a type parameter, a type path's miss, std.json's
    /// decode); nothing is written then. Every reader matches on the answer.
    pub(super) fn resolve_path(&mut self, e: &Expr) -> Option<Resolution> {
        if self.records_node(e.id)
            && let Some(r) = self
                .resolutions
                .get(&(self.graph_module_idx, e.id.0))
                .cloned()
        {
            self.note_definition_path(e, &r);
            return Some(r);
        }
        let r = self.classify_path(e)?;
        self.commit_resolution(e.id, r.clone(), e.span);
        self.note_definition_path(e, &r);
        Some(r)
    }

    /// Record the definition-probe hit for the value path `e` when its token is the cursor's
    /// (probe-gated; first hit wins), and every path's anchor when the references probe is armed.
    /// The anchor is the NAME token: `e.span` for an `Ident`, `name_span` for a `Field` (`m.x`
    /// hovers/jumps on `x`, not on `m`). A `Local` carries the binder's span from the probe-only
    /// `local_decls` map; every other `Resolution` is resolved after the pass.
    fn note_definition_path(&mut self, e: &Expr, r: &Resolution) {
        let (anchor, name) = if let ExprKind::Ident(n) = &e.kind {
            (e.span, n.as_str())
        } else if let ExprKind::Field {
            name, name_span, ..
        } = &e.kind
        {
            (*name_span, name.as_str())
        } else {
            return;
        };
        // Off every probe this is one branch; only a probe pays for the binder lookup.
        if !self.refs_probe && self.definition_probe.is_none() {
            return;
        }
        let local = if matches!(r, Resolution::Local) {
            self.owning_scope(name).and_then(|scope| {
                self.local_decls
                    .get(&(self.graph_module_idx, scope, name.to_string()))
                    .copied()
            })
        } else {
            None
        };
        self.note_definition(
            anchor,
            DefinitionHit::Path {
                resolution: r.clone(),
                local,
            },
        );
    }

    /// Record that the name token at `at` means `hit`: an occurrence for the references probe, in every
    /// module, and the answer of the definition probe when the cursor is on it (entry module only,
    /// first hit wins).
    pub(super) fn note_definition(&mut self, at: Span, hit: DefinitionHit) {
        if self.definition_probe == Some((at.line, at.col))
            && self.definition_result.is_none()
            && self.current_module_id == self.definition_entry
        {
            self.definition_result = Some(hit.clone());
        }
        if self.refs_probe {
            self.refs_result.push((at, hit));
        }
    }

    /// THE rule table: what the path `e` names. Only an `Ident` or a non-tuple `Field` is a path;
    /// a bracket node is never classified, its head is. Every input is an existing `&self` decider.
    pub(super) fn classify_path(&self, e: &Expr) -> Option<Resolution> {
        match &e.kind {
            ExprKind::Ident(n) => self.classify_ident(e, n),
            ExprKind::NoneLit => {
                self.imported_variants
                    .get(crate::lexer::NONE)
                    .map(|iv| Resolution::Variant {
                        enum_key: iv.head.key.clone(),
                        variant: iv.variant.clone(),
                    })
            }
            ExprKind::Field { obj, name, .. } if !crate::ast::is_tuple_index(name) => {
                // A full module path (`a.b` of `import a.b`) no binding hides names the module.
                if let Some(p) = self.full_module_path(e) {
                    return Some(self.value_head_resolution(&p));
                }
                self.classify_field(obj, name)
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Interp(_)
            | ExprKind::Bytes(_)
            | ExprKind::RawStr(_)
            | ExprKind::Bool(_)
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
            | ExprKind::ElseGuard { .. } => None,
        }
    }

    fn classify_ident(&self, e: &Expr, n: &str) -> Option<Resolution> {
        if let Some(th) = self.self_type_head(n)
            && th.kind == TypeHeadKind::Struct
        {
            return Some(Resolution::StructCtor(th.key));
        }
        // A default provider `desugar` synthesized (`$def$…`), unspellable by a user.
        if n.starts_with(crate::base::provider_name::PROVIDER_PREFIX)
            && (e.id.0 == crate::ast::NodeId::SYNTH.0 || !self.functions.contains_key(n))
        {
            return Some(Resolution::Provider);
        }
        // A type parameter shadows every same-named item here; its readers report the shadow.
        if self.shadowing_type_param(n) {
            return None;
        }
        if matches!(
            self.head_binding(n),
            HeadBinding::Local | HeadBinding::Global | HeadBinding::Module
        ) {
            return Some(self.value_head_resolution(n));
        }
        if self.functions.contains_key(n) {
            // A module binds the name once, so the fn declaration is the slot (DEC-201).
            return Some(self.value_head_resolution(n));
        }
        // A bare variant: a name an `import V from Enum` binds (the prelude's four included).
        if let Some(iv) = self.imported_variants.get(n) {
            let (enum_key, variant) = (iv.head.key.clone(), iv.variant.clone());
            let arity = self
                .variants
                .get(&(enum_key.clone(), variant.clone()))
                .map_or(0, |v| v.payload.len());
            return Some(if arity == 0 {
                Resolution::Variant { enum_key, variant }
            } else {
                Resolution::VariantFn { enum_key, variant }
            });
        }
        // A struct this module sees beats a builtin of its name (only keywords are reserved): a
        // user `struct int` makes `int(4)` its constructor.
        if let Some(key) = self.struct_ctor_key(n) {
            return Some(Resolution::StructCtor(key));
        }
        // An alias is a spelling of its target, so it is a transparent call head for a builtin TYPE
        // of the same name (`type List = Map[str,int]; List()` is a `Map()`); the alias shadows the
        // builtin in the type namespace already. A builtin FN (`print`, `ord`) is a VALUE: the type
        // alias does not shadow it, so the value call keeps the fn (`type print = int` leaves
        // `print(1)` the builtin — `keyword_binder_grid` T17).
        if let Some((b, _)) = self.alias_builtin_head(n)
            && !self.builtin_callee(n).is_some_and(Builtin::first_class)
        {
            return Some(Resolution::Builtin(b));
        }
        if let Some(b) = self.builtin_callee(n) {
            return Some(Resolution::Builtin(b));
        }
        // A value call through a module-level binding outside the scope stack (an imported value).
        Some(Resolution::Global {
            module: self.graph_module_idx,
            name: n.to_string(),
        })
    }

    /// The struct a bare `n(..)` constructs: a bare-resolvable struct (`struct_names`) or an alias
    /// of one. A module binds the name once, so no same-named fn replaces the constructor.
    fn struct_ctor_key(&self, n: &str) -> Option<String> {
        if !self.struct_names.contains(n) && self.alias_struct_head(n).is_none() {
            return None;
        }
        let key = self
            .alias_struct_head(n)
            .map(|(k, _)| k)
            .unwrap_or_else(|| self.bare_key(n));
        self.structs.contains_key(&key).then_some(key)
    }

    fn classify_field(&self, obj: &Expr, name: &str) -> Option<Resolution> {
        // Through a type parameter: a bound's instance method is a path value; anything else
        // is the static-witness call (`T.make()`), which reports a miss itself.
        if let Some(t) = self.type_param_head(obj) {
            return Some(match self.param_member_fn(t, name) {
                Some(pf) => pf.res?,
                None => Resolution::WitnessStatic(t.to_string()),
            });
        }
        if let Some(t) = self.head_name(obj) {
            // std.json's decode: its entry is the descriptor `record_decode` writes (DEC-214).
            if self.json_decode_member(&t, name) {
                return None;
            }
            if let Some(r) = self.qualified_ctor(&t, name) {
                return Some(r);
            }
            if self.module_fn(&t, name).is_some()
                && let Resolution::ModuleMember { module, name } = self.member_resolution(obj, name)
            {
                return Some(Resolution::Fn { module, name });
            }
        }
        // A type path names a member of its type or nothing: `None` is a miss (or a protocol's
        // method, which is no item), and its readers report it.
        if let Some((th, _)) = self.peel_type_path(obj) {
            if th.kind == TypeHeadKind::Protocol {
                // UFCS: `P.m(a, b)` names a protocol member; the first argument is its receiver.
                // The recorded protocol is the DEFAULT's owner so the compiler can find the shared
                // proto; a requirement keeps `th.key` (the compiler dispatches it by name).
                return self.protocol_method_sig(&th.key, name).map(|_| {
                    let owner = self.protocol_default_owner(&th.key, name);
                    Resolution::ProtocolMember {
                        protocol: owner.clone().unwrap_or_else(|| th.key.clone()),
                        method: name.to_string(),
                        is_default: owner.is_some(),
                    }
                });
            }
            if th.native_handle {
                // A native type's static method (`List.from_iter`) is a member of the path.
                if let Some(pf) = self.type_member_fn(&th, None, name) {
                    return pf.res;
                }
                // A native handle's instance method has no proto, so it is no path value; called,
                // it is a static call on the type, which reports it.
                return self
                    .structs
                    .get(&th.key)
                    .is_some_and(|info| info.methods.contains_key(name))
                    .then(|| Resolution::MethodFn {
                        type_key: th.key.clone(),
                        method: name.to_string(),
                    });
            }
            if let Some(v) = self.variants.get(&(th.key.clone(), name.to_string()))
                && v.payload.is_empty()
            {
                return Some(Resolution::Variant {
                    enum_key: th.key.clone(),
                    variant: name.to_string(),
                });
            }
            return self.type_member_fn(&th, None, name).and_then(|pf| pf.res);
        }
        Some(self.member_resolution(obj, name))
    }

    /// `m.name(..)` constructing through a whole-module import `m`: a qualified struct (not a
    /// reserved native type), an exported struct alias, or a native module's builtin constructor
    /// (`c.Shared(0)`, `time.timer(100)`).
    fn qualified_ctor(&self, m: &str, name: &str) -> Option<Resolution> {
        if !self.head_is_value(m)
            && let Some(mid) = self.imported_modules.get(m)
            && let Some(sig) = self.module_sigs.get(mid)
        {
            if !sig.builtins.contains_key(name) && sig.struct_defs.contains_key(name) {
                return Some(Resolution::StructCtor(self.type_key(mid, name)));
            }
            if let Some(builtin) = sig.builtins.get(name)
                && let Some(b) =
                    Builtin::from_name(builtin).filter(|b| b.lowering() == Lowering::Opcode)
            {
                return Some(Resolution::Builtin(b));
            }
        }
        if let Some(Ty::Struct(key, _)) = self.qualified_alias_ty(m, name) {
            return Some(Resolution::StructCtor(key));
        }
        None
    }

    /// Record how a call of `method` typed through `protocol` (a protocol value or a bound) is sent:
    /// a hook through the hook table, a DEFAULT as that protocol's default. A type that wrote
    /// `fn origin(self) -> str` beside `Error.origin` still answers the default through `e: Error`.
    pub(super) fn record_protocol_call(
        &mut self,
        protocol: &str,
        method: &str,
        name_span: Span,
        span: Span,
    ) {
        if self.hook_requirement(protocol, method).is_some() {
            self.record_hook_call(name_span, protocol, method, span);
        } else if let Some(owner) = self.protocol_default_owner(protocol, method)
            && let Some(id) = self.call_ctx.as_ref().map(|c| c.id)
        {
            self.record_protocol_default_call(id, &owner, method, name_span);
        }
    }

    /// Record that a CALL of a protocol DEFAULT is sent to the receiver's row for that default (its
    /// override, else the shared default proto), not to the receiver's same-named member.
    fn record_protocol_default_call(
        &mut self,
        call_id: crate::ast::NodeId,
        protocol: &str,
        method: &str,
        span: Span,
    ) {
        if self
            .resolutions
            .contains_key(&(self.graph_module_idx, call_id.0))
        {
            // A bracket reading owns the call node; a protocol default takes no type arguments.
            return;
        }
        self.commit_resolution(
            call_id,
            Resolution::ProtocolMember {
                protocol: protocol.to_string(),
                method: method.to_string(),
                is_default: true,
            },
            span,
        );
    }

    /// Record a pattern head (`PatBinding`, `PatStruct`, a pattern `Variant`). A pattern is no
    /// expression path; its head is decided where the pattern binds.
    pub(super) fn record_pattern_head(
        &mut self,
        id: crate::ast::NodeId,
        r: Resolution,
        span: Span,
    ) {
        debug_assert!(
            matches!(
                r,
                Resolution::PatBinding | Resolution::PatStruct(_) | Resolution::Variant { .. }
            ),
            "not a pattern head: {r:?}"
        );
        self.commit_resolution(id, r, span);
    }

    /// Record which reading the call `call_id` takes of its one-arg bracket (DEC-210): the index,
    /// then the call of the element (`fs[k](10)`), or the callee's type arguments (`f[int](1)`).
    /// Written on the CALL node, which is no path.
    pub(super) fn record_bracket_reading(
        &mut self,
        call_id: crate::ast::NodeId,
        index: bool,
        span: Span,
    ) {
        let r = if index {
            Resolution::IndexCall
        } else {
            Resolution::TypeArgsCall
        };
        self.commit_resolution(call_id, r, span);
    }

    /// Build `target`'s decode descriptor and record it on `id` as `Resolution::Decode`. `false`
    /// when it reported why `target` is not decodable. Written only at a final `Pinned` verdict
    /// (DEC-214).
    pub(super) fn record_decode(
        &mut self,
        id: crate::ast::NodeId,
        target: &Ty,
        span: Span,
    ) -> bool {
        // One decision for what is decodable and what the VM decodes: the descriptor built here is
        // the diagnostic when it fails and the compiler's `Op::JsonDecode` operand when it succeeds.
        // Each field's default is the fill `S(...)` takes for it (decodable structs are non-generic,
        // so no type arguments), so a missing key and an omitted argument share one default.
        let shape = |key: &str| {
            self.structs.get(key).map(|s| {
                s.fields
                    .iter()
                    .enumerate()
                    .map(|(i, (name, ty))| {
                        let fill = s
                            .field_slots
                            .as_ref()
                            .and_then(|sl| sl.get(i))
                            .and_then(|sl| sl.default.as_ref())
                            .and_then(|d| self.default_fill(d, 0));
                        (name.clone(), ty.clone(), fill)
                    })
                    .collect()
            })
        };
        let schema = |key: &str| {
            self.listed_protocols
                .get(key)
                .is_some_and(|listed| crate::base::json_desc::lists_schema(listed))
        };
        match crate::checker::json_decode::from_ty(target, &shape, &schema, &mut Vec::new()) {
            Ok(desc) => {
                self.commit_resolution(id, Resolution::Decode(desc), span);
                true
            }
            Err(msg) if msg.is_empty() => true,
            Err(msg) => {
                self.error(span, msg);
                false
            }
        }
    }
}
