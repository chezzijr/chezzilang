//! Checker: check entry points, hover, extern signatures and the call/compile table passes.
//! Split out of `src/checker/mod.rs`. `super::*` is the parent module.

use super::*;

/// Type-check a single parsed module (no imports). Retained as the unit-test entry point: it runs the
/// graph pass over [`crate::resolver::standalone_graph`], so the module is set up as any graph module is.
///
/// Runs on [`crate::on_frontend_stack_scoped`]'s dedicated stack — see that fn's doc comment. This is
/// the sole reason `check_src`/`ok`/`rejects` and the ~4000 other Rust test-harness callers that go
/// through this fn are no longer the smallest stack in the tree: they now get the same 1 GiB frontend
/// stack production always had, by construction, instead of whatever the ambient test thread happens
/// to be sized at.
#[cfg(any(test, feature = "test-api"))]
pub fn check(module: &crate::ast::Module) -> Result<(), Vec<CheckError>> {
    check_diags(module).0
}

/// [`check`] plus the non-fatal warnings the pass produced — the single-module twin of
/// [`check_graph_diags`]. Warnings never affect the `Result`.
#[cfg(any(test, feature = "test-api"))]
pub fn check_diags(module: &crate::ast::Module) -> (Result<(), Vec<CheckError>>, Vec<CheckError>) {
    let (res, warnings, _, _, _) = check_diags_with(module, true);
    (res, warnings)
}

/// [`check`], plus the number of fn bodies the pass checked (TICKET-233;
/// `Checker::fn_body_checks`).
#[cfg(any(test, feature = "test-api"))]
pub fn check_counting_fn_body_checks(
    module: &crate::ast::Module,
) -> (Result<(), Vec<CheckError>>, usize) {
    let (res, _, checks, _, _) = check_diags_with(module, true);
    (res, checks)
}

/// TICKET-255 — the number of fn bodies one checker pass over `graph` enters. The graph twin of
/// [`check_counting_fn_body_checks`]. The count runs on the checker's own thread, so it is read there.
#[cfg(any(test, feature = "test-api"))]
pub fn check_graph_counting_fn_bodies(graph: &ModuleGraph) -> usize {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.run_graph_pass(graph, false);
        c.fn_body_checks
    })
}

/// [`check`], plus the number of `index_value` entries the pass made (TICKET-253;
/// `Checker::index_value_checks`): one per subscript when each index is typed once.
#[cfg(any(test, feature = "test-api"))]
pub fn check_counting_index_values(
    module: &crate::ast::Module,
) -> (Result<(), Vec<CheckError>>, usize) {
    let (res, _, _, indexes, _) = check_diags_with(module, true);
    (res, indexes)
}

/// [`check`], plus the number of member-head receivers `bracket_is_index` inferred (TICKET-269;
/// `Checker::bracket_receivers`): one per `recv.name[X](args)` link when each is inferred once.
#[cfg(any(test, feature = "test-api"))]
pub fn check_counting_bracket_receivers(
    module: &crate::ast::Module,
) -> (Result<(), Vec<CheckError>>, usize) {
    let (res, _, _, _, receivers) = check_diags_with(module, true);
    (res, receivers)
}

/// [`check_diags`] with the nested-fn return memo off (`Checker::ret_memo`), for the twin comparison
/// in `the_nested_fn_ret_memo_is_invisible_to_diagnostics_and_tables`.
#[cfg(any(test, feature = "test-api"))]
pub fn check_diags_no_memo(
    module: &crate::ast::Module,
) -> (Result<(), Vec<CheckError>>, Vec<CheckError>) {
    let (res, warnings, _, _, _) = check_diags_with(module, false);
    (res, warnings)
}

/// A checker that has run the graph pass over an empty standalone module: the prelude is checked,
/// so its builtin signatures and types are in place (for tests that read a checker's tables).
#[cfg(any(test, feature = "test-api"))]
pub(super) fn prelude_checker() -> Checker {
    let mut c = Checker::new();
    c.run_graph_pass(&crate::resolver::standalone_graph(&[]), false);
    c
}

