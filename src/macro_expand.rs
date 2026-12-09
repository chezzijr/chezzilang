//! `@macro` expansion — the compile-time runner (plan M3).
//!
//! The pipeline is resolve → **expand** → desugar → check → compile. This module is the expand step,
//! and it lives in the root crate because it EXECUTES Chezzi code: a macro fn is compiled into a
//! throwaway program and run on the existing VM (plan D5), then its returned `std.meta.Expr` is
//! decoded back into AST and spliced over the call site.
//!
//! The throwaway program is a REDUCED copy of the module graph: every user module keeps only its
//! imports and type declarations (no methods, no field/param defaults, no top-level bindings), the
//! entry module additionally keeps the fns reachable from the macro by a same-module call, and one
//! synthesized driver `fn` calls the macro and prints the wire form of its result
//! ([`std.meta` `Expr.encode`](std/meta.chz)). Std modules are kept whole (trusted library code).
//! Running it therefore executes no user top-level code and no user method.
//!
//! Sandbox (M3, syntactic): a reachable macro fn may not reference `std.io`/`std.net`/`std.os`/
//! `std.time`/`std.rand`/`std.process`/`std.fs`/`std.ffi`/`std.uuid`/`std.datetime`/`std.crypto`/
//! `std.log`/`std.request` or the universe `print`. Macros are pure; `compile_error` (a `panic`) is
//! how one reports failure. A VM fuel budget (`MACRO_FUEL`, M7) bounds a runaway macro's steps; it
//! is a hard halt, so `recover:` cannot swallow it.
//!
//! Scope: the ENTRY module is the only call site (plan D7, M12). A macro may be declared in another
//! module of the graph and imported by name (`import m from derive`, M12/D26): the runner then keeps
//! the DEFINING module's reachable fns and sandbox-checks its imports. A `MacroCall` inside a
//! non-entry user module is still refused by name, and a macro may not call another macro
//! (macro-generated macros are a non-goal).

use crate::ast::{
    Attr, Expr, ExprKind, FnDecl, Import, MacroCallInfo, MethodSig, NodeId, Param, Pattern, Quote,
    Span, Stmt, StmtKind, Type, Variadic, visit_expr_all, visit_exprs_in_block,
    visit_exprs_in_block_all,
};
use crate::base::module_id::ResolvedImport;
use crate::native::HostConfig;
use crate::resolver::{ModuleGraph, ResolveError};
use crate::vm::{on_vm_stack, run_built_entries_with_fuel};
use std::collections::{HashMap, HashSet};

/// std modules a macro may not reach, with the reason each is refused: every one observes or
/// mutates something outside the macro's own input, which makes a compile-time result depend on the
/// host. This is a PURITY guard for deterministic builds — it is not a security boundary: a macro
/// that the sandbox admits runs with the compiler's own privileges, so a vendored macro is trusted
/// code. Per-member capabilities would need purity metadata the build does not have (`native::Kind`
/// classifies execution placement), so the rule is per module. One owner: the check, the refusal
/// message and the tests all read this table.
const SANDBOXED_MODULES: &[(&str, &str)] = &[
    ("io", "reads and writes I/O"),
    ("fs", "touches the filesystem"),
    ("net", "opens network connections"),
    ("request", "makes network requests"),
    ("process", "spawns subprocesses"),
    ("os", "reads host process state"),
    ("time", "reads the clock"),
    ("datetime", "reads the clock"),
    ("rand", "draws randomness"),
    ("uuid", "draws randomness"),
    ("crypto", "can draw entropy"),
    ("ffi", "calls into foreign code"),
    ("log", "writes logs"),
];

/// VM ops one macro run may spend before the sandbox aborts it (plan M7's fuel limit). Measured:
/// the experiment's `derive_schema` costs ~1.4k ops per field (a 600-field struct fits in 1M, a
/// 700-field one does not), so the cap is set to fit thousands of fields. It is a fuse for a
/// runaway loop, not a budget to tune. The VM charges one unit per dispatched op (and per compiled
/// back-edge op), shared across the run.
const MACRO_FUEL: u64 = 10_000_000;

/// The alias the runner gives `std.meta`: a `$` name cannot be written in Chezzi source, so no
/// parameter or local of a macro can shadow the syntax constructors a lowered `@quote:` builds with
/// (plan M7 hygiene, D22).
const META_ALIAS: &str = "$meta";

/// `pub fn expand` — rewrite every `MacroCall` in `graph`'s entry module, in source order, until none
/// remain, after expanding every `@generated_by` protocol member. Runs before desugar, so the
/// spliced AST is desugared/checked like written code.
pub fn expand(graph: &mut ModuleGraph) -> Result<(), ResolveError> {
    expand_impl(graph, &mut |_| {}, false)
}

/// [`expand`] with a report sink: every expansion is rendered to source and handed to `report` as
/// one line, `<line>:<col> @<spelling> -> <source>`, in source order. `chezzi expand` prints these
/// (plan item 8). The source is the macro's own `to_source()` of the value it RETURNED, rendered
/// inside the macro's VM. It therefore shows the expansion before splice hygiene: a `$`-marked
/// binder reads `v$1` here and is spliced as `v$1$0` (see `freshen.rs`), because the rename happens
/// in Rust after the wire decode and has no Chezzi-side renderer.
pub fn expand_report(
    graph: &mut ModuleGraph,
    report: &mut dyn FnMut(&str),
) -> Result<(), ResolveError> {
    expand_impl(graph, report, true)
}

fn expand_impl(
    graph: &mut ModuleGraph,
    report: &mut dyn FnMut(&str),
    with_source: bool,
) -> Result<(), ResolveError> {
    let entry = graph.modules.len().saturating_sub(1);
    // Before anything reads the module: give its quotes an unshadowable spelling of std.meta.
    bind_meta_alias(graph, entry);
    refuse_cross_module_calls(graph, entry)?;
    refuse_nested_macros(&mut graph.modules[entry].ast.stmts)?;
    // One fresh-name counter for the whole expansion run: deterministic per compilation, unique
    // across every macro spelling and batch in it (splice hygiene, productionization item 5).
    let mut fresh = 0u32;
    // Reports are collected with their spans and emitted SORTED: expansion runs in phases
    // (generated members first, then one batch per macro spelling), so emission order is not
    // source order, and the contract is source order.
    let mut entries: Vec<(Span, String)> = Vec::new();
    expand_generated_members(graph, entry, &mut fresh, &mut entries, with_source)?;
    // Each expansion removes one call site and splices a node with no macro call in it (the wire
    // form has no macro tag), so the loop is bounded by the call sites present at the start. One
    // runner program serves EVERY call site of one macro spelling, so N sites cost one compile, not
    // N (productionization item 4).
    let mut budget = count_calls(&mut graph.modules[entry].ast.stmts) + 64;
    loop {
        let Some(name) = first_call(&mut graph.modules[entry].ast.stmts).map(|c| c.name) else {
            entries.sort_by_key(|(span, _)| (span.line, span.col));
            for (_, line) in &entries {
                report(line);
            }
            return Ok(());
        };
        let calls = calls_named(&mut graph.modules[entry].ast.stmts, &name);
        if budget < calls.len() {
            return Err(err(
                calls[0].span,
                "macro expansion did not terminate: the expansion budget was exhausted".to_string(),
            ));
        }
        budget -= calls.len();
        let m = resolve_macro(graph, entry, &name, calls[0].name_span)?;
        let jobs: Vec<Job> = calls
            .iter()
            .map(|c| Job {
                span: c.span,
                args: quote_args(&c.args),
            })
            .collect();
        let driver = format!("$macro_batch_{}", calls[0].id.0);
        let values = run_batch(
            graph,
            entry,
            &m,
            &name,
            calls[0].name_span,
            &jobs,
            &driver,
            &mut fresh,
            with_source,
        )?;
        for (call, (value, source)) in calls.iter().zip(values) {
            if !source.is_empty() {
                entries.push((
                    call.span,
                    format!(
                        "{}:{} @{} -> {}",
                        call.span.line, call.span.col, name, source
                    ),
                ));
            }
            replace_by_id(&mut graph.modules[entry].ast.stmts, call.id, value);
        }
    }
}

/// Resolve `entry` and expand its macros (resolve → expand → desugar). The CLI's one builder.
pub fn build_graph(
    entry: &std::path::Path,
    entry_source: Option<String>,
    root: Option<std::path::PathBuf>,
    packages: Option<crate::resolver::PackageSet>,
) -> Result<ModuleGraph, ResolveError> {
    build_graph_report(entry, entry_source, root, packages, &mut |_| {})
}

/// [`build_graph`] with an expansion report sink (see [`expand_report`]).
pub fn build_graph_report(
    entry: &std::path::Path,
    entry_source: Option<String>,
    root: Option<std::path::PathBuf>,
    packages: Option<crate::resolver::PackageSet>,
    report: &mut dyn FnMut(&str),
) -> Result<ModuleGraph, ResolveError> {
    let mut run = |g: &mut ModuleGraph| expand_report(g, report);
    crate::resolver::build_graph_with_expander(entry, entry_source, root, packages, &mut run)
}

/// Resolve, expand, then compile `entry` — the `chezzi run FILE` path.
pub fn compile_entry(
    entry: &std::path::Path,
    root: Option<std::path::PathBuf>,
    packages: Option<crate::resolver::PackageSet>,
) -> Result<crate::base::op::Program, crate::base::op::CompileError> {
    let graph = build_graph(entry, None, root, packages).map_err(|e| crate::base::op::CompileError {
        message: e.message,
        span: e.span,
    })?;
    crate::compiler::compile_graph(&graph)
}

/// A `MacroCall` in a module other than the entry cannot be expanded (plan D7: the entry is the only
/// call site). Refuse it by name at its own span instead of letting the compiler hit an unknown node.
fn refuse_cross_module_calls(graph: &mut ModuleGraph, entry: usize) -> Result<(), ResolveError> {
    for (idx, module) in graph.modules.iter_mut().enumerate() {
        if idx == entry || module.is_std() {
            continue;
        }
        if let Some(call) = first_call(&mut module.ast.stmts) {
            return Err(err(
                call.span,
                "`@macro` expansion is entry-only in this build: a macro call must live in the \
                 entry module (a macro DECLARED in another module is imported by name)"
                    .to_string(),
            ));
        }
        if let Some(g) = marked_members(&module.ast.stmts)?.first() {
            return Err(err(
                g.attr_span,
                "`@generated_by` expansion is entry-only in this build: the marked protocol must \
                 live in the entry module"
                    .to_string(),
            ));
        }
    }
    Ok(())
}

