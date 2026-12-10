//! `@macro` expansion — the compile-time runner (plan M3).
//!
//! The pipeline is resolve → **expand** → desugar → check → compile. This module is the expand step,
//! and it lives in the root crate because it EXECUTES Chezzi code: a macro fn is compiled into a
//! throwaway program and run on the existing VM (plan D5), then its returned `std.meta.Expr` is
//! decoded back into AST and spliced over the call site. A `@generated_by` derive may instead
//! return one `std.meta.Member` or a `List[std.meta.Member]` (plan T33): each member is decoded
//! from its own wire line and spliced as a whole method on the type.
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
    Attr, Bound, Expr, ExprKind, FnDecl, Import, MacroCallInfo, MethodSig, NodeId, Param, Pattern,
    Quote, Span, Stmt, StmtKind, Type, TypeParam, type_param_text, type_source, visit_expr_all,
    visit_exprs_in_block, visit_exprs_in_block_all,
};
use crate::base::module_id::{ModuleId, ResolvedImport};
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

/// The `std.meta.Item` binding the driver's `Item.Struct(view)` / `Item.Enum(view)` path needs. A
/// variant path cannot go through a module alias, so the enum TYPE gets its own unspellable alias
/// (T1): the user then imports only the protocol, not `std.meta`'s views.
const ITEM_ALIAS: &str = "$macro_item";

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
    // D5: attributes run BEFORE any derive reads them (and before generated members expand).
    expand_attribute_macros(graph, &mut fresh, &mut entries, with_source)?;
    generated::expand_generated_members(graph, entry, &mut fresh, &mut entries, with_source)?;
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
            // A call's arguments are quoted source; only a generated member builds `Item` views.
            false,
        )?;
        for (call, (value, sources)) in calls.iter().zip(values) {
            let source = sources.join("\n");
            if !source.is_empty() {
                entries.push((
                    call.span,
                    format!(
                        "{}:{} @{} -> {}",
                        call.span.line, call.span.col, name, source
                    ),
                ));
            }
            let value = match value {
                Decoded::Expr(e) => e,
                Decoded::Block(_) => {
                    return Err(err(
                        call.span,
                        "an expression macro's result must be one expression; a `@quote:` block \
                         is only legal as a `@generated_by` member body"
                            .to_string(),
                    ));
                }
                Decoded::Member(_) => {
                    unreachable!("decode_lines aggregates a member into Members")
                }
                Decoded::Members(_) => {
                    return Err(err(
                        call.span,
                        "a macro that returns members can only expand a `@generated_by` member; \
                         an expression call site needs one expression"
                            .to_string(),
                    ));
                }
                Decoded::Attr(_) | Decoded::Attrs(_) => {
                    return Err(err(
                        call.span,
                        "a macro that returns an attribute can only decorate a declaration; an \
                         expression call site needs one expression"
                            .to_string(),
                    ));
                }
            };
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
///
/// A `@generated_by` MARKING is not a call site: it may live in any module (T1, D39), so a
/// dependency or `std` module can own the protocol. The marking only runs when an ENTRY type lists
/// that protocol; an unused marking is inert.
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

fn span_value(span: Span, names: &generated::MetaNames) -> Result<Expr, ResolveError> {
    let span_ty = names.get("Span")?;
    Ok(ctor(
        &span_ty,
        vec![
            int_lit(i64::from(span.line), span),
            int_lit(i64::from(span.col), span),
            int_lit(i64::from(span.file), span),
        ],
        span,
    ))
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
    scope: usize,
    name: &str,
    span: Span,
) -> Result<MacroRef, ResolveError> {
    if declares_fn(&graph.modules[scope].ast.stmts, name) {
        return Ok(MacroRef {
            home: scope,
            decl_name: name.to_string(),
        });
    }
    for ri in &graph.modules[scope].imports {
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
    needs_item: bool,
) -> Result<Vec<(Decoded, Vec<String>)>, ResolveError> {
    let home = m.home;
    let driver = driver.to_string();
    let mut runner = graph.clone();
    // One driver fn per job: the program is compiled once, then each driver runs in a FRESH VM, so a
    // call site keeps its own module state and its own fuel budget.
    let drivers: Vec<String> = (0..jobs.len()).map(|k| format!("{driver}_{k}")).collect();
    // The driver form comes from the macro's declared return type, read with the module's OWN
    // spelling: read it BEFORE the `$meta` alias is injected, or every spelling becomes `$meta.*`.
    let label = runner.modules[home].label();
    let shape = {
        let stmts = &runner.modules[home].ast.stmts;
        driver_shape(
            stmts,
            find_macro(stmts, &m.decl_name, call_name, name_span, &label)?,
        )
    };
    // A quote in the DEFINING module lowers through that module's own `std.meta` spelling; bind the
    // unshadowable alias there too, so an import alias or a local cannot break it (D22).
    bind_meta_alias(&mut runner, home);
    let table = protocols(&runner);
    let stmts = std::mem::take(&mut runner.modules[home].ast.stmts);
    let kept = reachable(&stmts, &m.decl_name);
    sandbox_check(&stmts, &kept)?;
    let spots: Vec<(Span, Vec<Expr>)> = jobs.iter().map(|j| (j.span, j.args.clone())).collect();
    // The driver always lives in the ENTRY, so it must be able to NAME the macro. Same-module: the
    // macro is a sibling fn under `call_name`. Another module (a dep or std protocol's marking): the
    // entry binds it through a synthesized from-import under an unspellable alias (T1, D40), so no
    // user binding can shadow it and the user imports only the PROTOCOL.
    let callee = if home == entry {
        call_name.to_string()
    } else {
        format!("$macro_call_{}_{home}", m.decl_name)
    };
    // The CHECK graph keeps declarations as written: only methods a protocol requires are retained
    // (so the method-less sandbox still refuses a helper calling a user method) and their bodies are
    // stubbed. The RUN graph, built after the check, clears every method.
    let mut kept_home = None;
    if home == entry {
        let mut reduced = check_reduce(stmts, &kept, &table, &runner, entry);
        refuse_nested_calls(&mut reduced)?;
        reduced.extend(driver_stmts(&callee, &spots, &driver, with_source, shape));
        runner.modules[entry].ast.stmts = reduced;
        inject_meta_alias(&mut runner, entry);
        if needs_item {
            inject_item_alias(&mut runner, entry);
        }
    } else {
        // A non-entry home keeps every DECLARATION for the check (the entry's `from`-import still
        // names its members, so dropping them would report "has no member") but is reduced like the
        // entry: types lose non-required methods and field defaults, unreached fn bodies are stubbed.
        let imported = imported_from(&runner, entry, home);
        let reduced = check_reduce_home(stmts, &kept, &table, &imported, &runner, home);
        runner.modules[home].ast.stmts = reduced;
        let entry_stmts = std::mem::take(&mut runner.modules[entry].ast.stmts);
        let mut entry_out = check_reduce(entry_stmts, &Kept::default(), &table, &runner, entry);
        entry_out.extend(driver_stmts(&callee, &spots, &driver, with_source, shape));
        runner.modules[entry].ast.stmts = entry_out;
        inject_meta_alias(&mut runner, entry);
        if needs_item {
            inject_item_alias(&mut runner, entry);
        }
        inject_macro_alias(&mut runner, entry, home, &m.decl_name, &callee);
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
        // The driver prints each value's rendered source (when a report asks for it), then its wire
        // form; one expression or block is one pair, a member list is one pair per member.
        let lines: Vec<&str> = run
            .stdout
            .lines()
            .filter(|l| !l.trim().is_empty())
            .collect();
        let (mut decoded, sources) = decode_lines(&lines, with_source, shape, job.span, call_name)
            .map_err(|m| err(job.span, m))?;
        // Macro-built binders are freshened before splicing, so they cannot capture call-site
        // names (productionization item 5; see `freshen.rs`). A block's statements are walked in
        // order, so a `let` binder is visible to the statements after it. A returned member's body
        // is a block too, so it gets the same treatment.
        match &mut decoded {
            Decoded::Expr(e) => freshen::freshen_binders(e, fresh),
            Decoded::Block(stmts) => freshen::freshen_statements(stmts, fresh),
            Decoded::Members(ms) => {
                for m in ms {
                    if let Some(body) = &mut m.body {
                        freshen::freshen_statements(body, fresh);
                    }
                }
            }
            Decoded::Member(_) => unreachable!("decode_lines aggregates a member into Members"),
            // An attribute's arguments are source TEXT, not AST binders, so nothing to freshen.
            Decoded::Attr(_) | Decoded::Attrs(_) => {}
        }
        out.push((decoded, sources));
    }
    Ok(out)
}

// ----- declaration attributes: `@name` is a macro call (T2) ------------------------------

/// One declaration-position attribute to run: the macro name written there, its arguments, and
/// where the returned `Attr`(s) attach.
struct AttrSite {
    module: usize,
    stmt: usize,
    slot: AttrSlot,
    /// Index in the declaration's attribute run.
    index: usize,
    name: String,
    span: Span,
    name_span: Span,
    args: Vec<Expr>,
}

/// Which attribute run of a declaration a site belongs to.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum AttrSlot {
    Header,
    Field(usize),
    Variant(usize),
    Method(usize),
    ProtocolMember(usize),
}

/// The compiler forms are configured before any macro can run (the bootstrap carve-out, D1): they
/// are never resolved as macros.
fn is_compiler_attr(name: &str) -> bool {
    matches!(name, "macro" | "generated_by")
}

/// Every declaration-position attribute in every module, in source order (T2/D4). A dep's own
/// annotations are expanded against the dep's scope; the entry's against the entry's.
fn collect_attr_sites(graph: &ModuleGraph) -> Vec<AttrSite> {
    fn push(module: usize, stmt: usize, slot: AttrSlot, attrs: &[Attr], out: &mut Vec<AttrSite>) {
        for (index, a) in attrs.iter().enumerate() {
            if is_compiler_attr(&a.name) {
                continue;
            }
            out.push(AttrSite {
                module,
                stmt,
                slot,
                index,
                name: a.name.clone(),
                span: a.span,
                name_span: a.name_span,
                args: a.args.clone(),
            });
        }
    }
    let mut out = Vec::new();
    for (module, m) in graph.modules.iter().enumerate() {
        for (stmt, s) in m.ast.stmts.iter().enumerate() {
            match &s.kind {
                StmtKind::Struct {
                    attrs,
                    fields,
                    methods,
                    ..
                } => {
                    push(module, stmt, AttrSlot::Header, attrs, &mut out);
                    for (f, field) in fields.iter().enumerate() {
                        push(module, stmt, AttrSlot::Field(f), &field.attrs, &mut out);
                    }
                    for (d, method) in methods.iter().enumerate() {
                        push(module, stmt, AttrSlot::Method(d), &method.attrs, &mut out);
                    }
                }
                StmtKind::Enum {
                    attrs,
                    variants,
                    methods,
                    ..
                } => {
                    push(module, stmt, AttrSlot::Header, attrs, &mut out);
                    for (v, variant) in variants.iter().enumerate() {
                        push(module, stmt, AttrSlot::Variant(v), &variant.attrs, &mut out);
                    }
                    for (d, method) in methods.iter().enumerate() {
                        push(module, stmt, AttrSlot::Method(d), &method.attrs, &mut out);
                    }
                }
                StmtKind::Fn(decl) => push(module, stmt, AttrSlot::Header, &decl.attrs, &mut out),
                StmtKind::Protocol { methods, .. } => {
                    for (d, method) in methods.iter().enumerate() {
                        push(
                            module,
                            stmt,
                            AttrSlot::ProtocolMember(d),
                            &method.attrs,
                            &mut out,
                        );
                    }
                }
                StmtKind::Let { .. }
                | StmtKind::Assign { .. }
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
                | StmtKind::Expr(_) => {}
            }
        }
    }
    out
}

/// The mutable attribute run a site decorates.
fn attr_run_mut<'a>(
    stmts: &'a mut [Stmt],
    site: &AttrSite,
) -> Result<&'a mut Vec<Attr>, ResolveError> {
    let stmt = &mut stmts[site.stmt];
    match (&mut stmt.kind, site.slot) {
        (StmtKind::Struct { attrs, .. }, AttrSlot::Header) => Ok(attrs),
        (StmtKind::Struct { fields, .. }, AttrSlot::Field(f)) => Ok(&mut fields[f].attrs),
        (StmtKind::Struct { methods, .. }, AttrSlot::Method(d)) => Ok(&mut methods[d].attrs),
        (StmtKind::Enum { attrs, .. }, AttrSlot::Header) => Ok(attrs),
        (StmtKind::Enum { variants, .. }, AttrSlot::Variant(v)) => Ok(&mut variants[v].attrs),
        (StmtKind::Enum { methods, .. }, AttrSlot::Method(d)) => Ok(&mut methods[d].attrs),
        (StmtKind::Fn(decl), AttrSlot::Header) => Ok(&mut decl.attrs),
        (StmtKind::Protocol { methods, .. }, AttrSlot::ProtocolMember(d)) => {
            Ok(&mut methods[d].attrs)
        }
        _ => Err(err(
            site.span,
            "internal error: attribute site changed during expansion".to_string(),
        )),
    }
}