impl Checker {
    /// THE end of a check: hand out the errors and warnings, each reported once. A position can be
    /// checked twice by design — a field default is typed at its declaration and again where a
    /// constructor call inlines it (DEC-094) — and the same diagnostic at the same span is then one
    /// finding, not two (W19 S3: `n: int = Self.mk()` printed `unknown name 'Self'` twice). So are two
    /// copies of one quoted node: a message points at the text, not at a copy (`Span::in_copy`).
    fn finish_diags(&mut self) -> (Result<(), Vec<CheckError>>, Vec<CheckError>) {
        fn once(v: Vec<CheckError>) -> Vec<CheckError> {
            // ponytail: O(n^2) over the diagnostics of one run; a run reports a handful.
            let mut out: Vec<CheckError> = Vec::with_capacity(v.len());
            for mut e in v {
                e.span = e.span.in_copy(0);
                if !out.contains(&e) {
                    out.push(e);
                }
            }
            out
        }
        let warnings = once(std::mem::take(&mut self.warnings));
        let errors = once(std::mem::take(&mut self.errors));
        let res = if errors.is_empty() {
            Ok(())
        } else {
            Err(errors)
        };
        (res, warnings)
    }
}

#[cfg(any(test, feature = "test-api"))]
pub fn check_diags_with(
    module: &crate::ast::Module,
    memo_enabled: bool,
) -> (
    Result<(), Vec<CheckError>>,
    Vec<CheckError>,
    usize,
    usize,
    usize,
) {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.memo_enabled = memo_enabled;
        // The graph pass over the one-module graph: a lone module is set up as any graph module is.
        c.run_graph_pass(&crate::resolver::standalone_graph(&module.stmts), false);
        let (res, warnings) = c.finish_diags();
        (
            res,
            warnings,
            c.fn_body_checks,
            c.index_value_checks,
            c.bracket_receivers,
        )
    })
}

/// Entry point for a multi-file program: type-check every module in the graph (dependencies
/// before dependents), accumulating all errors across all modules (Go-style). User types are
/// MODULE-SCOPED: a type declared in one module is private to it and visible elsewhere only via
/// import. The same type name may appear in several modules.
pub fn check_graph(graph: &ModuleGraph) -> Result<(), Vec<CheckError>> {
    check_graph_with_entry(graph, None)
}

/// [`check_graph`] for the manifest-entrypoint run (`chezzi run` with no file): `entry_fn` is the
/// `[project] entrypoint = "mod:fn"` function name, which the runtime invokes BY NAME with no
/// arguments. That is CLI state the checker cannot discover, and the only thing it changes is one
/// extra rejection (M24: such a function may not take a hidden type witness — see the entry-fn arm
/// in `run_graph_pass`). `None` ⇒ byte-identical to `check_graph`.
///
/// Runs on [`crate::on_frontend_stack_scoped`]'s dedicated stack — see that fn's doc comment. This is
/// the PRODUCTION entry point (`check_graph` delegates here), so this is where the CLI, LSP
/// diagnostics/hover, and `test_runner` all land; wrapping HERE rather than at each of those callers
/// makes the 1 GiB stack a structural guarantee every entry point gets by construction, not a
/// convention each future caller has to remember. Nesting (a caller that also wraps, e.g. the CLI) is
/// harmless — one extra thread.
pub fn check_graph_with_entry(
    graph: &ModuleGraph,
    entry_fn: Option<&str>,
) -> Result<(), Vec<CheckError>> {
    check_graph_diags(graph, entry_fn).0
}

/// [`check_graph_with_entry`] plus the non-fatal warnings the pass produced. Warnings never affect
/// the `Result` — a program with warnings and no errors returns `Ok(())`. The plain entry points
/// keep their exact signatures because ~113 test call sites depend on them; a consumer that wants to
/// SHOW warnings (the CLI, the LSP, the test runner) calls this one instead.
pub fn check_graph_diags(
    graph: &ModuleGraph,
    entry_fn: Option<&str>,
) -> (Result<(), Vec<CheckError>>, Vec<CheckError>) {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.entry_fn = entry_fn.map(str::to_string);
        c.run_graph_pass(graph, false);
        c.finish_diags()
    })
}