/// A macro's own body may not call a macro: the runner would need to expand the inner call first,
/// which is macro-generated macros (a stated non-goal).
fn refuse_nested_macros(stmts: &mut [Stmt]) -> Result<(), ResolveError> {
    for stmt in stmts.iter_mut() {
        if let StmtKind::Fn(decl) = &mut stmt.kind
            && decl.attrs.iter().any(|a| a.name == "macro")
            && let Some(inner) = first_call(&mut decl.body)
        {
            return Err(err(
                inner.span,
                format!(
                    "a macro may not call another macro (`@{}`); macro-generated macros are out of                      scope",
                    inner.name
                ),
            ));
        }
    }
    Ok(())
}

/// The first `MacroCall` in source order, cloned out of the tree.
fn first_call(stmts: &mut [Stmt]) -> Option<MacroCallInfo> {
    let mut found = None;
    visit_exprs_in_block(stmts, &mut |e| {
        if let ExprKind::MacroCall {
            name,
            name_span,
            args,
        } = &e.kind
        {
            found = Some(MacroCallInfo {
                id: e.id,
                name: name.clone(),
                name_span: *name_span,
                args: args.clone(),
                span: e.span,
            });
            false
        } else {
            true
        }
    });
    found
}

/// How many `MacroCall` nodes the tree holds.
fn count_calls(stmts: &mut [Stmt]) -> usize {
    let mut n = 0;
    visit_exprs_in_block(stmts, &mut |e| {
        if matches!(e.kind, ExprKind::MacroCall { .. }) {
            n += 1;
        }
        true
    });
    n
}

/// Every `MacroCall` named `name`, in source order, cloned out of the tree.
fn calls_named(stmts: &mut [Stmt], name: &str) -> Vec<MacroCallInfo> {
    let mut found = Vec::new();
    visit_exprs_in_block(stmts, &mut |e| {
        if let ExprKind::MacroCall {
            name: n,
            name_span,
            args,
        } = &e.kind
            && n == name
        {
            found.push(MacroCallInfo {
                id: e.id,
                name: n.clone(),
                name_span: *name_span,
                args: args.clone(),
                span: e.span,
            });
        }
        true
    });
    found
}

/// Replace the expression whose id is `id` with `value`.
fn replace_by_id(stmts: &mut [Stmt], id: NodeId, value: Expr) -> bool {
    let mut done = false;
    visit_exprs_in_block(stmts, &mut |e| {
        // `NodeId`'s `PartialEq` is deliberately ALWAYS true (equality-neutral AST), so compare the
        // raw id: `e.id == id` would replace the first expression visited, not the call.
        if e.id.0 == id.0 {
            *e = value.clone();
            done = true;
            false
        } else {
            true
        }
    });
    done
}

// ----- generated members: `@generated_by` -----------------------------------------------

/// One marked protocol member to derive: its protocol, the protocol's type-parameter names, the
/// signature, the macro, and the span of the `@generated_by` attribute.
struct GenMember {
    protocol: String,
    type_params: Vec<String>,
    sig: MethodSig,
    macro_name: String,
    attr_span: Span,
}

/// The module's `std.meta` spellings, resolved on demand: a job only needs the constructors it
/// actually builds (a fieldless struct never builds a `Field`).
struct MetaNames<'a> {
    stmts: &'a [Stmt],
    span: Span,
}

/// Which declaration a generated-member job derives for.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Target {
    Struct(usize),
    Enum(usize),
}

/// Expand every `@generated_by(m)` protocol member.
///
/// For each struct in the entry module that lists the protocol and has no method of the
/// member's name, `m` runs with the member signature and the struct item as `std.meta` values.
/// The expression it returns becomes the body of a real method on the struct, so the checker
/// sees an ordinary implementation and the protocol conformance is unchanged. A user-written
/// method of the same name wins (plan D8). Only a directly listed protocol triggers; the parent
/// chain is a productionization item.
fn expand_generated_members(
    graph: &mut ModuleGraph,
    entry: usize,
    fresh: &mut u32,
    entries: &mut Vec<(Span, String)>,
    with_source: bool,
) -> Result<(), ResolveError> {
    let marked = marked_members(&graph.modules[entry].ast.stmts)?;
    if marked.is_empty() {
        return Ok(());
    }
    // Plan the jobs: a struct or enum that lists the protocol and lacks the member. The first
    // marked member of a name wins, so two protocols cannot both splice the same method.
    let mut jobs: Vec<(Target, usize)> = Vec::new();
    let mut planned: HashSet<(Target, String)> = HashSet::new();
    for (idx, stmt) in graph.modules[entry].ast.stmts.iter().enumerate() {
        let (target, protocols, methods) = match &stmt.kind {
            StmtKind::Struct {
                protocols, methods, ..
            } => (Target::Struct(idx), protocols, methods),
            StmtKind::Enum {
                protocols, methods, ..
            } => (Target::Enum(idx), protocols, methods),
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
            | StmtKind::Pass
            | StmtKind::Import(_)
            | StmtKind::Extern { .. }
            | StmtKind::Native(_)
            | StmtKind::NativeStruct { .. }
            | StmtKind::NativeEnum { .. }
            | StmtKind::NativeType { .. }
            | StmtKind::Assert { .. }
            | StmtKind::Expr(_) => continue,
        };
        for (j, g) in marked.iter().enumerate() {
            if !lists_protocol(protocols, &g.protocol) {
                continue;
            }
            if methods.iter().any(|m| m.name == g.sig.name) {
                continue;
            }
            if !g.type_params.is_empty() {
                return Err(err(
                    g.sig.name_span,
                    format!(
                        "`@generated_by` does not support the generic protocol `{}` yet: its \
                         generated signature would carry unbound type parameters",
                        g.protocol
                    ),
                ));
            }
            let key = match target {
                Target::Struct(i) => (Target::Struct(i), g.sig.name.clone()),
                Target::Enum(i) => (Target::Enum(i), g.sig.name.clone()),
            };
            if planned.insert(key) {
                jobs.push((target, j));
            }
        }
    }
    if jobs.is_empty() {
        return Ok(());
    }
    // Run every job against the untouched graph first: running borrows the graph, so the item
    // cannot be mutated while its macro runs. Splice after all runs. Jobs that use the SAME derive
    // macro share one runner program (productionization item 4), so a 3-member derive is one compile.
    let generated: Vec<(Target, FnDecl)> = {
        let names = MetaNames {
            stmts: &graph.modules[entry].ast.stmts,
            span: marked[0].sig.name_span,
        };
        struct Plan {
            target: Target,
            marked: usize,
            sig: Expr,
            item: Expr,
            driver: String,
        }
        let mut plans: Vec<Plan> = Vec::new();
        for (target, j) in jobs {
            let g = &marked[j];
            let item = match target {
                Target::Struct(idx) => {
                    let (name, fields, span) = struct_decl(&graph.modules[entry], idx);
                    let view = struct_view(&name, &fields, span, &names)?;
                    names.item("Struct", view, span)?
                }
                Target::Enum(idx) => {
                    let (name, variants, span) = enum_decl(&graph.modules[entry], idx);
                    let view = enum_view(&name, &variants, span, &names)?;
                    names.item("Enum", view, span)?
                }
            };
            let sig = member_view(&g.sig, &names)?;
            plans.push(Plan {
                target,
                marked: j,
                sig,
                item,
                driver: format!("$macro_gen_{}_{}", driver_tag(target), g.sig.name),
            });
        }
        // Group by the macro's spelling, first-seen order, so results pair back by plan index.
        let mut groups: Vec<(String, Vec<usize>)> = Vec::new();
        for (i, p) in plans.iter().enumerate() {
            let name = marked[p.marked].macro_name.clone();
            match groups.iter_mut().find(|(n, _)| *n == name) {
                Some((_, idxs)) => idxs.push(i),
                None => groups.push((name, vec![i])),
            }
        }
        let mut bodies: Vec<Option<Expr>> = vec![None; plans.len()];
        for (name, idxs) in groups {
            let first = &plans[idxs[0]];
            let g0 = &marked[first.marked];
            let m = resolve_macro(graph, entry, &name, g0.sig.name_span)?;
            let batch: Vec<Job> = idxs
                .iter()
                .map(|&i| Job {
                    span: marked[plans[i].marked].sig.name_span,
                    args: vec![plans[i].sig.clone(), plans[i].item.clone()],
                })
                .collect();
            let values = run_batch(
                graph,
                entry,
                &m,
                &name,
                g0.sig.name_span,
                &batch,
                &first.driver,
                fresh,
                with_source,
            )?;
            for (&i, (body, source)) in idxs.iter().zip(values) {
                if !source.is_empty() {
                    let at = &marked[plans[i].marked];
                    entries.push((
                        at.sig.name_span,
                        format!(
                            "{}:{} @generated_by({}) {} -> {}",
                            at.sig.name_span.line, at.sig.name_span.col, name, at.sig.name, source
                        ),
                    ));
                }
                bodies[i] = Some(body);
            }
        }
        plans
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let body = bodies[i].take().expect("every plan produced a body");
                (p.target, generated_method(&marked[p.marked].sig, body))
            })
            .collect()
    };
    for (target, decl) in generated {
        match target {
            Target::Struct(idx) => {
                if let StmtKind::Struct { methods, .. } =
                    &mut graph.modules[entry].ast.stmts[idx].kind
                {
                    methods.push(decl);
                }
            }
            Target::Enum(idx) => {
                if let StmtKind::Enum { methods, .. } =
                    &mut graph.modules[entry].ast.stmts[idx].kind
                {
                    methods.push(decl);
                }
            }
        }
    }
    Ok(())
}

fn driver_tag(target: Target) -> String {
    match target {
        Target::Struct(i) => format!("s{i}"),
        Target::Enum(i) => format!("e{i}"),
    }
}

fn struct_decl(
    module: &crate::resolver::LoadedModule,
    idx: usize,
) -> (String, Vec<crate::ast::Field>, Span) {
    let StmtKind::Struct {
        name,
        fields,
        name_span,
        ..
    } = &module.ast.stmts[idx].kind
    else {
        unreachable!("a struct job holds a struct index")
    };
    (name.clone(), fields.clone(), *name_span)
}