/// Run every declaration-position attribute as a macro and attach what it returns (T2/D2/D5).
///
/// One batch per (macro, written spelling): N fields carrying `@rename` cost one compile, not N.
/// The results are attached in source order, each written attribute replaced by the returned
/// `Attr`(s); a macro returning an expression or members is refused, because a declaration-position
/// macro attaches attributes rather than rewriting the declaration.
fn expand_attribute_macros(
    graph: &mut ModuleGraph,
    fresh: &mut u32,
    entries: &mut Vec<(Span, String)>,
    with_source: bool,
) -> Result<(), ResolveError> {
    let entry = graph.modules.len().saturating_sub(1);
    let sites = collect_attr_sites(graph);
    if sites.is_empty() {
        return Ok(());
    }
    let mut groups: Vec<(MacroRef, String, Vec<usize>)> = Vec::new();
    for (i, site) in sites.iter().enumerate() {
        let m = resolve_macro(graph, site.module, &site.name, site.name_span)?;
        match groups.iter_mut().find(|(g, spelling, _)| {
            g.home == m.home && g.decl_name == m.decl_name && *spelling == site.name
        }) {
            Some((_, _, indices)) => indices.push(i),
            None => groups.push((m, site.name.clone(), vec![i])),
        }
    }
    let mut results: Vec<Option<Vec<QuotedAttr>>> = (0..sites.len()).map(|_| None).collect();
    for (k, (m, spelling, indices)) in groups.iter().enumerate() {
        let jobs: Vec<Job> = indices
            .iter()
            .map(|&i| Job {
                span: sites[i].span,
                args: quote_args(&sites[i].args),
            })
            .collect();
        let driver = format!("$macro_attr_{k}");
        let first = &sites[indices[0]];
        let values = run_batch(
            graph,
            entry,
            m,
            spelling,
            first.name_span,
            &jobs,
            &driver,
            fresh,
            with_source,
            false,
        )?;
        for (&i, (value, sources)) in indices.iter().zip(values) {
            let source = sources.join("\n");
            if !source.is_empty() {
                let span = sites[i].span;
                entries.push((
                    span,
                    format!("{}:{} @{spelling} -> {source}", span.line, span.col),
                ));
            }
            let expected = "an attribute macro returns `std.meta.Attr` or `List[std.meta.Attr]`";
            results[i] = Some(match value {
                Decoded::Attr(a) => vec![a],
                Decoded::Attrs(list) => list,
                Decoded::Expr(_) => {
                    return Err(err(
                        sites[i].span,
                        format!("macro `@{spelling}` returns an expression; {expected}"),
                    ));
                }
                Decoded::Block(_) | Decoded::Member(_) | Decoded::Members(_) => {
                    return Err(err(
                        sites[i].span,
                        format!("macro `@{spelling}` does not return an attribute; {expected}"),
                    ));
                }
            });
        }
    }
    // Attach highest index first, so replacing a run's element never shifts a site still to come.
    let mut order: Vec<usize> = (0..sites.len()).collect();
    order.sort_by_key(|&i| {
        (
            sites[i].module,
            sites[i].stmt,
            sites[i].slot,
            sites[i].index,
        )
    });
    order.reverse();
    for i in order {
        let site = &sites[i];
        let mut attached = Vec::new();
        for a in results[i].take().expect("every site produced a result") {
            let mut args = Vec::with_capacity(a.args.len());
            for text in a.args {
                args.push(parse_expr_text(&text, site.span).map_err(|m| err(site.span, m))?);
            }
            attached.push(Attr {
                name: a.name,
                name_span: site.name_span,
                args,
                span: site.span,
            });
        }
        attr_run_mut(&mut graph.modules[site.module].ast.stmts, site)?
            .splice(site.index..=site.index, attached);
    }
    Ok(())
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
    inject_meta_alias(graph, module);
}