/// Classification of the symbol a hover landed on, returned alongside the inferred type display so
/// editor tooling can label it (`local`/`param`/`fn`/`field`/`struct`/literal). Secondary metadata —
/// the type string is the load-bearing payload. `Param` is PRODUCED at param-DECL hover sites (fn /
/// method / closure signature); a param's body-USE still reports `Local` (different span). `Other`
/// covers a leaf the classifier can't bucket.
// `Struct` is part of the public hover-kind contract but not yet produced (a struct-name hover
// currently resolves through other paths) — these variants are also constructed by editor consumers,
// not this crate's default `chezzi` bin (which compiles `checker` privately and reaches hover only
// via the lib's `editor`), so allow the bin-only dead-code lint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)]
pub enum HoverKind {
    Local,
    Param,
    Func,
    Field,
    Struct,
    /// A TYPE token inside an annotation (`x: Id`, a param/return/field type, a `let` annotation):
    /// the hovered name resolves through `resolve_type` and the display is the resolved `Ty`.
    Type,
    Literal,
    Other,
}

/// Editor-tooling introspection (LSP hover): re-run the SAME deps-first checking pass as
/// [`check_graph`] over `graph`, but with a single-position PROBE armed on the ENTRY module. Returns
/// the [`HoverHit`] (type display + classification + doc + the type's members) for the leaf
/// expression / binding / field-name whose anchor position is the 1-based `(line, col)` token start.
/// The hit is returned even when the program has errors elsewhere (an unrelated error must not
/// silence hover), and the display includes function parameter names ([`Ty::hover_display`]). `None`
/// when nothing was recorded at that position.
/// Behavior-preserving: the probe only records a type already computed by the normal pass; it
/// changes no checker decision.
///
/// Consumed by the lib's `editor::hover` (and through it the `chezzi-lsp` server); the default `chezzi` bin compiles `checker` privately without reaching it, so allow that
/// target's dead-code lint.
///
/// Runs on [`crate::on_frontend_stack_scoped`]'s dedicated stack, like every other fn here that drives
/// `run_graph_pass`. This one was left unwrapped and relied on `editor::hover` wrapping its caller
/// instead — a convention, not a guarantee, and the exact hole that already bit this repo once when
/// hover ran the whole checker on a ~2 MiB LSP tokio worker. Wrapping HERE is what makes the doc block
/// on `EQ_BOUNDS_MAX_NODES` ("every caller is on 1 GiB by construction") true rather than aspirational.
#[allow(dead_code)]
pub fn hover_type(graph: &ModuleGraph, line: u32, col: u32) -> Option<HoverHit> {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.hover_probe = Some((line, col));
        c.hover_entry = Some(graph.entry.clone());
        c.run_graph_pass(graph, false);
        // Return the probe hit even when the program has errors: an unrelated error elsewhere in
        // the file must not silence hover on a correct symbol. A symbol that IS the error still
        // has a type where inference got one (`?` otherwise), which is what the cursor shows.
        c.hover_result.take()
    })
}

/// A definition-probe hit (see [`definition`]): what the token under the cursor names.
#[derive(Clone)]
pub enum DefinitionHit {
    /// A value path (`resolve_path`): a `Local` carries the binder's own span (the scope tables
    /// store types only, so the span comes from `local_decls`); every other variant is resolved to
    /// its declaration after the pass by walking the graph AST.
    Path {
        resolution: Resolution,
        local: Option<Span>,
    },
    /// A type name in an annotation (`resolve_type`): resolved to a struct/enum declaration.
    Type(Ty),
}

