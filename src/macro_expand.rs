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
//! Scope: ONE module (plan D7). A `MacroCall` in another user module is refused by name. A macro may
//! not call another macro (macro-generated macros are a non-goal).

use crate::ast::{
    Attr, Expr, ExprKind, FnDecl, Import, MacroCallInfo, MethodSig, NodeId, Param, Pattern, Quote,
    Span, Stmt, StmtKind, Type, Variadic, visit_expr_all, visit_exprs_in_block,
    visit_exprs_in_block_all,
};
use crate::base::module_id::ResolvedImport;
use crate::native::HostConfig;
use crate::resolver::{ModuleGraph, ResolveError};
use crate::vm::{RunOutputRaw, on_vm_stack, run_built_with_fuel};
use std::collections::{HashMap, HashSet};

/// std modules a macro may not reach: they observe or mutate the world, which a compile-time macro
/// must not do (the experiment's purity rule).
const BANNED_MODULES: &[&str] = &[
    "io", "net", "os", "time", "rand", "process", "fs", "ffi", "uuid", "datetime", "crypto", "log",
    "request",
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
    let entry = graph.modules.len().saturating_sub(1);
    // Before anything reads the module: give its quotes an unshadowable spelling of std.meta.
    bind_meta_alias(graph, entry);
    refuse_cross_module_calls(graph, entry)?;
    refuse_nested_macros(&mut graph.modules[entry].ast.stmts)?;
    expand_generated_members(graph, entry)?;
    // Each expansion removes one call site and splices a node with no macro call in it (the wire
    // form has no macro tag), so the loop is bounded by the call sites present at the start. The
    // `+ 64` is a fuse against a future macro-returning-macro feature, not the normal budget.
    let mut budget = count_calls(&mut graph.modules[entry].ast.stmts) + 64;
    loop {
        let Some(call) = first_call(&mut graph.modules[entry].ast.stmts) else {
            return Ok(());
        };
        if budget == 0 {
            return Err(err(
                call.span,
                "macro expansion did not terminate: the expansion budget was exhausted".to_string(),
            ));
        }
        budget -= 1;
        let value = run_and_decode(graph, entry, &call)?;
        replace_by_id(&mut graph.modules[entry].ast.stmts, call.id, value);
    }
}