fn enum_decl(
    module: &crate::resolver::LoadedModule,
    idx: usize,
) -> (String, Vec<crate::ast::Variant>, Span) {
    let StmtKind::Enum {
        name,
        variants,
        name_span,
        ..
    } = &module.ast.stmts[idx].kind
    else {
        unreachable!("an enum job holds an enum index")
    };
    (name.clone(), variants.clone(), *name_span)
}

/// The `@generated_by` members a module's protocol declarations mark.
fn marked_members(stmts: &[Stmt]) -> Result<Vec<GenMember>, ResolveError> {
    let mut marked = Vec::new();
    for stmt in stmts {
        let StmtKind::Protocol {
            name,
            type_params,
            methods,
            ..
        } = &stmt.kind
        else {
            continue;
        };
        for m in methods {
            let mut generated = m.attrs.iter().filter(|a| a.name == "generated_by");
            let Some(attr) = generated.next() else {
                continue;
            };
            // One body per member: two macros would race to splice the same method, and "first
            // wins" made the result depend on attribute order.
            if let Some(second) = generated.next() {
                return Err(err(
                    second.span,
                    format!(
                        "`@generated_by` is written once per member: `{}` already has one",
                        m.name
                    ),
                ));
            }
            marked.push(GenMember {
                protocol: name.clone(),
                type_params: type_params.iter().map(|t| t.name.clone()).collect(),
                sig: m.clone(),
                macro_name: generated_macro_name(attr)?,
                attr_span: attr.span,
            });
        }
    }
    Ok(marked)
}

/// The macro named by `@generated_by(m)`: exactly one bare name.
fn generated_macro_name(attr: &Attr) -> Result<String, ResolveError> {
    match attr.args.as_slice() {
        [] => Err(err(
            attr.name_span,
            "`@generated_by` needs a macro name: `@generated_by(derive_x)`".to_string(),
        )),
        [arg] => {
            if let ExprKind::Ident(n) = &arg.kind {
                Ok(n.clone())
            } else {
                Err(err(
                    arg.span,
                    "`@generated_by` takes a bare macro name (`@generated_by(derive_x)`); import a \
                     macro from another module by name to use it here"
                        .to_string(),
                ))
            }
        }
        _ => Err(err(
            attr.span,
            "`@generated_by` takes exactly one macro name".to_string(),
        )),
    }
}

/// Does a type's protocol list name the entry module's `name`?
///
/// Only the exact source spelling matches. A module-qualified `lib.P` is another module's protocol
/// (the checker resolves it through the import, `src/checker/setup.rs`), and parent-protocol
/// triggering is a productionization item.
fn lists_protocol(protocols: &[crate::ast::ListedProtocol], name: &str) -> bool {
    protocols.iter().any(|p| p.bound.name == name)
}

impl<'a> MetaNames<'a> {
    /// This module's spelling of one `std.meta` member, or a resolve error naming the import.
    fn get(&self, member: &str) -> Result<String, ResolveError> {
        crate::desugar::meta_member_name(self.stmts, member).ok_or_else(|| {
            err(
                self.span,
                format!(
                    "`@generated_by` needs `{member}` from `std.meta`: add `import std.meta` \
                     (or import `{member}` from std.meta) to this module"
                ),
            )
        })
    }

    /// Wrap a concrete view as `Item.Struct(view)` / `Item.Enum(view)`.
    ///
    /// Deliberately a VARIANT CONSTRUCTOR, not a call to a helper fn in `std.meta`: a synthesized
    /// call to a module FUNCTION in the driver node compiles as a module-member read (the checker
    /// records `ModuleMember`, and no module object holds a fn), so it would fault at run time with
    /// "None is not callable". A variant constructor resolves structurally, like `Struct(...)`.
    /// [`runner_module`] guarantees the bare `Item` binding.
    fn item(&self, variant: &str, view: Expr, span: Span) -> Result<Expr, ResolveError> {
        if !binds_bare_meta(self.stmts, "Item") {
            return Err(err(
                self.span,
                "a `@generated_by` macro that takes `Item` must import it: add `import Item from \
                 std.meta` to this module"
                    .to_string(),
            ));
        }
        Ok(ctor(&format!("Item.{variant}"), vec![view], span))
    }
}

/// Does the module bind `member` as a BARE name from `std.meta` (`import Item from std.meta`)? A
/// module import (`import std.meta`) gives only the qualified `${prefix}.Item`, which the driver
/// cannot use for a variant path.
fn binds_bare_meta(stmts: &[Stmt], member: &str) -> bool {
    stmts.iter().any(|s| {
        matches!(
            &s.kind,
            StmtKind::Import(Import::From { path, names, .. })
                if path == &["std".to_string(), "meta".to_string()]
                    && names.iter().any(|(n, a)| n == member && a.is_none())
        )
    })
}

/// `std.meta.Struct(name, [fields], span)` for a struct declaration.
fn struct_view(
    name: &str,
    fields: &[crate::ast::Field],
    span: Span,
    names: &MetaNames,
) -> Result<Expr, ResolveError> {
    let mut field_values = Vec::with_capacity(fields.len());
    for f in fields {
        // `Field` is only spelled when a field is actually built.
        let field = names.get("Field")?;
        let ty = type_expr(&f.ty, f.name_span, names)?;
        field_values.push(ctor(
            &field,
            vec![
                str_lit(&f.name, f.name_span),
                ty,
                attr_list(&f.attrs, f.name_span, names)?,
                span_value(f.name_span, names)?,
            ],
            f.name_span,
        ));
    }
    let list = Expr::new(ExprKind::List(field_values, None), span);
    let strukt = names.get("Struct")?;
    Ok(ctor(
        &strukt,
        vec![str_lit(name, span), list, span_value(span, names)?],
        span,
    ))
}

/// `std.meta.Enum(name, [variants], span)` for an enum declaration.
fn enum_view(
    name: &str,
    variants: &[crate::ast::Variant],
    span: Span,
    names: &MetaNames,
) -> Result<Expr, ResolveError> {
    let mut variant_values = Vec::with_capacity(variants.len());
    for v in variants {
        let mut payload = Vec::with_capacity(v.payload.len());
        for t in &v.payload {
            payload.push(type_expr(t, v.name_span, names)?);
        }
        let payload = Expr::new(ExprKind::List(payload, None), v.name_span);
        let variant = names.get("Variant")?;
        variant_values.push(ctor(
            &variant,
            vec![
                str_lit(&v.name, v.name_span),
                payload,
                attr_list(&v.attrs, v.name_span, names)?,
                span_value(v.name_span, names)?,
            ],
            v.name_span,
        ));
    }
    let list = Expr::new(ExprKind::List(variant_values, None), span);
    let enm = names.get("Enum")?;
    Ok(ctor(
        &enm,
        vec![str_lit(name, span), list, span_value(span, names)?],
        span,
    ))
}

/// `[Attr(name, [args…]), …]`; each arg's text comes from `(<@quote: arg>).to_source()`.
fn attr_list(attrs: &[Attr], span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    let mut values = Vec::with_capacity(attrs.len());
    for a in attrs {
        let args: Vec<Expr> = a.args.iter().map(|arg| to_source_call(arg, span)).collect();
        let list = Expr::new(ExprKind::List(args, None), a.name_span);
        values.push(ctor(
            &names.get("Attr")?,
            vec![str_lit(&a.name, a.name_span), list],
            span,
        ));
    }
    Ok(Expr::new(ExprKind::List(values, None), span))
}

fn to_source_call(arg: &Expr, span: Span) -> Expr {
    let quoted = quote_args(std::slice::from_ref(arg)).remove(0);
    let callee = Expr::new(
        ExprKind::Field {
            obj: Box::new(quoted),
            name: "to_source".to_string(),
            name_span: span,
        },
        span,
    );
    Expr::new(
        ExprKind::Call {
            callee: Box::new(callee),
            args: Vec::new(),
            named: Vec::new(),
            type_args: Vec::new(),
            bracket: None,
        },
        span,
    )
}

/// `std.meta.Member(name, [params], ret, span)` for a protocol member signature.
fn member_view(sig: &MethodSig, names: &MetaNames) -> Result<Expr, ResolveError> {
    let mut params = Vec::with_capacity(sig.params.len());
    for p in &sig.params {
        let param = names.get("Param")?;
        params.push(ctor(
            &param,
            vec![
                str_lit(&p.name, p.name_span),
                type_expr_opt(p.ty.as_ref(), p.name_span, names)?,
                span_value(p.name_span, names)?,
            ],
            p.name_span,
        ));
    }
    let params = Expr::new(ExprKind::List(params, None), sig.name_span);
    let ret = type_expr_opt(sig.ret.as_ref(), sig.name_span, names)?;
    let member = names.get("Member")?;
    Ok(ctor(
        &member,
        vec![
            str_lit(&sig.name, sig.name_span),
            params,
            ret,
            span_value(sig.name_span, names)?,
        ],
        sig.name_span,
    ))
}

fn type_expr(t: &Type, span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    let text = type_source(t);
    let ty = names.get("TypeExpr")?;
    Ok(ctor(
        &ty,
        vec![str_lit(&text, span), span_value(span, names)?],
        span,
    ))
}

fn type_expr_opt(t: Option<&Type>, span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    match t {
        Some(t) => type_expr(t, span, names),
        // A member with no return type is void: spell it as the void type, like `Type::Nil`.
        None => {
            let ty = names.get("TypeExpr")?;
            Ok(ctor(
                &ty,
                vec![str_lit("None", span), span_value(span, names)?],
                span,
            ))
        }
    }
}

/// The method a `@generated_by` member becomes: the protocol's own signature with the macro's
/// expression as its body. A void member evaluates the expression as a statement; every other
/// member returns it.
fn generated_method(sig: &MethodSig, body: Expr) -> FnDecl {
    let span = sig.name_span;
    let stmt = match sig.ret {
        Some(_) => Stmt {
            kind: StmtKind::Return(Some(body)),
            span,
        },
        None => Stmt {
            kind: StmtKind::Expr(body),
            span,
        },
    };
    FnDecl {
        name: sig.name.clone(),
        attrs: Vec::new(),
        name_span: span,
        type_params: Vec::new(),
        where_bounds: Vec::new(),
        params: sig.params.clone(),
        ret: sig.ret.clone(),
        body: vec![stmt],
        is_generator: false,
        is_test: false,
        inline_expr_body: false,
        doc: None,
    }
}