/// Editor-tooling introspection (LSP go-to-definition): the declaration `Span` of the symbol whose
/// token starts at the 1-based `(line, col)`, or `None` when the cursor is off a symbol or the
/// symbol has no source declaration (a builtin, a synthesized node). `span.file` names the module
/// the declaration lives in (the editor maps it to a path exactly as `diagnostics` does).
///
/// Runs the SAME deps-first pass as [`hover_type`] with the definition probe armed on the entry
/// module, on the dedicated front-end stack for the same reason.
#[allow(dead_code)]
pub fn definition(graph: &ModuleGraph, line: u32, col: u32) -> Option<Span> {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.definition_probe = Some((line, col));
        c.definition_entry = Some(graph.entry.clone());
        c.run_graph_pass(graph, false);
        let hit = c.definition_result.take()?;
        resolve_definition(graph, hit)
    })
}

/// A `Span` a caller can navigate to: a synthesized position (`Span::default()` / `Span::NOWHERE`)
/// is not a declaration. Code that a macro placed points at the text it came from.
fn real_span(span: Span) -> Option<Span> {
    (span.line != 0 && span.line != u32::MAX).then_some(span.in_copy(0))
}

/// Map a probe hit to the declaration span it names. `None` when the symbol has no source
/// declaration (a builtin, a synthesized binding, an unsupported target).
fn resolve_definition(graph: &ModuleGraph, hit: DefinitionHit) -> Option<Span> {
    match hit {
        DefinitionHit::Path { resolution, local } => {
            if let Some(span) = local {
                return real_span(span);
            }
            resolution_decl_span(graph, &resolution)
        }
        DefinitionHit::Type(ty) => type_decl_span(graph, &ty),
    }
}

/// The declaration span a value path's [`Resolution`] names. Every `Resolution` arm is listed (no
/// wildcard): the ones with no navigable source declaration answer `None`.
fn resolution_decl_span(graph: &ModuleGraph, r: &Resolution) -> Option<Span> {
    match r {
        Resolution::Local => None,
        Resolution::Global { module, name } | Resolution::Fn { module, name } => {
            module_named_span(graph, *module, name)
        }
        Resolution::StructCtor(key) => type_key_span(graph, key),
        Resolution::Variant { enum_key, variant } | Resolution::VariantFn { enum_key, variant } => {
            variant_key_span(graph, enum_key, variant)
        }
        Resolution::MethodFn { type_key, method } => method_key_span(graph, type_key, method),
        Resolution::ModuleMember { module, name } => module_named_span(graph, *module, name),
        Resolution::Module(idx) => module_file_span(graph, *idx),
        Resolution::Builtin(_)
        | Resolution::Provider
        | Resolution::ParamMethodFn { .. }
        | Resolution::IndexCall
        | Resolution::TypeArgsCall
        | Resolution::NativeStatic(_)
        | Resolution::WitnessStatic(_)
        | Resolution::Member
        | Resolution::PatBinding
        | Resolution::PatStruct(_)
        | Resolution::ProtocolMember { .. }
        | Resolution::Decode(_) => None,
    }
}

/// A struct/enum type name resolved from an annotation → its declaration span. An alias resolves
/// to its TARGET type, so the `Ty` here never carries the alias name; a builtin/native type key
/// has no `::` module prefix and answers `None`.
fn type_decl_span(graph: &ModuleGraph, ty: &Ty) -> Option<Span> {
    if let Ty::Struct(key, _) = ty {
        return type_key_span(graph, key);
    }
    if let Ty::Enum(key, _) = ty {
        return type_key_span(graph, key);
    }
    None
}

/// The module a runtime type key (`<module-key>::<Name>`) belongs to, and the declared name.
fn split_type_key<'a>(graph: &ModuleGraph, key: &'a str) -> Option<(usize, &'a str)> {
    let (mkey, name) = key.rsplit_once("::")?;
    let keys = crate::resolver::module_keys(graph);
    let idx = keys.iter().position(|k| k == mkey)?;
    Some((idx, name))
}