/// The unconditional half of [`bind_meta_alias`]: bind `std.meta` under [`META_ALIAS`]. The macro
/// runner calls it directly for the entry when a generated-member driver builds `std.meta` VIEWS
/// there under that alias (a user module that imports only a protocol has no `std.meta` spelling).
fn inject_meta_alias(graph: &mut ModuleGraph, module: usize) {
    if graph.modules[module].ast.stmts.iter().any(|s| {
        matches!(&s.kind, StmtKind::Import(Import::Module { alias: Some(a), .. }) if a == META_ALIAS)
    }) {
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
/// own required members, parents, and whether it is a std protocol.
struct ProtocolFacts {
    /// A std module's protocol: its conformance is trusted library code.
    is_std: bool,
    /// Its required (body-less) member names.
    required: Vec<String>,
    /// Its required members marked `@generated_by`. A std protocol's listing drops mid-splice
    /// only for one of these (T5); its unmarked requirements keep the listing, as before.
    generated: Vec<String>,
    /// Its parent protocols (`protocol B(A):` → `[A]`), the supertrait rule's input.
    embeds: Vec<crate::ast::Bound>,
}

struct Protocols {
    required: HashSet<String>,
    /// Keyed by identity (declaring module, declared name): two protocols named `Schema` in
    /// different modules are different entries, never first-wins over each other (T2, D39).
    by_key: HashMap<(ModuleId, String), ProtocolFacts>,
}

fn protocols(graph: &ModuleGraph) -> Protocols {
    let mut out = Protocols {
        required: HashSet::new(),
        by_key: HashMap::new(),
    };
    for module in &graph.modules {
        for stmt in &module.ast.stmts {
            if let StmtKind::Protocol {
                name,
                methods,
                embeds,
                ..
            } = &stmt.kind
            {
                let required: Vec<String> = methods
                    .iter()
                    .filter(|m| m.body.is_none())
                    .map(|m| m.name.clone())
                    .collect();
                out.required.extend(required.iter().cloned());
                let generated: Vec<String> = methods
                    .iter()
                    .filter(|m| {
                        m.body.is_none() && m.attrs.iter().any(|a| a.name == "generated_by")
                    })
                    .map(|m| m.name.clone())
                    .collect();
                out.by_key
                    .entry((module.id.clone(), name.clone()))
                    .or_insert(ProtocolFacts {
                        is_std: module.is_std(),
                        required,
                        generated,
                        embeds: embeds.clone(),
                    });
            }
        }
    }
    out
}

/// The identity (declaring module, declared name) a protocol listing spelling names in
/// `listing_module`, or `None` when it names none (T2, D39).
///
/// A bare spelling is the module's own protocol declaration (a local declaration shadows an
/// import, as in [`resolve_macro`]), else the one `from`-import binding it (bare name or alias).
/// A dotted `prefix.Name` spelling goes through the one whole-module import bound as `prefix`:
/// its `as` alias, its last path segment, or the resolver's synthetic full-path bind (`a.b` for
/// `import a.b`), all of which arrive as [`ResolvedImport`]s. Zero or several DISTINCT identities
/// is `None`: an ambiguous or unknown spelling never triggers (no silent guess).
///
/// Own declarations are read from `table` (the keyed facts), not from the module's statements:
/// the runner takes a module's statements out of its graph before reducing them, but the table
/// was built from the whole graph first, so it still knows every declaration.
fn resolve_listed_protocol(
    graph: &ModuleGraph,
    table: &Protocols,
    listing_module: usize,
    spelling: &str,
) -> Option<(ModuleId, String)> {
    // A `::` spelling is already a checker identity key, never a source listing spelling.
    if spelling.contains("::") {
        return None;
    }
    let module = &graph.modules[listing_module];
    let mut found: Vec<(ModuleId, String)> = Vec::new();
    if let Some((prefix, member)) = spelling.rsplit_once('.') {
        for ri in &module.imports {
            let Import::Module { path, alias, .. } = &ri.import else {
                continue;
            };
            let bound = alias
                .as_deref()
                .unwrap_or_else(|| path.last().map(String::as_str).unwrap_or_default());
            if bound == prefix {
                let cand = (ri.target.clone(), member.to_string());
                if !found.contains(&cand) {
                    found.push(cand);
                }
            }
        }
    } else {
        let own = (module.id.clone(), spelling.to_string());
        if table.by_key.contains_key(&own) {
            return Some(own);
        }
        for ri in &module.imports {
            let Import::From { names, .. } = &ri.import else {
                continue;
            };
            for (member, alias) in names {
                if alias.as_deref().unwrap_or(member.as_str()) == spelling {
                    let cand = (ri.target.clone(), member.clone());
                    if !found.contains(&cand) {
                        found.push(cand);
                    }
                }
            }
        }
    }
    if found.len() == 1 {
        found.into_iter().next()
    } else {
        None
    }
}

/// Keep a type's protocol listing in the CHECK graph unless it is a USER protocol whose required
/// member is absent, or a STD protocol whose MARKED (`@generated_by`) required member is absent.
/// Absent means one of two things: the macro expander is mid-splice (the member is being generated),
/// or the program genuinely misses it (the final check, on the real graph, still reports that). A
/// std protocol otherwise stays listed: `Comparable`/`Hashable` derive their member, and a genuinely
/// missing unmarked std member is the final check's job; a marked std member (T5's `Schema`) is
/// mid-splice here, so its listing drops like a user protocol's. This check graph is never executed.
///
/// Dropping a listing must keep the graph SUPERTRAIT-CONSISTENT: the checker's parent rule is exact
/// (listing a child does not list its parent), so a kept child whose listed parent was dropped would
/// be rejected. Drop such a child too, transitively, so no kept listing names a dropped parent. The
/// fix is here, in the REDUCTION, not the checker: for a real program the parent rule is correct,
/// and the final check on the real graph still reports a genuinely missing member or parent.
fn keep_listings(
    protocols: &mut Vec<crate::ast::ListedProtocol>,
    methods: &[FnDecl],
    table: &Protocols,
    graph: &ModuleGraph,
    listing_module: usize,
) {
    // Each listing is matched to its facts by identity (T2): resolve its spelling in the module
    // that WROTE the type, then key the table by (declaring module, declared name). An
    // unresolvable spelling has no facts and stays listed, as a bare-name miss did before.
    let identity = |lp: &crate::ast::ListedProtocol| {
        resolve_listed_protocol(graph, table, listing_module, &lp.bound.name)
    };
    let absent = |lp: &crate::ast::ListedProtocol| match identity(lp)
        .and_then(|key| table.by_key.get(&key))
    {
        Some(facts) => {
            let missing = |name: &str| !methods.iter().any(|m| m.name == name);
            if facts.is_std {
                facts.generated.iter().any(|name| missing(name))
            } else {
                facts.required.iter().any(|name| missing(name))
            }
        }
        None => false,
    };
    let mut dropped: HashSet<(ModuleId, String)> = protocols
        .iter()
        .filter(|lp| absent(lp))
        .filter_map(&identity)
        .collect();
    // Drop a kept child whose listed PARENT was dropped, until nothing changes. A cycle adds at
    // most one protocol per pass and `dropped` only grows, so a cyclic embed chain terminates.
    // An embed spelling is written in the CHILD protocol's declaring module, so it resolves there,
    // not in the listing type's module.
    loop {
        let mut grew = false;
        for lp in protocols.iter() {
            let Some(key) = identity(lp) else {
                continue;
            };
            if dropped.contains(&key) {
                continue;
            }
            if let Some(facts) = table.by_key.get(&key)
                && let Some(declaring) = graph.modules.iter().position(|m| m.id == key.0)
                && facts.embeds.iter().any(|p| {
                    resolve_listed_protocol(graph, table, declaring, &p.name)
                        .is_some_and(|parent| dropped.contains(&parent))
                })
            {
                dropped.insert(key);
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }
    protocols.retain(|lp| identity(lp).is_none_or(|key| !dropped.contains(&key)));
}

/// Build the CHECK graph's entry module: imports, type declarations as written (methods no protocol
/// requires are dropped, so a helper calling a user method still fails), the reachable fns/lets, and
/// the driver. Field and parameter defaults are cleared to match the run graph.
fn check_reduce(
    stmts: Vec<Stmt>,
    kept: &Kept,
    table: &Protocols,
    graph: &ModuleGraph,
    listing_module: usize,
) -> Vec<Stmt> {
    stmts
        .into_iter()
        .filter_map(|mut stmt| {
            if let StmtKind::Import(_) = &stmt.kind {
                return Some(stmt);
            }
            if matches!(&stmt.kind, StmtKind::Struct { .. } | StmtKind::Enum { .. }) {
                check_type(&mut stmt, table, graph, listing_module);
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
    graph: &ModuleGraph,
    listing_module: usize,
) -> Vec<Stmt> {
    stmts
        .into_iter()
        .filter_map(|mut stmt| {
            if let StmtKind::Import(_) = &stmt.kind {
                return Some(stmt);
            }
            if matches!(&stmt.kind, StmtKind::Struct { .. } | StmtKind::Enum { .. }) {
                check_type(&mut stmt, table, graph, listing_module);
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
fn check_type(stmt: &mut Stmt, table: &Protocols, graph: &ModuleGraph, listing_module: usize) {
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
        keep_listings(protocols, methods, table, graph, listing_module);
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
        keep_listings(protocols, methods, table, graph, listing_module);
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

/// Bind a dep module's macro into the entry for the synthesized driver (T1, D40): a `from`-import
/// under an unspellable alias, so the user imports only the PROTOCOL and no user binding can shadow
/// the driver's callee. The span is synthesized (nowhere), like the `$meta` alias: the checker does
/// not register a nowhere span in `import_binds`, so it never pairs with or collides with a real
/// import.
fn inject_macro_alias(graph: &mut ModuleGraph, entry: usize, home: usize, decl: &str, alias: &str) {
    let dotted = graph.modules[home].dotted.clone();
    inject_from_alias(graph, entry, &dotted, decl, alias);
}

/// Bind the `std.meta.Item` enum type under [`ITEM_ALIAS`] in the entry: the driver's
/// `Item.Struct(view)` variant path cannot go through a module alias.
fn inject_item_alias(graph: &mut ModuleGraph, entry: usize) {
    inject_from_alias(
        graph,
        entry,
        &["std".to_string(), "meta".to_string()],
        "Item",
        ITEM_ALIAS,
    );
}

/// Bind `decl` from the module at `dotted` under `alias` in `entry` (see [`inject_macro_alias`]).
fn inject_from_alias(
    graph: &mut ModuleGraph,
    entry: usize,
    dotted: &[String],
    decl: &str,
    alias: &str,
) {
    let Some(home) = graph.modules.iter().position(|m| m.dotted == dotted) else {
        return;
    };
    let span = Span::default();
    let import = Import::From {
        path: dotted.to_vec(),
        names: vec![(decl.to_string(), Some(alias.to_string()))],
        name_spans: vec![span],
    };
    graph.modules[entry].ast.stmts.insert(
        0,
        Stmt {
            kind: StmtKind::Import(import.clone()),
            span,
        },
    );
    let target = graph.modules[home].id.clone();
    graph.modules[entry].imports.push(ResolvedImport {
        target,
        import,
        span,
    });
}

/// The synthesized drivers, ONE per job: `fn <base>_<k>(): print(<callee>(<arg>…).encode())`. `args`
/// are already `std.meta` values: quoted source expressions for a `@macro` call, or compiler-built
/// views for `@generated_by`. A macro declared to return `List[Member]` gets a `for` loop that
/// prints one (source, wire) pair per member; every other return type keeps the expression driver
/// byte for byte. All drivers live in one program (one compile); each runs in its own fresh VM (own
/// state and fuel), so a batch keeps per-call-site semantics.
fn driver_stmts(
    callee: &str,
    jobs: &[(Span, Vec<Expr>)],
    base: &str,
    with_source: bool,
    shape: DriverShape,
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
                            callee: Box::new(Expr::new(ExprKind::Ident(callee.to_string()), span)),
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
            if matches!(shape, DriverShape::Members | DriverShape::Attrs) {
                // A returned LIST (`List[Member]`, `List[Attr]`): one (source, wire) pair per
                // element. The driver has no parameters, so its loop binder cannot collide.
                let element = || Expr::new(ExprKind::Ident(ELEMENT_BINDING.to_string()), span);
                let mut loop_body = Vec::new();
                if with_source {
                    loop_body.push(Stmt {
                        kind: StmtKind::Expr(print(method(element(), "to_source"))),
                        span,
                    });
                }
                loop_body.push(Stmt {
                    kind: StmtKind::Expr(print(method(element(), "encode"))),
                    span,
                });
                body.push(Stmt {
                    kind: StmtKind::For {
                        target: Pattern::Ident(ELEMENT_BINDING.to_string(), span, NodeId::fresh()),
                        iter: result(),
                        body: loop_body,
                    },
                    span,
                });
            } else {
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
            }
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

/// The loop binder of a returned-list driver: `for macro_element in macro_result`.
const ELEMENT_BINDING: &str = "macro_element";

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

/// std.meta's `compile_error` panic prefix: `[compile_error] <line>:<col>:<file> <message>`.
const COMPILE_ERROR_MARK: &str = "[compile_error] ";

/// The span and message a `compile_error` panic carries, or `None` for any other panic.
///
/// A Chezzi panic has no structured payload, so the requested span travels in the message text
/// (std/meta.chz's `compile_error` is the only writer of this prefix). `file` is the span's owning
/// module (`0` = synthesized): a listing field's span is the entry's, a protocol member's signature
/// is the marking's, and either diagnostic must name the file that owns it. `fallback` is the
/// invocation span: a synthesized `Span(0, 0)` points nowhere, so that diagnostic goes there.
fn compile_error_at(message: &str, fallback: Span) -> Option<(Span, String)> {
    let rest = message.strip_prefix(COMPILE_ERROR_MARK)?;
    let (pos, text) = rest.split_once(' ')?;
    let mut parts = pos.split(':');
    let line: u32 = parts.next()?.parse().ok()?;
    let col: u32 = parts.next()?.parse().ok()?;
    let file: u32 = parts.next()?.parse().ok()?;
    let span = if line == 0 && col == 0 {
        fallback
    } else {
        Span {
            line,
            col,
            file: if file == 0 { fallback.file } else { file },
        }
    };
    Some((span, text.to_string()))
}

/// A macro's decoded result. An expression is the only legal result at a call site; a statement
/// block (an indented `@quote:` body) is legal only as a `@generated_by` member body (plan D35),
/// a member list is legal only as a derive result that splices whole members (plan D36/T33), and
/// an attribute (or attribute list) is legal only in declaration-attribute position (T2).
enum Decoded {
    Expr(Expr),
    Block(Vec<Stmt>),
    /// One wire `member` line. Aggregated into `Members` by [`decode_lines`] before splicing.
    Member(QuotedMember),
    Members(Vec<QuotedMember>),
    /// One wire `attr` line. Aggregated into `Attrs` by [`decode_lines`] before attachment.
    Attr(QuotedAttr),
    Attrs(Vec<QuotedAttr>),
}

/// One `std.meta.Attr` a declaration-position macro returned (T2): the name the derive reads and
/// each argument's source text, parsed back into an `Expr` when the attribute is attached.
struct QuotedAttr {
    name: String,
    args: Vec<String>,
}

/// One `std.meta.Member` a macro returned (plan D36): its already-parsed signature, its optional
/// statement body, and the wire span that its name and diagnostics use.
struct QuotedMember {
    name: String,
    params: Vec<Param>,
    ret: Option<Type>,
    type_params: Vec<String>,
    /// Rendered `where` entries, carried faithfully for T34 to turn into real bounds. The splice
    /// leaves them out on purpose until that milestone (a textual bound is not a `TypeParam` yet).
    #[allow(dead_code)]
    where_bounds: Vec<String>,
    body: Option<Vec<Stmt>>,
    span: Span,
}

/// The driver form chosen at synthesis from the macro's DECLARED return type (plan D36/T33): the
/// decoder then selects by the wire's own tag, never by the job.
#[derive(Clone, Copy, PartialEq, Eq)]
enum DriverShape {
    /// `-> std.meta.Expr` (today's shape, including a Block result).
    Expr,
    /// `-> std.meta.Member`: one member printed.
    Member,
    /// `-> List[std.meta.Member]`: one (source, wire) pair per member.
    Members,
    /// `-> std.meta.Attr`: one attribute printed (T2).
    Attr,
    /// `-> List[std.meta.Attr]`: one (source, wire) pair per attribute.
    Attrs,
}

/// The driver form for a macro fn: a syntactic match on the module's own spelling of `Member` or
/// `Attr` (the same spelling discipline `MetaNames` uses). Anything else keeps today's expression
/// driver.
fn driver_shape(stmts: &[Stmt], decl: &FnDecl) -> DriverShape {
    let Some(ret) = &decl.ret else {
        return DriverShape::Expr;
    };
    let text = type_source(ret);
    for (member, single, list) in [
        ("Member", DriverShape::Member, DriverShape::Members),
        ("Attr", DriverShape::Attr, DriverShape::Attrs),
    ] {
        for spelling in crate::desugar::meta_member_names(stmts, member) {
            if text == spelling {
                return single;
            }
            if text == format!("List[{spelling}]") {
                return list;
            }
        }
    }
    DriverShape::Expr
}

/// Decode one macro result (`text`) into an expression, a statement block or one member.
fn decode(text: &str, span: Span, macro_name: &str) -> Result<Decoded, String> {
    let mut d = Wire {
        bytes: text.as_bytes(),
        pos: 0,
        file: span.file,
        macro_name,
    };
    let result = d.result()?;
    d.ws();
    if d.pos != d.bytes.len() {
        return Err(format!(
            "macro `@{macro_name}` returned trailing data at byte {}",
            d.pos
        ));
    }
    Ok(result)
}

/// Parse one type's source text with the ONE parser (plan T33): synthesize a one-parameter fn and
/// read that parameter's annotation, exactly as `compiler/derive.rs` parses a synthesized method.
/// No second type parser exists, and a hand-built member whose text is not one type is refused
/// here rather than reaching the checker with a made-up AST.
fn parse_type_text(text: &str, span: Span) -> Result<Type, String> {
    if text.contains('\n') || text.contains('\r') {
        return Err(format!("a member's type `{text}` must be one line"));
    }
    let src = format!("fn type_probe(x: {text}):\n    pass\n");
    let (module, _) =
        crate::parser::parse_module_source(&src, span.file, &|_| false).map_err(|e| match e {
            crate::parser::SourceError::Lex(e) => {
                format!("a member's type `{text}` does not lex: {}", e.message)
            }
            crate::parser::SourceError::Parse(e) => {
                format!("a member's type `{text}` does not parse: {}", e.message)
            }
        })?;
    let mut stmts = module.stmts;
    if stmts.len() != 1 {
        return Err(format!("a member's type `{text}` is not one type"));
    }
    let Some(Stmt {
        kind: StmtKind::Fn(decl),
        ..
    }) = stmts.pop()
    else {
        return Err(format!("a member's type `{text}` is not one type"));
    };
    if decl.params.len() != 1 {
        return Err(format!("a member's type `{text}` is not one type"));
    }
    let Some(param) = decl.params.into_iter().next() else {
        return Err(format!("a member's type `{text}` is not one type"));
    };
    param
        .ty
        .ok_or_else(|| format!("a member's type `{text}` is not one type"))
}

/// Parse one expression's source text with the ONE parser (T2): an attribute macro returns each
/// argument as source text, and the attached `Attr` carries real `Expr`s like a written attribute.
fn parse_expr_text(text: &str, span: Span) -> Result<Expr, String> {
    if text.contains('\n') || text.contains('\r') {
        return Err(format!("an attribute argument `{text}` must be one line"));
    }
    let src = format!("fn attr_probe():\n    return {text}\n");
    let (module, _) =
        crate::parser::parse_module_source(&src, span.file, &|_| false).map_err(|e| match e {
            crate::parser::SourceError::Lex(e) => {
                format!("an attribute argument `{text}` does not lex: {}", e.message)
            }
            crate::parser::SourceError::Parse(e) => {
                format!(
                    "an attribute argument `{text}` does not parse: {}",
                    e.message
                )
            }
        })?;
    let mut stmts = module.stmts;
    if stmts.len() != 1 {
        return Err(format!(
            "an attribute argument `{text}` is not one expression"
        ));
    }
    let Some(Stmt {
        kind: StmtKind::Fn(decl),
        ..
    }) = stmts.pop()
    else {
        return Err(format!(
            "an attribute argument `{text}` is not one expression"
        ));
    };
    match decl.body.as_slice() {
        [
            Stmt {
                kind: StmtKind::Return(Some(e)),
                ..
            },
        ] => Ok(e.clone()),
        _ => Err(format!(
            "an attribute argument `{text}` is not one expression"
        )),
    }
}

/// Decode a driver's non-empty output lines. The driver prints each value as
/// `<source, if any> <wire>`, so walking back from the end pairs a wire with the line before it.
/// All members (or attributes) of a result become one `Decoded::Members` (or `Attrs`); one
/// expression or block stays itself.
fn decode_lines(
    lines: &[&str],
    with_source: bool,
    shape: DriverShape,
    span: Span,
    macro_name: &str,
) -> Result<(Decoded, Vec<String>), String> {
    let mut pieces: Vec<(Decoded, String)> = Vec::new();
    let mut i = lines.len();
    while i > 0 {
        let wire = lines[i - 1];
        i -= 1;
        let decoded = decode(wire, span, macro_name)?;
        let source = if with_source && i > 0 {
            i -= 1;
            lines[i].to_string()
        } else {
            String::new()
        };
        pieces.push((decoded, source));
    }
    pieces.reverse();
    if pieces.is_empty() {
        // A returned list may be empty (a member list's checker then reports the missing member);
        // an expression result with no output is the driver failing to return anything.
        match shape {
            DriverShape::Members => return Ok((Decoded::Members(Vec::new()), Vec::new())),
            DriverShape::Attrs => return Ok((Decoded::Attrs(Vec::new()), Vec::new())),
            DriverShape::Expr | DriverShape::Member | DriverShape::Attr => {
                return Err(format!("macro `@{macro_name}` returned no value"));
            }
        }
    }
    let mut members = Vec::new();
    let mut attrs = Vec::new();
    let mut sources = Vec::new();
    let mut single: Option<(Decoded, String)> = None;
    for (decoded, source) in pieces {
        match decoded {
            Decoded::Member(m) => {
                members.push(m);
                sources.push(source);
            }
            Decoded::Attr(a) => {
                attrs.push(a);
                sources.push(source);
            }
            Decoded::Expr(_) | Decoded::Block(_) => {
                if single.is_some() || !members.is_empty() || !attrs.is_empty() {
                    return Err(
                        "a macro result cannot mix returned members or attributes with an \
                         expression"
                            .to_string(),
                    );
                }
                single = Some((decoded, source));
            }
            Decoded::Members(_) | Decoded::Attrs(_) => {
                unreachable!("decode() returns one member or attribute, never an aggregate")
            }
        }
    }
    if !members.is_empty() && !attrs.is_empty() {
        return Err("a macro result cannot mix returned members with attributes".to_string());
    }
    if !members.is_empty() {
        return Ok((Decoded::Members(members), sources));
    }
    if !attrs.is_empty() {
        return Ok((Decoded::Attrs(attrs), sources));
    }
    let (decoded, source) = single.expect("a non-empty result is members, attributes or one value");
    Ok((decoded, vec![source]))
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

    /// A macro result, selected by its wire tag: `block` is a statement list, `member` is one
    /// returned member (plan D36), `attr` is one returned attribute (T2), anything else is one
    /// expression.
    fn result(&mut self) -> Result<Decoded, String> {
        self.ws();
        let save = self.pos;
        self.expect(b'(')?;
        let tag = self.word()?.to_string();
        self.pos = save;
        match tag.as_str() {
            "block" => self.block().map(Decoded::Block),
            "member" => self.member().map(Decoded::Member),
            "attr" => self.attr().map(Decoded::Attr),
            _ => self.expr().map(Decoded::Expr),
        }
    }

    /// `(attr |name| <n> |arg|…)` — one returned attribute (T2). Each argument is source text that
    /// the attach pass parses back into an `Expr`.
    fn attr(&mut self) -> Result<QuotedAttr, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "attr" {
            return Err(format!(
                "malformed attribute: expected `attr`, found `{word}`"
            ));
        }
        let name = self.wire()?;
        let n = self.count("attribute argument count")?;
        let mut args = Vec::with_capacity(n);
        for _ in 0..n {
            args.push(self.wire()?);
        }
        self.ws();
        self.expect(b')')?;
        Ok(QuotedAttr { name, args })
    }

    /// `(member <span> |name| <nparams> <param>… |ret| <ret span> <ntp> |tp|… <nwb> |wb|… <0|1 block>)`
    /// — one returned member, rebuilt as an ordinary function this splice can use.
    fn member(&mut self) -> Result<QuotedMember, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "member" {
            return Err(format!(
                "malformed member: expected `member`, found `{word}`"
            ));
        }
        let span = self.span()?;
        let name = self.wire()?;
        let n = self.count("parameter count")?;
        let mut params = Vec::with_capacity(n);
        for _ in 0..n {
            params.push(self.param()?);
        }
        let ret_text = self.wire()?;
        let ret_span = self.span()?;
        let ntp = self.count("type parameter count")?;
        let mut type_params = Vec::with_capacity(ntp);
        for _ in 0..ntp {
            type_params.push(self.wire()?);
        }
        let nwb = self.count("where-bound count")?;
        let mut where_bounds = Vec::with_capacity(nwb);
        for _ in 0..nwb {
            where_bounds.push(self.wire()?);
        }
        let has_body = self.word()? == "1";
        let body = if has_body { Some(self.block()?) } else { None };
        self.ws();
        self.expect(b')')?;
        let ret = if ret_text == "None" {
            None
        } else {
            Some(parse_type_text(&ret_text, ret_span)?)
        };
        Ok(QuotedMember {
            name,
            params,
            ret,
            type_params,
            where_bounds,
            body,
            span,
        })
    }

    /// `(param |name| <name span> |type| <type span>)` — one parameter of a returned member. `self`
    /// is stored un-annotated (Chezzi's receiver rule), whatever text its view carried.
    fn param(&mut self) -> Result<Param, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "param" {
            return Err(format!(
                "malformed parameter: expected `param`, found `{word}`"
            ));
        }
        let name = self.wire()?;
        let name_span = self.span()?;
        let ty_text = self.wire()?;
        let ty_span = self.span()?;
        self.ws();
        self.expect(b')')?;
        let ty = if crate::ast::is_self_name(&name) {
            None
        } else {
            Some(parse_type_text(&ty_text, ty_span)?)
        };
        Ok(Param {
            name,
            name_span,
            ty,
            default: None,
            is_variadic: false,
        })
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
            "block" => {
                return Err(
                    "a `block` is only legal as a generated member body, not as a nested expression"
                        .to_string(),
                );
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
        let n = self.count("element count")?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.expr()?);
        }
        Ok(out)
    }

    /// A count (`usize`) with the sanity guard every list in the wire shares: a count larger than the
    /// remaining bytes cannot describe a real element list.
    fn count(&mut self, what: &str) -> Result<usize, String> {
        let n: usize = self
            .word()?
            .parse()
            .map_err(|_| format!("malformed {what} in macro result"))?;
        if n > self.bytes.len() {
            return Err(format!("malformed {what} in macro result"));
        }
        Ok(n)
    }

    /// `(block <span> <count> <stmt>…)` — a generated member's statement body.
    fn block(&mut self) -> Result<Vec<Stmt>, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        if word != "block" {
            return Err(format!("malformed block: expected `block`, found `{word}`"));
        }
        let span = self.span()?;
        let n = self.count("statement count")?;
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            out.push(self.stmt(span)?);
        }
        self.ws();
        self.expect(b')')?;
        Ok(out)
    }

    /// `(stmt-let |name| <expr>)`, `(stmt-ret 0)` / `(stmt-ret 1 <expr>)`, `(stmt-plain <expr>)`.
    fn stmt(&mut self, span: Span) -> Result<Stmt, String> {
        self.ws();
        self.expect(b'(')?;
        let word = self.word()?.to_string();
        let kind = match word.as_str() {
            "stmt-let" => {
                let name = self.wire()?;
                let value = self.expr()?;
                StmtKind::Let {
                    target: Pattern::Ident(name, span, NodeId::fresh()),
                    ty: None,
                    value,
                    is_const: false,
                    doc: None,
                }
            }
            "stmt-ret" => {
                let has = self.word()? == "1";
                let value = if has { Some(self.expr()?) } else { None };
                StmtKind::Return(value)
            }
            "stmt-plain" => StmtKind::Expr(self.expr()?),
            other => return Err(format!("unknown statement `{other}` in macro result")),
        };
        self.ws();
        self.expect(b')')?;
        Ok(Stmt { kind, span })
    }

    /// `(arm <pat> <expr>)` repeated `count` times.
    fn arms(&mut self) -> Result<Vec<crate::ast::MatchExprArm>, String> {
        let n = self.count("arm count")?;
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
                let n = self.count("binding count")?;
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
mod generated;

// The wire decoder's tests live beside it; the behaviour tests are Chezzi (`tests/chz/meta`).
#[cfg(test)]
#[path = "macro_expand/tests.rs"]
mod tests;