// ----- rendering views to std.meta constructor calls ---------------------------------------

/// `a.b.c(args)`.
fn ctor(path: &str, args: Vec<Expr>, span: Span) -> Expr {
    Expr::new(
        ExprKind::Call {
            callee: Box::new(dotted(path, span)),
            args,
            named: Vec::new(),
            type_args: Vec::new(),
            bracket: None,
        },
        span,
    )
}

/// `a.b.c` as the `Field` chain every name walker already understands.
fn dotted(path: &str, span: Span) -> Expr {
    let mut parts = path.split('.');
    let first = parts.next().unwrap_or(path);
    let mut e = Expr::new(ExprKind::Ident(first.to_string()), span);
    for part in parts {
        e = Expr::new(
            ExprKind::Field {
                obj: Box::new(e),
                name: part.to_string(),
                name_span: span,
            },
            span,
        );
    }
    e
}

fn str_lit(s: &str, span: Span) -> Expr {
    Expr::new(ExprKind::Str(s.to_string()), span)
}

fn int_lit(n: i64, span: Span) -> Expr {
    Expr::new(ExprKind::Int(n), span)
}

fn span_value(span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    let span_ty = names.get("Span")?;
    Ok(ctor(
        &span_ty,
        vec![
            int_lit(i64::from(span.line), span),
            int_lit(i64::from(span.col), span),
        ],
        span,
    ))
}

/// A type annotation as source text (the `TypeExpr` view's payload).
fn type_source(t: &Type) -> String {
    match t {
        Type::Named { name, .. } => name.clone(),
        Type::Qualified { module, name, args } => {
            let head = format!("{module}.{name}");
            if args.is_empty() {
                head
            } else {
                format!("{head}[{}]", type_list(args))
            }
        }
        // `T?` / `T!` / `T!E` are stored as the private carriers `$Option` / `$Result`; print the
        // surface spelling a user wrote and the parser reads back.
        Type::Generic(head, args, _)
            if crate::ast::unprivate(head) == "Option" && args.len() == 1 =>
        {
            format!("{}?", postfix_base(&args[0]))
        }
        Type::Generic(head, args, _)
            if crate::ast::unprivate(head) == "Result" && args.len() == 1 =>
        {
            format!("{}!", postfix_base(&args[0]))
        }
        Type::Generic(head, args, _)
            if crate::ast::unprivate(head) == "Result" && args.len() == 2 =>
        {
            format!("{}!{}", postfix_base(&args[0]), type_source(&args[1]))
        }
        Type::Generic(head, args, _) => format!("{head}[{}]", type_list(args)),
        Type::Func {
            params,
            ret,
            labels,
            variadic,
        } => {
            let mut parts: Vec<String> = params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let text = type_source(p);
                    match labels.get(i).and_then(|l| l.as_ref()) {
                        Some(label) => format!("{label}: {text}"),
                        None => text,
                    }
                })
                .collect();
            match variadic {
                Variadic::No => {}
                Variadic::Pack => {
                    if let Some(last) = parts.last_mut() {
                        *last = format!("...{last}");
                    }
                }
                Variadic::C => parts.push("...".to_string()),
            }
            format!("fn({}) -> {}", parts.join(", "), type_source(ret))
        }
        Type::Tuple(ts) => format!("({})", type_list(ts)),
        Type::Nil(_) => "None".to_string(),
    }
}

/// A type in the operand position of a postfix `?`/`!`: a func or tuple needs parentheses to keep
/// the postfix outside it.
fn postfix_base(t: &Type) -> String {
    match t {
        Type::Func { .. } | Type::Tuple(_) => format!("({})", type_source(t)),
        Type::Named { .. } | Type::Qualified { .. } | Type::Generic(..) | Type::Nil(_) => {
            type_source(t)
        }
    }
}

fn type_list(ts: &[Type]) -> String {
    ts.iter().map(type_source).collect::<Vec<_>>().join(", ")
}

// ----- running one macro ---------------------------------------------------------------

/// Where a macro name resolves to: the module that DECLARES it, and the declared fn name (an aliased
/// import binds a different name than the declaration, `import double as twice from lib`).
struct MacroRef {
    home: usize,
    decl_name: String,
}

/// Resolve `name` (the spelling at the call site) to its declaring module.
///
/// A same-module top-level fn wins, because a module's own declaration shadows an import. Otherwise
/// the name must be bound by a `from`-import whose target module declares it; cross-module expansion
/// is allowed only at the ENTRY site, which `refuse_cross_module_calls` has already enforced.
fn resolve_macro(
    graph: &ModuleGraph,
    entry: usize,
    name: &str,
    span: Span,
) -> Result<MacroRef, ResolveError> {
    if declares_fn(&graph.modules[entry].ast.stmts, name) {
        return Ok(MacroRef {
            home: entry,
            decl_name: name.to_string(),
        });
    }
    for ri in &graph.modules[entry].imports {
        let Import::From { names, .. } = &ri.import else {
            continue;
        };
        let Some((member, _)) = names
            .iter()
            .find(|(n, alias)| alias.as_deref().unwrap_or(n.as_str()) == name)
        else {
            continue;
        };
        let Some(home) = graph.modules.iter().position(|m| m.id == ri.target) else {
            continue;
        };
        return Ok(MacroRef {
            home,
            decl_name: member.clone(),
        });
    }
    Err(err(
        span,
        format!(
            "unknown macro `@{name}`: no top-level fn `{name}` in this module or in a module it \
             imports by name"
        ),
    ))
}

/// Does the module declare a top-level fn `name`?
fn declares_fn(stmts: &[Stmt], name: &str) -> bool {
    stmts
        .iter()
        .any(|s| matches!(&s.kind, StmtKind::Fn(d) if d.name == name))
}

/// One expansion job: a call site, or a `@generated_by` member, with its arguments already built as
/// `std.meta` values. `span` is where a decode or run fault is reported.
struct Job {
    span: Span,
    args: Vec<Expr>,
}

/// A `@macro` call's arguments are source expressions: each is captured as a syntax value by wrapping
/// it in a quotation that the call site's module lowers, so a spliced hole keeps the caller's span.
fn quote_args(args: &[Expr]) -> Vec<Expr> {
    args.iter()
        .map(|arg| {
            Expr::new(
                ExprKind::Quote(Box::new(Quote {
                    body: vec![Stmt {
                        kind: StmtKind::Expr(arg.clone()),
                        span: arg.span,
                    }],
                    span: arg.span,
                })),
                arg.span,
            )
        })
        .collect()
}

/// Run macro `m` once per job in ONE runner program and decode every result, in job order.
///
/// Compiling the reduced graph and starting a VM is ~12 ms of a ~16 ms call site, so N call sites of
/// one macro share one compile (productionization item 4). Each job's arguments are embedded in the
/// driver, so jobs must belong to the same macro spelling.
#[allow(clippy::too_many_arguments)]
fn run_batch(
    graph: &ModuleGraph,
    entry: usize,
    m: &MacroRef,
    call_name: &str,
    name_span: Span,
    jobs: &[Job],
    driver: &str,
    fresh: &mut u32,
    with_source: bool,
) -> Result<Vec<(Expr, String)>, ResolveError> {
    let home = m.home;
    let driver = driver.to_string();
    let mut runner = graph.clone();
    // One driver fn per job: the program is compiled once, then each driver runs in a FRESH VM, so a
    // call site keeps its own module state and its own fuel budget.
    let drivers: Vec<String> = (0..jobs.len()).map(|k| format!("{driver}_{k}")).collect();
    // A quote in the DEFINING module lowers through that module's own `std.meta` spelling; bind the
    // unshadowable alias there too, so an import alias or a local cannot break it (D22).
    bind_meta_alias(&mut runner, home);
    let table = protocols(&runner);
    let stmts = std::mem::take(&mut runner.modules[home].ast.stmts);
    let label = runner.modules[home].label();
    find_macro(&stmts, &m.decl_name, call_name, name_span, &label)?;
    let kept = reachable(&stmts, &m.decl_name);
    sandbox_check(&stmts, &kept)?;
    let spots: Vec<(Span, Vec<Expr>)> = jobs.iter().map(|j| (j.span, j.args.clone())).collect();
    // The CHECK graph keeps declarations as written: only methods a protocol requires are retained
    // (so the method-less sandbox still refuses a helper calling a user method) and their bodies are
    // stubbed. The RUN graph, built after the check, clears every method.
    let mut kept_home = None;
    if home == entry {
        let mut reduced = check_reduce(stmts, &kept, &table);
        refuse_nested_calls(&mut reduced)?;
        reduced.extend(driver_stmts(call_name, &spots, &driver, with_source));
        runner.modules[entry].ast.stmts = reduced;
    } else {
        // A non-entry home keeps every DECLARATION for the check (the entry's `from`-import still
        // names its members, so dropping them would report "has no member") but is reduced like the
        // entry: types lose non-required methods and field defaults, unreached fn bodies are stubbed.
        let imported = imported_from(&runner, entry, home);
        let reduced = check_reduce_home(stmts, &kept, &table, &imported);
        runner.modules[home].ast.stmts = reduced;
        let entry_stmts = std::mem::take(&mut runner.modules[entry].ast.stmts);
        let mut entry_out = check_reduce(entry_stmts, &Kept::default(), &table);
        entry_out.extend(driver_stmts(call_name, &spots, &driver, with_source));
        runner.modules[entry].ast.stmts = entry_out;
        kept_home = Some(kept);
    }
    bind_meta_alias(&mut runner, entry);
    let call_span = jobs.first().map(|j| j.span).unwrap_or(name_span);
    crate::desugar::run(&mut runner).map_err(|e| {
        // Keep the offending node's span (an argument's closure, a helper's quote), which is what
        // makes a batched failure point at the right site; a synthesized span falls back to the call.
        let span = if e.span.line == 0 && e.span.col == 0 {
            call_span
        } else {
            e.span
        };
        let mut d = err(span, e.message);
        if d.span.file != runner.modules[entry].file {
            d.path = Some(runner.modules[home].id.0.clone());
            d.module = Some(runner.modules[home].label());
        }
        d
    })?;
    // `compile_graph` assumes a checked graph: an undefined name or a type error in a helper used to
    // panic the compiler or carry a bad value into the wire decode. Errors in the macro's own module
    // win, so a diagnostic points at the user's helper, not at synthesized runner code.
    if let Err(errs) = crate::checker::check_graph(&runner) {
        let home_file = runner.modules[home].file;
        let first = errs
            .iter()
            .find(|e| e.span.file == home_file)
            .unwrap_or(&errs[0]);
        let mut e = err(first.span, first.message.clone());
        // A span in ANOTHER module than the entry is meaningless without its file name.
        if home != entry && first.span.file == home_file {
            e.path = Some(runner.modules[home].id.0.clone());
            e.module = Some(runner.modules[home].label());
        }
        return Err(e);
    }
    run_reduce(&mut runner, entry, home, &drivers, kept_home.as_ref());
    // One compile, one fresh VM per driver: each site keeps the 10M-step budget and its own module
    // state, exactly as the pre-batch runner did.
    let runs = run_runners(&runner, &drivers, MACRO_FUEL).map_err(|message| {
        err(
            call_span,
            format!("macro `@{call_name}` failed while running: {message}"),
        )
    })?;
    let mut out = Vec::with_capacity(jobs.len());
    for (job, run) in jobs.iter().zip(runs) {
        if let Some(message) = run.failure {
            // A deliberate `compile_error(msg, span)` carries the span it named in the panic text; a
            // real panic or a sandbox abort is reported at this job's invocation.
            return match compile_error_at(&message, job.span) {
                Some((at, msg)) => Err(err(at, msg)),
                None => Err(err(
                    job.span,
                    format!("macro `@{call_name}` failed while running: {message}"),
                )),
            };
        }
        // The driver prints the rendered source, then the wire form; the decoder reads the LAST
        // non-empty line and the one before it is the expansion report.
        let lines: Vec<&str> = run
            .stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        let Some((line, source)) = lines.split_last() else {
            return Err(err(
                job.span,
                format!("macro `@{call_name}` returned no value"),
            ));
        };
        let mut decoded = decode(line, job.span, call_name).map_err(|m| err(job.span, m))?;
        // Macro-built binders are freshened before splicing, so they cannot capture call-site
        // names (productionization item 5; see `freshen.rs`).
        freshen::freshen_binders(&mut decoded, fresh);
        out.push((decoded, source.join("\n")));
    }
    Ok(out)
}