/// A user struct's declaration span, from its runtime key.
fn type_key_span(graph: &ModuleGraph, key: &str) -> Option<Span> {
    let (idx, name) = split_type_key(graph, key)?;
    for s in &graph.modules.get(idx)?.ast.stmts {
        if let StmtKind::Struct {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::Enum {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
    }
    None
}

/// A variant's declaration span, from its enum's runtime key.
fn variant_key_span(graph: &ModuleGraph, enum_key: &str, variant: &str) -> Option<Span> {
    let (idx, name) = split_type_key(graph, enum_key)?;
    for s in &graph.modules.get(idx)?.ast.stmts {
        if let StmtKind::Enum {
            name: n, variants, ..
        } = &s.kind
            && n.as_str() == name
        {
            return variants
                .iter()
                .find(|v| v.name.as_str() == variant)
                .and_then(|v| real_span(v.name_span));
        }
    }
    None
}

/// A struct/enum method's declaration span, from its type's runtime key.
fn method_key_span(graph: &ModuleGraph, type_key: &str, method: &str) -> Option<Span> {
    let (idx, name) = split_type_key(graph, type_key)?;
    for s in &graph.modules.get(idx)?.ast.stmts {
        if let StmtKind::Struct {
            name: n, methods, ..
        } = &s.kind
            && n.as_str() == name
        {
            return methods
                .iter()
                .find(|m| m.name.as_str() == method)
                .and_then(|m| real_span(m.name_span));
        }
        if let StmtKind::Enum {
            name: n, methods, ..
        } = &s.kind
            && n.as_str() == name
        {
            return methods
                .iter()
                .find(|m| m.name.as_str() == method)
                .and_then(|m| real_span(m.name_span));
        }
    }
    None
}

/// A top-level declaration (fn, type, `let` binder, whole-module import) that `name` is in graph
/// module `idx`: a name that a `from` import binds is the declaration it names.
fn module_named_span(graph: &ModuleGraph, idx: usize, name: &str) -> Option<Span> {
    let (idx, name) = crate::resolver::declaring(graph, idx, name);
    let m = graph.modules.get(idx)?;
    for s in &m.ast.stmts {
        if let StmtKind::Fn(d) = &s.kind
            && d.name.as_str() == name
        {
            return real_span(d.name_span);
        }
        if let StmtKind::Struct {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::Enum {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::Protocol {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::TypeAlias {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::NativeStruct {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::NativeEnum {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::NativeType {
            name: n, name_span, ..
        } = &s.kind
            && n.as_str() == name
        {
            return real_span(*name_span);
        }
        if let StmtKind::Native(d) = &s.kind
            && d.name.as_str() == name
        {
            return real_span(d.name_span);
        }
        if let StmtKind::Let { target, .. } = &s.kind
            && let Some((_, span)) = target.binders().into_iter().find(|(n, _)| *n == name)
        {
            return real_span(span);
        }
        if let StmtKind::Import(imp) = &s.kind
            && let Some(span) = import_bind_span(imp, &name)
        {
            return real_span(span);
        }
    }
    None
}

/// The span of the name `name` an import binds (module alias, variant binding).
fn import_bind_span(imp: &crate::ast::Import, name: &str) -> Option<Span> {
    match imp {
        crate::ast::Import::Module {
            path,
            alias,
            name_span,
        } => {
            let bound = alias
                .as_deref()
                .or_else(|| path.last().map(String::as_str))?;
            (bound == name).then_some(*name_span)
        }
        // `declaring` has followed it.
        crate::ast::Import::From { .. } => None,
        crate::ast::Import::Variants {
            names, name_spans, ..
        } => names
            .iter()
            .zip(name_spans)
            .find(|((n, alias), _)| alias.as_deref().unwrap_or(n.as_str()) == name)
            .map(|(_, span)| *span),
    }
}

/// The start of a file-backed module (jumping to a module alias lands at the top of its file). A
/// native module has no source file, so it answers `None`.
fn module_file_span(graph: &ModuleGraph, idx: usize) -> Option<Span> {
    let m = graph.modules.get(idx)?;
    if m.native.is_some() {
        return None;
    }
    real_span(Span {
        line: 1,
        col: 1,
        file: m.file,
    })
}

/// Editor-tooling introspection (LSP member completion): what may follow the dot before the
/// placeholder member name [`PROBE_BINDER`] in the entry buffer (`xs.<placeholder>`), sorted. `None`
/// when the checker never reaches the placeholder (it sits in a comment or a string). Runs the same deps-first pass as [`hover_type`], on the front-end stack.
#[allow(dead_code)]
pub fn members_at(graph: &ModuleGraph) -> Option<Vec<Member>> {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.placeholder_probe = true;
        c.run_graph_pass(graph, false);
        c.members_result.into_inner()
    })
}

/// What a bare-name completion offers: the name, its kind (mapped to an LSP item kind), and a
/// display string (a local's inferred type, empty when there is nothing useful to show).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameHit {
    pub name: String,
    pub kind: NameKind,
    pub display: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameKind {
    Local,
    Fn,
    Type,
    Variant,
    Module,
    Keyword,
    /// A parameter of the call around the cursor, spelled `name=`.
    Label,
}

/// Editor-tooling introspection (LSP bare-name completion): the names that may replace the
/// placeholder [`PROBE_BINDER`] in the entry buffer, from the checker's own scope and module tables:
/// every visible name in an expression, only types in a type, only protocols in a bound, and the
/// parameter names in an argument. Sorted and deduped. `None` when the checker never reaches the
/// placeholder (a comment, a string, or a name being declared). Runs the same deps-first pass as
/// [`hover_type`], on the dedicated front-end stack.
#[allow(dead_code)]
pub fn names_at(graph: &ModuleGraph) -> Option<NameList> {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.placeholder_probe = true;
        c.run_graph_pass(graph, false);
        let labels = c.labels_result.into_inner();
        let list = c.names_result.into_inner();
        if labels.is_none() && list.is_none() {
            return None;
        }
        let mut list = list.unwrap_or_default();
        list.names.splice(0..0, labels.unwrap_or_default());
        Some(list)
    })
}

/// The answer of [`names_at`].
#[derive(Default)]
pub struct NameList {
    pub names: Vec<NameHit>,
    /// What the place takes; `None` where only a parameter name may stand (`f(a=1, |`).
    pub place: Option<NamePlace>,
    /// Every name bound at the place, also the ones that do not fit it (a function in a type).
    pub bound: std::collections::HashSet<String>,
}

/// One name a module exports, for auto-import.
#[derive(Debug, Clone)]
pub struct Export {
    /// The module's dotted path, as the entry's import spells it.
    pub module: String,
    pub member: Member,
    /// Whether the name is a protocol, the only type a bound takes.
    pub protocol: bool,
}

/// Editor-tooling introspection (LSP auto-import): what every module that the entry imports exports.
#[allow(dead_code)]
pub fn exports_at(graph: &ModuleGraph) -> Vec<Export> {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.run_graph_pass(graph, false);
        let entry = graph.modules.iter().find(|m| m.id == graph.entry);
        entry
            .iter()
            .flat_map(|m| &m.imports)
            // The prelude's import is one nobody wrote.
            .filter(|i| !i.span.is_nowhere())
            .filter_map(|i| {
                let home = c.module_idx_of.get(&i.target)?;
                Some((
                    module_label(&i.import),
                    *home,
                    c.module_sigs.get(&i.target)?,
                ))
            })
            .flat_map(|(module, home, sig)| {
                let c = &c;
                members::exports_of(sig)
                    .into_iter()
                    // A name that the module only imports is offered from the module that declares it,
                    // unless that one is a part internal to std.
                    .filter(move |member| {
                        let from = c.member_home(home, &member.name).0;
                        from == home
                            || crate::native::std_embed::is_internal(&graph.modules[from].label())
                    })
                    .map(move |member| Export {
                        module: module.clone(),
                        protocol: sig.protocol_defs.contains_key(&member.name),
                        member,
                    })
            })
            .collect()
    })
}

/// Editor-tooling introspection (LSP inlay hints): every call argument in the ENTRY module whose
/// declaration carries a parameter name, at the argument's 1-based source position. Runs the same
/// deps-first pass as [`hover_type`], on the dedicated front-end stack; the hints are deduped because
/// an unannotated body can be inferred more than once. Empty for a buffer that does not resolve.
#[allow(dead_code)]
pub fn inlay_hints(graph: &ModuleGraph) -> Vec<ParamHint> {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.inlay_probe = true;
        c.inlay_entry = Some(graph.entry.clone());
        c.run_graph_pass(graph, false);
        let mut hits = std::mem::take(&mut c.inlay_result);
        hits.sort_by_key(|h| (h.line, h.col));
        hits.dedup_by_key(|h| (h.line, h.col));
        hits
    })
}