/// Resolve `entry` and expand its macros (resolve → expand → desugar). The CLI's one builder.
pub fn build_graph(
    entry: &std::path::Path,
    entry_source: Option<String>,
    root: Option<std::path::PathBuf>,
    packages: Option<crate::resolver::PackageSet>,
) -> Result<ModuleGraph, ResolveError> {
    let mut run = |g: &mut ModuleGraph| expand(g);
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

/// A `MacroCall` in a module other than the entry cannot be expanded (plan D7 has no cross-module
/// expansion). Refuse it by name at its own span instead of letting the compiler hit an unknown node.
fn refuse_cross_module_calls(graph: &mut ModuleGraph, entry: usize) -> Result<(), ResolveError> {
    for (idx, module) in graph.modules.iter_mut().enumerate() {
        if idx == entry || module.is_std() {
            continue;
        }
        if let Some(call) = first_call(&mut module.ast.stmts) {
            return Err(err(
                call.span,
                "`@macro` expansion is single-module in this build: a macro call must live in the \
                 module that defines the macro"
                    .to_string(),
            ));
        }
        if let Some(g) = marked_members(&module.ast.stmts)?.first() {
            return Err(err(
                g.attr_span,
                "`@generated_by` expansion is single-module in this build: the marked protocol \
                 must live in the module that lists it"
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
fn expand_generated_members(graph: &mut ModuleGraph, entry: usize) -> Result<(), ResolveError> {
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
    // cannot be mutated while its macro runs. Splice after all runs.
    let generated: Vec<(Target, FnDecl)> = {
        let names = MetaNames {
            stmts: &graph.modules[entry].ast.stmts,
            span: marked[0].sig.name_span,
        };
        let mut out: Vec<(Target, FnDecl)> = Vec::new();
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
            let driver = format!("$macro_gen_{}_{}", driver_tag(target), g.sig.name);
            let body = run_macro(
                graph,
                entry,
                &g.macro_name,
                g.sig.name_span,
                g.sig.name_span,
                vec![sig, item],
                &driver,
            )?;
            out.push((target, generated_method(&g.sig, body)));
        }
        out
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
            let Some(attr) = m.attrs.iter().find(|a| a.name == "generated_by") else {
                continue;
            };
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
                    "`@generated_by` takes a top-level macro name (cross-module macros are out \
                     of scope)"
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

fn run_and_decode(
    graph: &ModuleGraph,
    entry: usize,
    call: &MacroCallInfo,
) -> Result<Expr, ResolveError> {
    // A macro call's arguments are source expressions: each is captured as a syntax value.
    let args: Vec<Expr> = call
        .args
        .clone()
        .into_iter()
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
        .collect();
    let driver = format!("$macro_run_{}", call.id.0);
    run_macro(
        graph,
        entry,
        &call.name,
        call.name_span,
        call.span,
        args,
        &driver,
    )
}

/// Run `macro_name` with `args` (already `std.meta` VALUES, not source expressions) and decode its
/// returned syntax value. The `@generated_by` expander passes compiler-built views; a `@macro`
/// call passes quoted source.
#[allow(clippy::too_many_arguments)]
fn run_macro(
    graph: &ModuleGraph,
    entry: usize,
    macro_name: &str,
    name_span: Span,
    call_span: Span,
    args: Vec<Expr>,
    driver: &str,
) -> Result<Expr, ResolveError> {
    let mut runner = graph.clone();
    let table = protocols(&runner);
    let stmts = std::mem::take(&mut runner.modules[entry].ast.stmts);
    find_macro(&stmts, macro_name, name_span)?;
    let kept = reachable(&stmts, macro_name);
    sandbox_check(&stmts, &kept)?;
    // The CHECK graph keeps the module's declarations as written (only methods a protocol requires
    // are retained, so the method-less sandbox still refuses a helper calling a user method). The
    // RUN graph, built after the check, clears every method. Non-entry modules stay whole for the
    // check and are reduced afterwards, because reduction drops members an import still names.
    let mut out = check_reduce(stmts, &kept, &table);
    refuse_nested_calls(&mut out)?;
    out.push(driver_stmt(macro_name, &args, call_span, driver));
    runner.modules[entry].ast.stmts = out;
    crate::desugar::run(&mut runner).map_err(|e| err(call_span, e.message))?;
    // `compile_graph` assumes a checked graph: an undefined name or a type error in a helper used to
    // panic the compiler or carry a bad value into the wire decode. Errors in the entry module win,
    // so a diagnostic points at the user's helper, not at synthesized runner code.
    if let Err(errs) = crate::checker::check_graph(&runner) {
        let entry_file = runner.modules[entry].file;
        let first = errs
            .iter()
            .find(|e| e.span.file == entry_file)
            .unwrap_or(&errs[0]);
        return Err(err(first.span, first.message.clone()));
    }
    run_reduce(&mut runner, entry);
    let text = run_runner(&runner, driver, macro_name, call_span)?;
    decode(&text, call_span, macro_name).map_err(|message| err(call_span, message))
}

/// Bind `std.meta` under [`META_ALIAS`] in `entry`'s module, when it has a `@quote:` to lower.
///
/// A lowered quote spells its constructors with this module's `std.meta` import, and a parameter or
/// local named `Expr`, `Span`, `ExprKind`, `std` or `meta` would shadow it, making the quote build
/// from the wrong value. `$meta` is unspellable in Chezzi source, so nothing can shadow it. The
/// alias is prepended (the first matching import wins) and paired with the resolved import the
/// checker binds names from. The macro runner inherits it: its module is a clone of this one.
fn bind_meta_alias(graph: &mut ModuleGraph, entry: usize) {
    if graph.modules[entry].ast.stmts.iter().any(|s| {
        matches!(&s.kind, StmtKind::Import(Import::Module { alias: Some(a), .. }) if a == META_ALIAS)
    }) {
        return;
    }
    if !contains_quote(&mut graph.modules[entry].ast.stmts) {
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
    graph.modules[entry].ast.stmts.insert(
        0,
        Stmt {
            kind: StmtKind::Import(import.clone()),
            span,
        },
    );
    graph.modules[entry].imports.push(ResolvedImport {
        target: meta,
        import,
        span,
    });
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
                    // Only the signature is needed for conformance; the real body is checked once,
                    // after expansion. Stubbing keeps a macro with many members from re-checking
                    // every generated body at each expansion.
                    stub_body(m, "a macro runner does not run this method".to_string());
                }
                keep_listings(protocols, methods, table);
                return Some(stmt);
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

/// Turn the checked graph into the graph the runner EXECUTES: the entry keeps its declarations but
/// loses every method and protocol body (the sandbox), and a non-entry user module keeps only its
/// imports, type declarations and function DECLARATIONS, each body replaced by a panic that names the
/// function. The panic is how a helper calling another module's fn is refused at macro-run time
/// without a compiler panic; a stub cannot run user code. Std modules are never reduced.
fn run_reduce(graph: &mut ModuleGraph, entry: usize) {
    let stmts = std::mem::take(&mut graph.modules[entry].ast.stmts);
    graph.modules[entry].ast.stmts = stmts
        .into_iter()
        .map(|mut stmt| {
            if let StmtKind::Struct { methods, .. } = &mut stmt.kind {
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
            stmt
        })
        .collect();
    for idx in 0..graph.modules.len() {
        if idx == entry || graph.modules[idx].is_std() {
            continue;
        }
        let dotted = graph.modules[idx].dotted.join(".");
        let stmts = std::mem::take(&mut graph.modules[idx].ast.stmts);
        graph.modules[idx].ast.stmts = reduce_non_entry(stmts, &dotted);
    }
}

/// One non-entry user module for the run graph: imports and type declarations stay (a type may be
/// used in a helper's signature), methods go, and every top-level fn becomes a panicking stub so a
/// call across modules is refused by name instead of faulting in the compiler.
fn reduce_non_entry(stmts: Vec<Stmt>, dotted: &str) -> Vec<Stmt> {
    stmts
        .into_iter()
        .filter_map(|mut stmt| {
            if let StmtKind::Import(_) = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::TypeAlias { .. } = &stmt.kind {
                return Some(stmt);
            }
            if let StmtKind::Struct {
                fields, methods, ..
            } = &mut stmt.kind
            {
                for f in fields.iter_mut() {
                    f.default = None;
                }
                methods.clear();
                return Some(stmt);
            }
            if let StmtKind::Enum { methods, .. } = &mut stmt.kind {
                methods.clear();
                return Some(stmt);
            }
            if let StmtKind::Protocol { methods, .. } = &mut stmt.kind {
                for m in methods.iter_mut() {
                    m.body = None;
                }
                return Some(stmt);
            }
            if let StmtKind::Fn(decl) = &mut stmt.kind {
                for p in decl.params.iter_mut() {
                    p.default = None;
                }
                let message = format!(
                    "a macro may not call `{dotted}.{}`: the runner keeps only the entry module's \
                     functions (and std)",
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

fn find_macro<'a>(stmts: &'a [Stmt], name: &str, span: Span) -> Result<&'a FnDecl, ResolveError> {
    let mut found = None;
    for stmt in stmts {
        if let StmtKind::Fn(decl) = &stmt.kind
            && decl.name == name
        {
            found = Some(decl);
        }
    }
    let Some(decl) = found else {
        return Err(err(
            span,
            format!("unknown macro `@{name}`: no top-level fn `{name}` in this module"),
        ));
    };
    if !decl.attrs.iter().any(|a| a.name == "macro") {
        return Err(err(
            span,
            format!(
                "`@{name}` is a function, not a macro: mark it with a line `@macro` above its `fn`"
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

/// Refuse any reachable macro code that names a banned std module, or calls `print`.
fn sandbox_check(stmts: &[Stmt], kept: &Kept) -> Result<(), ResolveError> {
    let mut banned: Vec<(String, String)> = Vec::new();
    for stmt in stmts {
        let StmtKind::Import(import) = &stmt.kind else {
            continue;
        };
        match import {
            Import::Module { path, alias, .. } if is_banned(path) => {
                banned.push((
                    alias.clone().unwrap_or_else(|| path[1].clone()),
                    module_name(path).to_string(),
                ));
            }
            Import::From { path, names, .. } if is_banned(path) => {
                for (n, a) in names {
                    banned.push((
                        a.clone().unwrap_or_else(|| n.clone()),
                        module_name(path).to_string(),
                    ));
                }
            }
            Import::From { path, names, .. } if path == &["std".to_string()] => {
                for (m, a) in names {
                    if BANNED_MODULES.contains(&m.as_str()) {
                        banned.push((a.clone().unwrap_or_else(|| m.clone()), format!("std.{m}")));
                    }
                }
            }
            Import::Module { .. } | Import::From { .. } | Import::Variants { .. } => {}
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
                && let Some((_, module)) = banned.iter().find(|(b, _)| b == head)
            {
                offender = Some((
                    e.span,
                    format!(
                        "a macro may not use `{module}`: macros run sandboxed (no I/O, time, \
                         randomness, processes, networking or FFI)"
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

fn is_banned(path: &[String]) -> bool {
    path.len() == 2 && path[0] == "std" && BANNED_MODULES.iter().any(|m| *m == path[1])
}

fn module_name(path: &[String]) -> &'static str {
    // Only called for `is_banned(path)`; the match is exhaustive over `BANNED_MODULES`.
    match path.get(1).map(String::as_str) {
        Some("io") => "std.io",
        Some("net") => "std.net",
        Some("os") => "std.os",
        Some("time") => "std.time",
        Some("rand") => "std.rand",
        Some("process") => "std.process",
        Some("fs") => "std.fs",
        Some("ffi") => "std.ffi",
        Some("uuid") => "std.uuid",
        Some("datetime") => "std.datetime",
        Some("crypto") => "std.crypto",
        Some("log") => "std.log",
        Some(_) => "std.request",
        None => "a banned std module",
    }
}

/// The synthesized driver: `fn <name>(): print(<macro>(<arg>…).encode())`. `args` are already
/// `std.meta` values: a quoted source expression for a `@macro` call, or a compiler-built view for
/// `@generated_by`.
fn driver_stmt(macro_name: &str, args: &[Expr], span: Span, driver: &str) -> Stmt {
    let call = Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(ExprKind::Ident(macro_name.to_string()), span)),
            args: args.to_vec(),
            named: Vec::new(),
            type_args: Vec::new(),
            bracket: None,
        },
        span,
    );
    let encode = Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(
                ExprKind::Field {
                    obj: Box::new(call),
                    name: "encode".to_string(),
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
    );
    let print = Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(ExprKind::Ident("print".to_string()), span)),
            args: vec![encode],
            named: Vec::new(),
            type_args: Vec::new(),
            bracket: None,
        },
        span,
    );
    Stmt {
        kind: StmtKind::Fn(FnDecl {
            name: driver.to_string(),
            attrs: Vec::<Attr>::new(),
            name_span: span,
            type_params: Vec::new(),
            where_bounds: Vec::new(),
            params: Vec::<Param>::new(),
            ret: None,
            body: vec![Stmt {
                kind: StmtKind::Expr(print),
                span,
            }],
            is_generator: false,
            is_test: false,
            inline_expr_body: false,
            doc: None,
        }),
        span,
    }
}

/// Compile and run the runner program; return its captured stdout.
fn run_runner(
    runner: &ModuleGraph,
    driver: &str,
    macro_name: &str,
    span: Span,
) -> Result<String, ResolveError> {
    let driver = driver.to_string();
    let graph = runner.clone();
    let out: RunOutputRaw = on_vm_stack(move || {
        run_built_with_fuel(
            || crate::compiler::compile_graph(&graph),
            HostConfig::default(),
            Some(&driver),
            false,
            Some(MACRO_FUEL),
        )
    });
    let (stdout, _stderr, result, _code) = out;
    if let Err(e) = result {
        // A deliberate `compile_error(msg, span)` carries the span it named in the panic text; a
        // real panic or a sandbox abort is reported at the invocation.
        return match compile_error_at(&e.message, span) {
            Some((at, message)) => Err(err(at, message)),
            None => Err(err(
                span,
                format!("macro `@{macro_name}` failed while running: {}", e.message),
            )),
        };
    }
    let text = String::from_utf8_lossy(&stdout);
    // The wire form is the driver's LAST emitted line (a macro may not print, but tolerate a stray
    // line from a std helper rather than decoding the wrong one).
    let line = text
        .lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .to_string();
    if line.is_empty() {
        return Err(err(
            span,
            format!("macro `@{macro_name}` returned no value"),
        ));
    }
    Ok(line)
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
            // The experiment is single-module; every decoded node belongs to the call site's file.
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

// The wire decoder's tests live beside it; the behaviour tests are Chezzi (`tests/chz/meta`).
#[cfg(test)]
#[path = "macro_expand/tests.rs"]
mod tests;