/// Bind `std.meta` under [`META_ALIAS`] in `module`, when it has a `@quote:` to lower (or a macro call
/// whose argument quotes are lowered there).
///
/// A lowered quote spells its constructors with this module's `std.meta` import, and a parameter or
/// local named `Expr`, `Span`, `ExprKind`, `std` or `meta` would shadow it, making the quote build
/// from the wrong value. `$meta` is unspellable in Chezzi source, so nothing can shadow it. The
/// alias is prepended (the first matching import wins) and paired with the resolved import the
/// checker binds names from. The macro runner inherits it: its module is a clone of this one.
fn bind_meta_alias(graph: &mut ModuleGraph, module: usize) {
    if graph.modules[module].ast.stmts.iter().any(|s| {
        matches!(&s.kind, StmtKind::Import(Import::Module { alias: Some(a), .. }) if a == META_ALIAS)
    }) {
        return;
    }
    // A quote spells the constructors. A macro CALL also does, indirectly: each argument is captured
    // by wrapping it in a synthesized `@quote:`, and that wrapper is lowered HERE, in the call site's
    // module. A `@generated_by` member needs nothing: its arguments are compiler-built views and the
    // result is decoded AST data.
    if !contains_quote(&mut graph.modules[module].ast.stmts)
        && !contains_call(&mut graph.modules[module].ast.stmts)
    {
        return;
    }
    let Some(meta) = graph
        .modules
        .iter()
        .find(|m| m.dotted == ["std".to_string(), "meta".to_string()])
        .map(|m| m.id.clone())
    else {
        // No `std.meta` in the graph: no quote can lower (it would need the import anyway).
        return;
    };
    // A synthesized span: it must not pair with any real import statement (the checker pairs a
    // from-import with its resolved imports BY SPAN, so reusing a neighbour's span would bind this
    // alias twice).
    let span = Span::default();
    let import = Import::Module {
        path: vec!["std".to_string(), "meta".to_string()],
        alias: Some(META_ALIAS.to_string()),
        name_span: span,
    };
    graph.modules[module].ast.stmts.insert(
        0,
        Stmt {
            kind: StmtKind::Import(import.clone()),
            span,
        },
    );
    graph.modules[module].imports.push(ResolvedImport {
        target: meta,
        import,
        span,
    });
}

/// Whether the module contains a `@macro` call, whose synthesized argument quotes are lowered here.
fn contains_call(stmts: &mut [Stmt]) -> bool {
    let mut found = false;
    visit_exprs_in_block_all(stmts, &mut |e| {
        found |= matches!(e.kind, ExprKind::MacroCall { .. });
        !found
    });
    found
}

/// Whether the module contains a `@quote:` anywhere (the only thing that spells meta names).
fn contains_quote(stmts: &mut [Stmt]) -> bool {
    let mut found = false;
    visit_exprs_in_block_all(stmts, &mut |e| {
        found |= matches!(e.kind, ExprKind::Quote(_));
        !found
    });
    found
}

/// Refuse a kept helper that calls another macro: macro-generated macros are a stated non-goal.
fn refuse_nested_calls(out: &mut [Stmt]) -> Result<(), ResolveError> {
    for stmt in out.iter_mut() {
        if let StmtKind::Fn(decl) = &mut stmt.kind
            && let Some(inner) = first_call(&mut decl.body)
        {
            return Err(err(
                inner.span,
                format!(
                    "a macro helper may not call another macro (`@{}`); macro-generated macros are \
                     out of scope",
                    inner.name
                ),
            ));
        }
    }
    Ok(())
}

/// Protocol facts the CHECK graph needs: every required (body-less) member name, and each protocol's
/// own required members with whether it is a std protocol.
struct Protocols {
    required: HashSet<String>,
    /// name → (is a std module's protocol, required member names).
    by_name: HashMap<String, (bool, Vec<String>)>,
}

fn protocols(graph: &ModuleGraph) -> Protocols {
    let mut out = Protocols {
        required: HashSet::new(),
        by_name: HashMap::new(),
    };
    for module in &graph.modules {
        for stmt in &module.ast.stmts {
            if let StmtKind::Protocol { name, methods, .. } = &stmt.kind {
                let required: Vec<String> = methods
                    .iter()
                    .filter(|m| m.body.is_none())
                    .map(|m| m.name.clone())
                    .collect();
                out.required.extend(required.iter().cloned());
                out.by_name
                    .entry(name.clone())
                    .or_insert((module.is_std(), required));
            }
        }
    }
    out
}

/// Keep a type's protocol listing in the CHECK graph unless it is a USER protocol whose required
/// member is absent. Absent means one of two things: the macro expander is mid-splice (the member is
/// being generated), or the program genuinely misses it (the final check, on the real graph, still
/// reports that). A std protocol stays listed: `Comparable`/`Hashable` derive their member, and a
/// genuinely missing std member is the final check's job. This check graph is never executed.
fn keep_listings(
    protocols: &mut Vec<crate::ast::ListedProtocol>,
    methods: &[FnDecl],
    table: &Protocols,
) {
    protocols.retain(|lp| {
        let Some((is_std, required)) = table.by_name.get(&lp.bound.name) else {
            return true;
        };
        *is_std
            || required
                .iter()
                .all(|name| methods.iter().any(|m| &m.name == name))
    });
}

/// Build the CHECK graph's entry module: imports, type declarations as written (methods no protocol
/// requires are dropped, so a helper calling a user method still fails), the reachable fns/lets, and
/// the driver. Field and parameter defaults are cleared to match the run graph.
fn check_reduce(stmts: Vec<Stmt>, kept: &Kept, table: &Protocols) -> Vec<Stmt> {
    stmts
        .into_iter()
        .filter_map(|mut stmt| {
            if let StmtKind::Import(_) = &stmt.kind {
                return Some(stmt);
            }
            if matches!(&stmt.kind, StmtKind::Struct { .. } | StmtKind::Enum { .. }) {
                check_type(&mut stmt, table);
                return Some(stmt);
            }
            if let StmtKind::Protocol { .. } = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::TypeAlias { .. } = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::Fn(decl) = &mut stmt.kind
                && kept.fns.contains(&decl.name)
            {
                for p in decl.params.iter_mut() {
                    p.default = None;
                }
                return Some(stmt);
            }
            if let StmtKind::Let { target, .. } = &stmt.kind
                && let Pattern::Ident(n, _, _) = target
                && kept.lets.contains(n)
            {
                return Some(stmt);
            }
            None
        })
        .collect()
}

/// Build the CHECK graph's HOME module when the macro lives in another module.
///
/// Unlike [`check_reduce`] it keeps every top-level fn and let DECLARATION, because the entry's
/// `from`-imports still name them; a fn the macro does not reach is stubbed so its body is not
/// checked. Types go through [`check_type`], so a helper calling a user method (or using a field
/// default) fails HERE, at the helper's line, exactly as in the same-module case.
fn check_reduce_home(
    stmts: Vec<Stmt>,
    kept: &Kept,
    table: &Protocols,
    imported: &HashSet<String>,
) -> Vec<Stmt> {
    stmts
        .into_iter()
        .filter_map(|mut stmt| {
            if let StmtKind::Import(_) = &stmt.kind {
                return Some(stmt);
            }
            if matches!(&stmt.kind, StmtKind::Struct { .. } | StmtKind::Enum { .. }) {
                check_type(&mut stmt, table);
                return Some(stmt);
            }
            if let StmtKind::Protocol { .. } = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::TypeAlias { .. } = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::Fn(decl) = &mut stmt.kind {
                for p in decl.params.iter_mut() {
                    p.default = None;
                }
                if !kept.fns.contains(&decl.name) {
                    stub_body(
                        decl,
                        "a macro runner does not call a fn outside the macro's reach".to_string(),
                    );
                }
                return Some(stmt);
            }
            if let StmtKind::Let { target, .. } = &stmt.kind {
                // An unreached binding is never executed by the runner. It stays only because the
                // ENTRY may import it by name; checking any other initializer against the REDUCED
                // module fails a valid dependency (a field default, a method call), so it is
                // dropped — the same rule the same-module path already applies.
                if let Pattern::Ident(n, _, _) = target
                    && (kept.lets.contains(n) || imported.contains(n))
                {
                    return Some(stmt);
                }
                return None;
            }
            None
        })
        .collect()
}