/// One symbol's occurrences, for LSP find-references and rename: the declaration span every
/// occurrence resolves to, and each occurrence's own token span. `Span::file` names the module for
/// both, so the editor maps them to paths exactly as `definition` does.
pub struct References {
    /// The declaration token.
    pub decl: Span,
    /// Every occurrence, declaration included, sorted by `(file, line, col)` and deduped.
    pub hits: Vec<Span>,
}

/// Editor-tooling introspection (LSP find-references / rename): every occurrence of the symbol whose
/// token starts at the 1-based `(line, col)`, across every module of the graph. Two occurrences
/// match when they resolve to the SAME declaration span (identity, not spelling), so a shadowed
/// same-named symbol is excluded. Runs ONE deps-first pass with the definition probe armed at the
/// cursor and the references probe collecting every path/type occurrence; `None` when the cursor is
/// off a symbol or the symbol has no source declaration (a builtin).
#[allow(dead_code)]
pub fn references(graph: &ModuleGraph, line: u32, col: u32) -> Option<References> {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.definition_probe = Some((line, col));
        c.definition_entry = Some(graph.entry.clone());
        c.refs_probe = true;
        c.run_graph_pass(graph, false);
        // The cursor may sit ON a declaration: no value path exists there, so the definition probe
        // has no hit. The pass recorded every declaration name token it hoisted (or bound) for
        // exactly this case; its identity is its own span.
        let decl = match c.definition_result.take() {
            Some(hit) => resolve_definition(graph, hit)?,
            None => {
                let entry_file = graph
                    .modules
                    .iter()
                    .find(|m| m.id == graph.entry)
                    .map(|m| m.file)?;
                c.decl_spans
                    .contains(&(entry_file, line, col))
                    .then_some(Span {
                        line,
                        col,
                        file: entry_file,
                    })?
            }
        };
        let mut hits: Vec<Span> = c
            .refs_result
            .drain(..)
            .filter_map(|(anchor, hit)| {
                let d = resolve_definition(graph, hit)?;
                (d == decl).then_some(anchor.in_copy(0))
            })
            .collect();
        hits.push(decl);
        hits.retain(|h| real_span(*h).is_some());
        hits.sort_by_key(|h| (h.file, h.line, h.col));
        hits.dedup_by_key(|h| (h.file, h.line, h.col));
        Some(References { decl, hits })
    })
}

/// FFI ROOT FIX (fix4): resolve the fully-resolved, width-bearing C signature of every `extern` fn
/// in the graph, each in its DEFINING module's import/alias scope — the SINGLE resolver both backends
/// consume so every alias spelling (local chain, named-import hop, qualified hop, mixed) resolves
/// collision-proof by construction. Runs the SAME module-scoped pass as [`check_graph`] (deps-first,
/// `begin_module` / `bind_import` / `module_sigs`) but harvests the extern table and ignores type
/// errors (the error gate is `check_graph`, run separately by the CLI). The returned table is keyed
/// by `(graph module index, fn name)`.
///
/// Runs on [`crate::on_frontend_stack_scoped`]'s dedicated stack — see that fn's doc comment, and
/// `EQ_BOUNDS_MAX_IN_PROGRESS`'s doc in `checker::eq` for why this one matters: `chezzi run`/
/// `chezzi test` call this from `compiler::compile_graph`, itself called from INSIDE the VM's own
/// `VM_STACK_BYTES` thread (384 MiB) — a smaller stack than the checker's other two entry points get,
/// so the `Eq` walk this pass runs (`run_graph_pass`) needs the same 1 GiB floor they do (W7-55
/// Important-3 follow-up).
pub fn resolve_extern_signatures(graph: &ModuleGraph) -> ExternTable {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.run_graph_pass(graph, true);
        std::mem::take(&mut c.extern_sigs)
    })
}