/// The DECLARED names the entry `from`-imports out of `home`. An unreached top-level binding of that
/// module must stay in the check graph, or the entry's own import reports "has no member".
fn imported_from(graph: &ModuleGraph, entry: usize, home: usize) -> HashSet<String> {
    let target = &graph.modules[home].id;
    let mut out = HashSet::new();
    for ri in &graph.modules[entry].imports {
        if &ri.target != target {
            continue;
        }
        if let Import::From { names, .. } = &ri.import {
            out.extend(names.iter().map(|(n, _)| n.clone()));
        }
    }
    out
}

/// A struct/enum declaration for the CHECK graph: field defaults cleared, only the methods a protocol
/// requires kept (each with a stub body), protocol listings filtered.
fn check_type(stmt: &mut Stmt, table: &Protocols) {
    if let StmtKind::Struct {
        protocols,
        fields,
        methods,
        ..
    } = &mut stmt.kind
    {
        for f in fields.iter_mut() {
            f.default = None;
        }
        methods.retain(|m| table.required.contains(&m.name));
        for m in methods.iter_mut() {
            // Only the signature is needed for conformance; the real body is checked once, after
            // expansion. Stubbing keeps a macro with many members from re-checking every generated
            // body at each expansion.
            stub_body(m, "a macro runner does not run this method".to_string());
        }
        keep_listings(protocols, methods, table);
        return;
    }
    if let StmtKind::Enum {
        protocols, methods, ..
    } = &mut stmt.kind
    {
        methods.retain(|m| table.required.contains(&m.name));
        for m in methods.iter_mut() {
            stub_body(m, "a macro runner does not run this method".to_string());
        }
        keep_listings(protocols, methods, table);
    }
}

/// Turn the checked graph into the graph the runner EXECUTES.
///
/// When the macro is defined in the entry (`kept_home` is `None`), the entry keeps what
/// `check_reduce` left and loses every method and protocol body. Otherwise the home module keeps only
/// the fns/lets the macro reaches (a type declaration stays so a signature resolves). Every OTHER
/// user module — the entry included — keeps its imports and type declarations only, with each
/// top-level fn replaced by a panicking stub and every top-level `let` dropped, so no user top-level
/// code runs and a cross-module call is a refusal by name. `drivers` names the synthesized fns that
/// must survive the entry's reduction (one per batched job).
fn run_reduce(
    graph: &mut ModuleGraph,
    entry: usize,
    home: usize,
    drivers: &[String],
    kept_home: Option<&Kept>,
) {
    for idx in 0..graph.modules.len() {
        if graph.modules[idx].is_std() {
            continue;
        }
        let stmts = std::mem::take(&mut graph.modules[idx].ast.stmts);
        let reduced = if idx != home {
            let label = graph.modules[idx].label();
            let keep: &[String] = if idx == entry { drivers } else { &[] };
            reduce_non_entry(stmts, &label, keep)
        } else if let Some(kept) = kept_home {
            keep_reached(stmts, kept)
        } else {
            let mut stmts = stmts;
            for s in stmts.iter_mut() {
                strip_bodies(s);
            }
            stmts
        };
        graph.modules[idx].ast.stmts = reduced;
    }
}

/// The macro's own (non-entry) module for the RUN graph: imports, types (methods cleared) and only
/// the fns/lets the macro reaches. Everything else is dropped, so an unrelated body cannot run and a
/// top-level `let` initializer cannot execute either.
fn keep_reached(stmts: Vec<Stmt>, kept: &Kept) -> Vec<Stmt> {
    stmts
        .into_iter()
        .filter_map(|mut stmt| {
            if let StmtKind::Import(_) = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::TypeAlias { .. } = &stmt.kind {
                return Some(stmt);
            }
            if matches!(
                &stmt.kind,
                StmtKind::Struct { .. } | StmtKind::Enum { .. } | StmtKind::Protocol { .. }
            ) {
                strip_bodies(&mut stmt);
                return Some(stmt);
            }
            if let StmtKind::Fn(decl) = &mut stmt.kind {
                if !kept.fns.contains(&decl.name) {
                    return None;
                }
                for p in decl.params.iter_mut() {
                    p.default = None;
                }
                return Some(stmt);
            }
            if let StmtKind::Let { target, .. } = &stmt.kind
                && let Pattern::Ident(n, _, _) = target
                && kept.lets.contains(n)
            {
                return Some(stmt);
            }
            None
        })
        .collect()
}

/// A type declaration for a RUN graph: every user method and protocol DEFAULT body cleared, every
/// field default dropped. A macro runner may not run user code (the one reducer both run reducers use).
fn strip_bodies(stmt: &mut Stmt) {
    if let StmtKind::Struct {
        fields, methods, ..
    } = &mut stmt.kind
    {
        for f in fields.iter_mut() {
            f.default = None;
        }
        methods.clear();
    }
    if let StmtKind::Enum { methods, .. } = &mut stmt.kind {
        methods.clear();
    }
    if let StmtKind::Protocol { methods, .. } = &mut stmt.kind {
        for m in methods.iter_mut() {
            m.body = None;
        }
    }
}

/// One non-entry user module for the run graph: imports and type declarations stay (a type may be
/// used in a helper's signature), methods go, and every top-level fn becomes a panicking stub so a
/// call across modules is refused by name instead of faulting in the compiler. The one exception is
/// the synthesized driver fns (`keep`), which the entry runs.
fn reduce_non_entry(stmts: Vec<Stmt>, dotted: &str, keep: &[String]) -> Vec<Stmt> {
    stmts
        .into_iter()
        .filter_map(|mut stmt| {
            if let StmtKind::Import(_) = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::TypeAlias { .. } = &stmt.kind {
                return Some(stmt);
            }
            if matches!(
                &stmt.kind,
                StmtKind::Struct { .. } | StmtKind::Enum { .. } | StmtKind::Protocol { .. }
            ) {
                strip_bodies(&mut stmt);
                return Some(stmt);
            }
            if let StmtKind::Fn(decl) = &mut stmt.kind {
                for p in decl.params.iter_mut() {
                    p.default = None;
                }
                if keep.contains(&decl.name) {
                    return Some(stmt);
                }
                let message = format!(
                    "a macro may not call `{dotted}.{}`: the runner keeps only the macro's own \
                     module's functions (and std)",
                    decl.name
                );
                stub_body(decl, message);
                return Some(stmt);
            }
            None
        })
        .collect()
}

/// Replace a fn body with a panic that names why the runner refuses to run it. A stub cannot execute
/// user code; a method stub only supplies a signature for the check graph.
fn stub_body(decl: &mut FnDecl, message: String) {
    let span = decl.name_span;
    let call = Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(ExprKind::Ident("panic".to_string()), span)),
            args: vec![Expr::new(ExprKind::Str(message), span)],
            named: Vec::new(),
            type_args: Vec::new(),
            bracket: None,
        },
        span,
    );
    decl.is_generator = false;
    decl.is_test = false;
    decl.body = vec![Stmt {
        kind: StmtKind::Expr(call),
        span,
    }];
}

fn find_macro<'a>(
    stmts: &'a [Stmt],
    decl_name: &str,
    call_name: &str,
    span: Span,
    label: &str,
) -> Result<&'a FnDecl, ResolveError> {
    let mut found = None;
    for stmt in stmts {
        if let StmtKind::Fn(decl) = &stmt.kind
            && decl.name == decl_name
        {
            found = Some(decl);
        }
    }
    let Some(decl) = found else {
        return Err(err(
            span,
            format!("unknown macro `@{call_name}`: no top-level fn `{decl_name}` in {label}"),
        ));
    };
    if !decl.attrs.iter().any(|a| a.name == "macro") {
        return Err(err(
            span,
            format!(
                "`@{call_name}` is a function, not a macro: mark it with a line `@macro` above its `fn`"
            ),
        ));
    }
    Ok(decl)
}

/// What the runner must keep from the entry module: the fns reachable from the macro and the
/// module-level bindings they (or the macro's `$(…)` holes) reference, transitively.
#[derive(Default)]
struct Kept {
    fns: HashSet<String>,
    lets: HashSet<String>,
}

/// The macro's own body, its quote holes, and every kept helper/binding it reaches, by name.
///
/// Over-approximating is deliberate and safe: a local that shadows a module-level name keeps one
/// extra decl (never drops a needed one). Kept bindings are sandbox-scanned too, so a world-touching
/// initializer is still refused.
fn reachable(stmts: &[Stmt], root: &str) -> Kept {
    let mut top_fns: HashMap<String, usize> = HashMap::new();
    let mut top_lets: HashMap<String, usize> = HashMap::new();
    for (i, s) in stmts.iter().enumerate() {
        if let StmtKind::Fn(d) = &s.kind {
            top_fns.insert(d.name.clone(), i);
        } else if let StmtKind::Let { .. } = &s.kind {
            // A destructuring let binds no single name; only named bindings can be referenced.
            if let StmtKind::Let { target, .. } = &s.kind
                && let Pattern::Ident(n, _, _) = target
            {
                top_lets.insert(n.clone(), i);
            }
        }
    }
    let mut kept = Kept {
        fns: HashSet::new(),
        lets: HashSet::new(),
    };
    // `false` = fn, `true` = module-level binding.
    let mut work: Vec<(bool, String)> = vec![(false, root.to_string())];
    while let Some((is_let, name)) = work.pop() {
        if is_let {
            if !kept.lets.insert(name.clone()) {
                continue;
            }
            let Some(&idx) = top_lets.get(&name) else {
                continue;
            };
            let StmtKind::Let { value, .. } = &stmts[idx].kind else {
                continue;
            };
            let mut value = value.clone();
            collect_refs(&mut value, &top_fns, &top_lets, &mut work);
        } else {
            if !kept.fns.insert(name.clone()) {
                continue;
            }
            let Some(&idx) = top_fns.get(&name) else {
                continue;
            };
            let StmtKind::Fn(decl) = &stmts[idx].kind else {
                continue;
            };
            let mut body = decl.body.clone();
            // Quote bodies and holes are entered: a `$(helper(x))` hole runs at macro time.
            visit_exprs_in_block_all(&mut body, &mut |e| {
                collect_ident_refs(e, &top_fns, &top_lets, &mut work);
                true
            });
        }
    }
    kept
}

/// Queue the top-level fn/binding names `e` mentions.
fn collect_ident_refs(
    e: &mut Expr,
    top_fns: &HashMap<String, usize>,
    top_lets: &HashMap<String, usize>,
    work: &mut Vec<(bool, String)>,
) {
    if let ExprKind::Ident(n) = &e.kind {
        if top_fns.contains_key(n) {
            work.push((false, n.clone()));
        }
        if top_lets.contains_key(n) {
            work.push((true, n.clone()));
        }
    }
}

/// Queue the names a whole expression subtree mentions, quote content included.
fn collect_refs(
    e: &mut Expr,
    top_fns: &HashMap<String, usize>,
    top_lets: &HashMap<String, usize>,
    work: &mut Vec<(bool, String)>,
) {
    visit_expr_all(e, &mut |x| {
        collect_ident_refs(x, top_fns, top_lets, work);
        true
    });
}

/// Refuse any reachable macro code that names a sandboxed std module, or calls `print`.
fn sandbox_check(stmts: &[Stmt], kept: &Kept) -> Result<(), ResolveError> {
    // (bound name, module name, why the module is sandboxed)
    let mut banned: Vec<(String, &'static str, &'static str)> = Vec::new();
    for stmt in stmts {
        let StmtKind::Import(import) = &stmt.kind else {
            continue;
        };
        match import {
            Import::Module { path, alias, .. } => {
                let Some((module, why)) = sandboxed(path) else {
                    continue;
                };
                banned.push((
                    alias.clone().unwrap_or_else(|| module.to_string()),
                    module,
                    why,
                ));
            }
            Import::From { path, names, .. } if path == &["std".to_string()] => {
                for (m, a) in names {
                    let Some((module, why)) = sandboxed_name(m) else {
                        continue;
                    };
                    banned.push((a.clone().unwrap_or_else(|| m.clone()), module, why));
                }
            }
            Import::From { path, names, .. } => {
                let Some((module, why)) = sandboxed(path) else {
                    continue;
                };
                for (n, a) in names {
                    banned.push((a.clone().unwrap_or_else(|| n.clone()), module, why));
                }
            }
            Import::Variants { .. } => {}
        }
    }
    let mut offender: Option<(Span, String)> = None;
    for stmt in stmts {
        let keep = if let StmtKind::Fn(decl) = &stmt.kind {
            kept.fns.contains(&decl.name)
        } else if let StmtKind::Let { target, .. } = &stmt.kind {
            matches!(target, Pattern::Ident(n, _, _) if kept.lets.contains(n))
        } else {
            continue;
        };
        if !keep {
            continue;
        }
        let mut body: Vec<Stmt> = vec![stmt.clone()];
        visit_exprs_in_block(&mut body, &mut |e| {
            if offender.is_some() {
                return false;
            }
            let head = if let ExprKind::Ident(n) = &e.kind {
                Some(n.as_str())
            } else if let ExprKind::Field { obj, .. } = &e.kind {
                if let ExprKind::Ident(n) = &obj.kind {
                    Some(n.as_str())
                } else {
                    None
                }
            } else if let ExprKind::Call { callee, .. } = &e.kind {
                if let ExprKind::Ident(n) = &callee.kind {
                    Some(n.as_str())
                } else {
                    None
                }
            } else {
                None
            };
            if let ExprKind::Ident(n) = &e.kind
                && n == "print"
            {
                offender = Some((
                    e.span,
                    "a macro may not print: it must be pure (use `compile_error` to report failure)"
                        .to_string(),
                ));
                return false;
            }
            if let Some(head) = head
                && let Some((_, module, why)) = banned.iter().find(|(b, _, _)| b == head)
            {
                offender = Some((
                    e.span,
                    format!(
                        "a macro may not use `std.{module}`: it {why}; macros must be pure and \
                         deterministic (use `compile_error` to report a failure)"
                    ),
                ));
                return false;
            }
            true
        });
        if let Some(o) = offender {
            return Err(err(o.0, o.1));
        }
    }
    Ok(())
}

/// The [`SANDBOXED_MODULES`] row for a `std.<module>` PATH. A single-segment path is a project
/// module (`import os` is the user's `os.chz`), never `std.os`, so it is not sandboxed; a `from std`
/// member is matched by [`sandboxed_name`] instead.
fn sandboxed(path: &[String]) -> Option<(&'static str, &'static str)> {
    match path {
        [root, module] if root == "std" => sandboxed_name(module),
        _ => None,
    }
}

/// The [`SANDBOXED_MODULES`] row for one std module name (`io`, `fs`, …).
fn sandboxed_name(module: &str) -> Option<(&'static str, &'static str)> {
    SANDBOXED_MODULES
        .iter()
        .find(|(m, _)| *m == module)
        .copied()
}

/// The synthesized drivers, ONE per job: `fn <base>_<k>(): print(<macro>(<arg>…).encode())`. `args`
/// are already `std.meta` values: quoted source expressions for a `@macro` call, or compiler-built
/// views for `@generated_by`. All drivers live in one program (one compile); each runs in its own
/// fresh VM (own state and fuel), so a batch keeps per-call-site semantics.
fn driver_stmts(
    macro_name: &str,
    jobs: &[(Span, Vec<Expr>)],
    base: &str,
    with_source: bool,
) -> Vec<Stmt> {
    jobs.iter()
        .enumerate()
        .map(|(k, (span, args))| {
            let span = *span;
            let result = || Expr::new(ExprKind::Ident(RESULT_BINDING.to_string()), span);
            let method = |obj: Expr, name: &str| {
                Expr::new(
                    ExprKind::Call {
                        callee: Box::new(Expr::new(
                            ExprKind::Field {
                                obj: Box::new(obj),
                                name: name.to_string(),
                                name_span: span,
                            },
                            span,
                        )),
                        args: Vec::new(),
                        named: Vec::new(),
                        type_args: Vec::new(),
                        bracket: None,
                    },
                    span,
                )
            };
            let print = |arg: Expr| {
                Expr::new(
                    ExprKind::Call {
                        callee: Box::new(Expr::new(ExprKind::Ident("print".to_string()), span)),
                        args: vec![arg],
                        named: Vec::new(),
                        type_args: Vec::new(),
                        bracket: None,
                    },
                    span,
                )
            };
            // The macro runs ONCE: its value is bound, then encoded (the wire form the decoder
            // reads) — and rendered too when a report asks for it. Calling it twice would double
            // its module state and fuel. The decoder takes the LAST non-empty line, so `encode`
            // prints last.
            let mut body = vec![Stmt {
                kind: StmtKind::Let {
                    target: Pattern::Ident(RESULT_BINDING.to_string(), span, NodeId::fresh()),
                    ty: None,
                    value: Expr::new(
                        ExprKind::Call {
                            callee: Box::new(Expr::new(
                                ExprKind::Ident(macro_name.to_string()),
                                span,
                            )),
                            args: args.clone(),
                            named: Vec::new(),
                            type_args: Vec::new(),
                            bracket: None,
                        },
                        span,
                    ),
                    is_const: false,
                    doc: None,
                },
                span,
            }];
            if with_source {
                body.push(Stmt {
                    kind: StmtKind::Expr(print(method(result(), "to_source"))),
                    span,
                });
            }
            body.push(Stmt {
                kind: StmtKind::Expr(print(method(result(), "encode"))),
                span,
            });
            Stmt {
                kind: StmtKind::Fn(FnDecl {
                    name: format!("{base}_{k}"),
                    attrs: Vec::<Attr>::new(),
                    name_span: span,
                    type_params: Vec::new(),
                    where_bounds: Vec::new(),
                    params: Vec::<Param>::new(),
                    ret: None,
                    body,
                    is_generator: false,
                    is_test: false,
                    inline_expr_body: false,
                    doc: None,
                }),
                span,
            }
        })
        .collect()
}

/// The driver's binding for the macro result: an ordinary local (the driver has no parameters, so
/// nothing can collide), evaluated ONCE and printed twice (source, then wire form).
const RESULT_BINDING: &str = "macro_result";

/// What one runner entry produced: everything it printed, and the fault message when it failed.
struct RunnerOut {
    stdout: String,
    failure: Option<String>,
}

/// Compile the runner program ONCE and run every driver fn, each in its own fresh VM (own module
/// state, own 10M-step budget). Returns one output per driver, in order; a compile failure is the
/// error message.
fn run_runners(
    runner: &ModuleGraph,
    drivers: &[String],
    fuel: u64,
) -> Result<Vec<RunnerOut>, String> {
    let graph = runner.clone();
    let names: Vec<String> = drivers.to_vec();
    let runs = on_vm_stack(move || {
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        run_built_entries_with_fuel(
            || crate::compiler::compile_graph(&graph),
            HostConfig::default(),
            &refs,
            false,
            Some(fuel),
        )
    })
    .map_err(|e| e.message)?;
    Ok(runs
        .into_iter()
        .map(|run| RunnerOut {
            stdout: String::from_utf8_lossy(&run.stdout).into_owned(),
            failure: run.result.err().map(|e| e.message),
        })
        .collect())
}

// ----- decoding the wire form ----------------------------------------------------------

/// std.meta's `compile_error` panic prefix: `[compile_error] <line>:<col> <message>`.
const COMPILE_ERROR_MARK: &str = "[compile_error] ";

/// The span and message a `compile_error` panic carries, or `None` for any other panic.
///
/// A Chezzi panic has no structured payload, so the requested span travels in the message text
/// (std/meta.chz's `compile_error` is the only writer of this prefix). `fallback` is the invocation
/// span: a synthesized `Span(0, 0)` points nowhere, so that diagnostic goes to the invocation.
fn compile_error_at(message: &str, fallback: Span) -> Option<(Span, String)> {
    let rest = message.strip_prefix(COMPILE_ERROR_MARK)?;
    let (pos, text) = rest.split_once(' ')?;
    let (line, col) = pos.split_once(':')?;
    let line: u32 = line.parse().ok()?;
    let col: u32 = col.parse().ok()?;
    let span = if line == 0 && col == 0 {
        fallback
    } else {
        Span {
            line,
            col,
            file: fallback.file,
        }
    };
    Some((span, text.to_string()))
}