/// Swift-style keyword arguments through a function VALUE: resolve every value call that carries
/// labels (`g(name="Bob")`) into a positional slot PERMUTATION, keyed `(graph module index, call
/// span)`. Runs the SAME deps-first checking pass as [`check_graph`] (full inference — the callee's
/// labelled `Ty::Func` must be known), but harvests the keyword table and ignores type errors (the
/// error gate is `check_graph`, run separately). Both backends consume the returned table to lower a
/// value+keyword call to a plain positional `Op::Call`, so the runtime ABI stays positional.
///
/// M24 rides the SAME pass and the SAME `harvest_keywords` licence (one extra deps-first check, not
/// two): the [`WitnessTable`] the static-witness lowering consumes comes back alongside.
///
/// W7-43 rides it too, as the third element: the [`CarrierTable`] telling the compiler which
/// lowering each `?.` carrier takes. Unlike the other two it is recorded UNCONDITIONALLY (not gated
/// on `harvest_keywords`) — a gate would be a second way for this pass and [`check_graph`] to
/// disagree about the same program.
/// TICKET-250 rides it as the last two elements: the [`HookTable`] and the [`HookCallTable`]. A
/// `.eq(x)` call typed through the `Eq` requirement is a `Hook::Eq` entry of the second, and the
/// compiler lowers it to `==`.
/// W7-49 rides it as the last element: the key CONFLICTS this pass refused to overwrite. This pass
/// discards its type errors, so a conflict cannot travel as one — the compiler turns the first into a
/// hard `CompileError`. See [`record_call_table_entry`].
/// Runs on [`crate::on_frontend_stack_scoped`]'s dedicated stack — same reason as
/// [`resolve_extern_signatures`]: this is the other checker pass `compiler::compile_graph` runs from
/// inside the VM's 384 MiB thread (W7-55 Important-3 follow-up).
pub fn resolve_call_tables(graph: &ModuleGraph) -> CallTables {
    resolve_call_tables_with(graph, true)
}

/// [`resolve_call_tables`] with the nested-fn return memo (`Checker::ret_memo`) switchable, so a test
/// can run the SAME graph both ways. Production always passes `true`.
pub(super) fn resolve_call_tables_with(graph: &ModuleGraph, memo_enabled: bool) -> CallTables {
    compile_tables_pass(graph, memo_enabled, false).1
}

/// TICKET-255 — the one checker pass `compile_graph` runs: the extern C signatures and every call table
/// together, where the compiler once ran two passes over the same graph. Production always passes
/// `true` for both flags through this entry.
pub fn resolve_compile_tables(graph: &ModuleGraph) -> (ExternTable, CallTables) {
    compile_tables_pass(graph, true, true)
}

pub(super) fn compile_tables_pass(
    graph: &ModuleGraph,
    memo_enabled: bool,
    harvest_externs: bool,
) -> (ExternTable, CallTables) {
    crate::on_frontend_stack_scoped(move || {
        let mut c = Checker::new();
        c.memo_enabled = memo_enabled;
        c.harvest_keywords = true;
        c.run_graph_pass(graph, harvest_externs);
        let externs = std::mem::take(&mut c.extern_sigs);
        let tables = (
            std::mem::take(&mut c.call_plans),
            std::mem::take(&mut c.witnesses),
            std::mem::take(&mut c.carriers),
            std::mem::take(&mut c.sum_seeds),
            std::mem::take(&mut c.ret_coerce),
            std::mem::take(&mut c.table_conflicts),
            std::mem::take(&mut c.resolutions),
            std::mem::take(&mut c.fall_off),
            std::mem::take(&mut c.wraps),
            std::mem::take(&mut c.hook_table),
            std::mem::take(&mut c.hook_calls),
            std::mem::take(&mut c.field_widths),
            std::mem::take(&mut c.listed_protocols),
            std::mem::take(&mut c.default_overrides),
            std::mem::take(&mut c.derived),
        );
        (externs, tables)
    })
}