/// One expression kind's payload, decoded into an `ExprKind` (children are already decoded).
fn decode(text: &str, span: Span, macro_name: &str) -> Result<Expr, String> {
    let mut d = Wire {
        bytes: text.as_bytes(),
        pos: 0,
        file: span.file,
        macro_name,
    };
    let expr = d.expr()?;
    d.ws();
    if d.pos != d.bytes.len() {
        return Err(format!(
            "macro `@{macro_name}` returned trailing data at byte {}",
            d.pos
        ));
    }
    Ok(expr)
}

struct Wire<'a> {
    bytes: &'a [u8],
    pos: usize,
    file: u32,
    macro_name: &'a str,
}

impl<'a> Wire<'a> {
    fn ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn byte(&mut self) -> Result<u8, String> {
        let b = self
            .bytes
            .get(self.pos)
            .copied()
            .ok_or_else(|| "unexpected end of macro result".to_string())?;
        self.pos += 1;
        Ok(b)
    }

    fn expect(&mut self, want: u8) -> Result<(), String> {
        let got = self.byte()?;
        if got != want {
            return Err(format!(
                "malformed macro result: expected `{}` at byte {}, found `{}`",
                want as char,
                self.pos - 1,
                got as char
            ));
        }
        Ok(())
    }

    fn word(&mut self) -> Result<&'a str, String> {
        self.ws();
        let start = self.pos;
        while self.pos < self.bytes.len()
            && !self.bytes[self.pos].is_ascii_whitespace()
            && self.bytes[self.pos] != b')'
        {
            self.pos += 1;
        }
        std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "malformed macro result: non-UTF-8 token".to_string())
    }

    fn span(&mut self) -> Result<Span, String> {
        let token = self.word()?;
        let (line, col) = token
            .split_once(':')
            .ok_or_else(|| format!("malformed span `{token}`"))?;
        Ok(Span {
            line: line
                .parse()
                .map_err(|_| format!("malformed span line `{line}`"))?,
            col: col
                .parse()
                .map_err(|_| format!("malformed span column `{col}`"))?,
            // A decoded node belongs to the CALL SITE's file: `std.meta.Span` has no file, and the
            // spans a macro was handed are the caller's.
            file: self.file,
        })
    }

    /// `|escaped|` — a name, operator or string.
    fn wire(&mut self) -> Result<String, String> {
        self.ws();
        self.expect(b'|')?;
        let mut out = String::new();
        loop {
            let b = self.byte()?;
            match b {
                b'|' => return Ok(out),
                b'\\' => {
                    let esc = self.byte()?;
                    out.push(match esc {
                        b'\\' => '\\',
                        b'|' => '|',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        other => {
                            return Err(format!(
                                "unknown escape `\\{}` in macro result",
                                other as char
                            ));
                        }
                    });
                }
                _ => {
                    let start = self.pos - 1;
                    let mut end = self.pos;
                    while end < self.bytes.len()
                        && self.bytes[end] != b'|'
                        && self.bytes[end] != b'\\'
                    {
                        end += 1;
                    }
                    out.push_str(
                        std::str::from_utf8(&self.bytes[start..end])
                            .map_err(|_| "malformed macro result: non-UTF-8 string".to_string())?,
                    );
                    self.pos = end;
                }
            }
        }
    }

    fn expr(&mut self) -> Result<Expr, String> {
        self.ws();
        self.expect(b'(')?;
        let tag = self.word()?.to_string();
        let span = self.span()?;
        let kind = match tag.as_str() {
            "int" => ExprKind::Int(self.number()?),
            "float" => ExprKind::Float(
                self.word()?
                    .parse()
                    .map_err(|_| "malformed float in macro result".to_string())?,
            ),
            "str" => ExprKind::Str(self.wire()?),
            "bool" => ExprKind::Bool(self.word()? == "1"),
            "none" => ExprKind::NoneLit,
            "ident" => ExprKind::Ident(self.wire()?),
            "list" => ExprKind::List(self.exprs()?, None),
            "tuple" => ExprKind::Tuple(self.exprs()?),
            "map" => {
                let flat = self.exprs()?;
                if flat.len() % 2 != 0 {
                    return Err("malformed map in macro result: odd entry count".to_string());
                }
                let mut pairs = Vec::with_capacity(flat.len() / 2);
                let mut it = flat.into_iter();
                while let (Some(k), Some(v)) = (it.next(), it.next()) {
                    pairs.push((k, v));
                }
                ExprKind::Map(pairs)
            }
            "call" => {
                let callee = self.expr()?;
                let args = self.exprs()?;
                ExprKind::Call {
                    callee: Box::new(callee),
                    args,
                    named: Vec::new(),
                    type_args: Vec::new(),
                    bracket: None,
                }
            }
            "field" => {
                let obj = self.expr()?;
                let name = self.wire()?;
                ExprKind::Field {
                    obj: Box::new(obj),
                    name,
                    name_span: span,
                }
            }
            "index" => ExprKind::Index {
                obj: Box::new(self.expr()?),
                index: Some(Box::new(self.expr()?)),
                types: Vec::new(),
            },
            "binary" => {
                let op = self.wire()?;
                let lhs = self.expr()?;
                let rhs = self.expr()?;
                ExprKind::Binary {
                    op: binary_op(&op)
                        .ok_or_else(|| format!("unknown binary operator `{op}` in macro result"))?,
                    lhs: Box::new(lhs),
                    rhs: Box::new(rhs),
                }
            }
            "unary" => {
                let op = self.wire()?;
                let expr = self.expr()?;
                ExprKind::Unary {
                    op: unary_op(&op)
                        .ok_or_else(|| format!("unknown unary operator `{op}` in macro result"))?,
                    expr: Box::new(expr),
                }
            }
            "try" => ExprKind::Try(Box::new(self.expr()?)),
            "match" => {
                let scrutinee = self.expr()?;
                let arms = self.arms()?;
                ExprKind::Match {
                    scrutinee: Box::new(scrutinee),
                    arms,
                }
            }
            "other" => {
                let text = self.wire()?;
                return Err(format!(
                    "macro `@{}` returned an opaque node `{text}`, which this build cannot splice",
                    self.macro_name
                ));
            }
            other => return Err(format!("unknown node tag `{other}` in macro result")),
        };
        self.ws();
        self.expect(b')')?;
        Ok(Expr::new(kind, span))
    }

    fn number(&mut self) -> Result<i64, String> {
        self.word()?
            .parse()
            .map_err(|_| "malformed integer in macro result".to_string())
    }

    fn exprs(&mut self) -> Result<Vec<Expr>, String> {
        let n: usize = self
            .word()?
            .parse()
            .map_err(|_| "malformed element count in macro result".to_string())?;
        if n > self.bytes.len() {
            return Err("malformed element count in macro result".to_string());
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.expr()?);
        }
        Ok(out)
    }

    /// `(arm <pat> <expr>)` repeated `count` times.
    fn arms(&mut self) -> Result<Vec<crate::ast::MatchExprArm>, String> {
        let n: usize = self
            .word()?
            .parse()
            .map_err(|_| "malformed arm count in macro result".to_string())?;
        if n > self.bytes.len() {
            return Err("malformed arm count in macro result".to_string());
        }
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            self.ws();
            self.expect(b'(')?;
            let word = self.word()?;
            if word != "arm" {
                return Err(format!(
                    "malformed match arm: expected `arm`, found `{word}`"
                ));
            }
            let pattern = self.pattern()?;
            let body = self.expr()?;
            self.ws();
            self.expect(b')')?;
            out.push(crate::ast::MatchExprArm {
                span: body.span,
                pattern,
                guard: None,
                body,
            });
        }
        Ok(out)
    }

    /// `(variant |Name| count |b|…)`, `(strpat |s|)` or `(wild)`.
    fn pattern(&mut self) -> Result<Pattern, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        let span = Span {
            line: 0,
            col: 0,
            file: self.file,
        };
        let pattern = match word.as_str() {
            "variant" => {
                let enum_name = self.wire()?;
                let name = self.wire()?;
                let n: usize = self
                    .word()?
                    .parse()
                    .map_err(|_| "malformed binding count in macro result".to_string())?;
                let mut bindings = Vec::with_capacity(n);
                for _ in 0..n {
                    let binding = self.wire()?;
                    bindings.push(Pattern::Ident(binding, span, NodeId::fresh()));
                }
                Pattern::Variant {
                    name,
                    id: NodeId::fresh(),
                    bindings,
                    enum_name: (!enum_name.is_empty()).then_some(enum_name),
                    module_name: None,
                }
            }
            "strpat" => Pattern::Literal(crate::ast::LitPattern::Str(self.wire()?)),
            "wild" => Pattern::Wildcard,
            other => return Err(format!("unknown match pattern `{other}` in macro result")),
        };
        self.ws();
        self.expect(b')')?;
        Ok(pattern)
    }
}

fn binary_op(text: &str) -> Option<crate::ast::BinaryOp> {
    use crate::ast::BinaryOp::*;
    Some(match text {
        "+" => Add,
        "-" => Sub,
        "*" => Mul,
        "/" => Div,
        "%" => Mod,
        "<" => Lt,
        "<=" => LtEq,
        ">" => Gt,
        ">=" => GtEq,
        "==" => Eq,
        "!=" => NotEq,
        "and" => And,
        "or" => Or,
        "&" => BitAnd,
        "|" => BitOr,
        "^" => BitXor,
        "<<" => Shl,
        ">>" => Shr,
        "in" => In,
        _ => return None,
    })
}

fn unary_op(text: &str) -> Option<crate::ast::UnaryOp> {
    use crate::ast::UnaryOp::*;
    Some(match text {
        "-" => Neg,
        "not " => Not,
        "!" => ErrVal,
        "?" => Wrap,
        _ => return None,
    })
}

fn err(span: Span, message: String) -> ResolveError {
    ResolveError {
        message,
        span,
        module: None,
        path: None,
    }
}

mod freshen;

// The wire decoder's tests live beside it; the behaviour tests are Chezzi (`tests/chz/meta`).
#[cfg(test)]
#[path = "macro_expand/tests.rs"]
mod tests;
