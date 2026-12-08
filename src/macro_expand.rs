//! `@macro` expansion — the compile-time runner (plan M3).
//!
//! The pipeline is resolve → **expand** → desugar → check → compile. This module is the expand step,
//! and it lives in the root crate because it EXECUTES Chezzi code: a macro fn is compiled into a
//! throwaway program and run on the existing VM (plan D5), then its returned `std.meta.Expr` is
//! decoded back into AST and spliced over the call site.
//!
//! The throwaway program is the real module graph with its entry module reduced to what the macro
//! needs — imports, type declarations, top-level bindings, and the fns reachable from the macro by
//! a same-module call — plus one synthesized driver `fn` that calls the macro and prints the wire
//! form of its result ([`std.meta` `Expr.encode`](std/meta.chz)). Running it therefore touches no
//! user top-level code and no user I/O.
//!
//! Sandbox (M3, syntactic): a reachable macro fn may not reference `std.io`/`std.net`/`std.os`/
//! `std.time`/`std.rand`/`std.process`/`std.fs`/`std.ffi` or call the universe `print`. Macros are
//! pure; `compile_error` (a `panic`) is how one reports failure. A runtime step limit is M7.
//!
//! Scope: ONE module (plan D7). A `MacroCall` in another user module is refused by name. A macro may
//! not call another macro (macro-generated macros are a non-goal).

use crate::ast::{
    Attr, Expr, ExprKind, FnDecl, Import, MacroCallInfo, NodeId, Param, Quote, Span, Stmt,
    StmtKind, visit_exprs, visit_exprs_in_block,
};
use crate::native::HostConfig;
use crate::resolver::{ModuleGraph, ResolveError};
use crate::vm::{RunOutputRaw, on_vm_stack, run_built};
use std::collections::{HashMap, HashSet};

/// How many macro calls one program may expand before the fixpoint is declared runaway. The step
/// budget inside a macro's own body is M7; this one bounds the expansion loop itself.
const MAX_EXPANSIONS: usize = 64;

/// std modules a macro may not reach: they observe or mutate the world, which a compile-time macro
/// must not do (the experiment's purity rule).
const BANNED_MODULES: &[&str] = &["io", "net", "os", "time", "rand", "process", "fs", "ffi"];

/// `pub fn expand` — rewrite every `MacroCall` in `graph`'s entry module, in source order, until none
/// remain. Runs before desugar, so the spliced AST is desugared/checked like written code.
pub fn expand(graph: &mut ModuleGraph) -> Result<(), ResolveError> {
    let entry = graph.modules.len().saturating_sub(1);
    refuse_cross_module_calls(graph, entry)?;
    refuse_nested_macros(&mut graph.modules[entry].ast.stmts)?;
    let mut expansions = 0usize;
    loop {
        let Some(call) = first_call(&mut graph.modules[entry].ast.stmts) else {
            return Ok(());
        };
        if expansions >= MAX_EXPANSIONS {
            return Err(err(
                call.span,
                format!(
                    "macro expansion did not finish within {MAX_EXPANSIONS} calls; a macro cannot \
                     expand to another call of itself"
                ),
            ));
        }
        expansions += 1;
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

// ----- running one macro ---------------------------------------------------------------

fn run_and_decode(
    graph: &ModuleGraph,
    entry: usize,
    call: &MacroCallInfo,
) -> Result<Expr, ResolveError> {
    let driver = format!("$macro_run_{}", call.id.0);
    let mut runner = graph.clone();
    let stmts = std::mem::take(&mut runner.modules[entry].ast.stmts);
    runner.modules[entry].ast.stmts = runner_module(stmts, call, &driver)?;
    crate::desugar::run(&mut runner).map_err(|e| err(call.span, e.message))?;
    let text = run_runner(&runner, &driver, call)?;
    decode(&text, call).map_err(|message| err(call.span, message))
}

/// Build the throwaway entry module: imports + declarations + the macro's reachable fns + the driver.
fn runner_module(
    stmts: Vec<Stmt>,
    call: &MacroCallInfo,
    driver: &str,
) -> Result<Vec<Stmt>, ResolveError> {
    find_macro(&stmts, &call.name, call.name_span)?;
    let reachable = reachable_fns(&stmts, &call.name);
    sandbox_check(&stmts, &reachable)?;
    let mut out: Vec<Stmt> = Vec::with_capacity(stmts.len());
    for stmt in stmts {
        let keep = if let StmtKind::Fn(decl) = &stmt.kind {
            reachable.contains(&decl.name)
        } else {
            // Imports and type-level declarations are needed by whatever the macro reaches. A
            // top-level binding may feed a helper (`COUNTER := 0`); its initializer is macro state,
            // not the user program's side effects. Executable top-level statements are dropped.
            matches!(
                &stmt.kind,
                StmtKind::Import(_)
                    | StmtKind::Struct { .. }
                    | StmtKind::Enum { .. }
                    | StmtKind::Protocol { .. }
                    | StmtKind::TypeAlias { .. }
                    | StmtKind::Native(_)
                    | StmtKind::NativeStruct { .. }
                    | StmtKind::NativeEnum { .. }
                    | StmtKind::NativeType { .. }
                    | StmtKind::Extern { .. }
                    | StmtKind::Let { .. }
            )
        };
        if keep {
            // A top-level binding whose initializer is a macro call belongs to the user program, not
            // to the macro's environment; drop it from the runner copy (it expands in the real one).
            let mut stmt = stmt;
            if let StmtKind::Let { value, .. } = &mut stmt.kind
                && expr_has_call(value)
            {
                continue;
            }
            out.push(stmt);
        }
    }
    // The runner compiles the kept AST, so no `MacroCall` may survive in it:
    // - a helper calling a macro is macro-generated macros (a non-goal) — refused by name;
    // - a call in a type's method, a protocol default or a top-level binding is USER code that the
    //   macro does not need — dropped from the runner copy (it expands normally in the real module).
    for stmt in out.iter_mut() {
        let mut bad: Option<MacroCallInfo> = None;
        if let StmtKind::Fn(decl) = &mut stmt.kind {
            if reachable.contains(&decl.name) {
                bad = first_call(&mut decl.body);
            }
        } else if let StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. } =
            &mut stmt.kind
        {
            methods.retain_mut(|m| first_call(&mut m.body).is_none());
        } else if let StmtKind::NativeStruct { bodied_methods, .. } = &mut stmt.kind {
            bodied_methods.retain_mut(|m| first_call(&mut m.body).is_none());
        } else if let StmtKind::Protocol { methods, .. } = &mut stmt.kind {
            for m in methods.iter_mut() {
                if let Some(body) = &mut m.body
                    && first_call(body).is_some()
                {
                    m.body = None;
                }
            }
        }
        if let Some(inner) = bad {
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
    out.push(driver_stmt(&call.name, &call.args, call.span, driver)?);
    Ok(out)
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

/// Does this expression contain an unexpanded `MacroCall` anywhere in its subtree?
fn expr_has_call(e: &mut Expr) -> bool {
    let mut found = false;
    visit_exprs(e, &mut |x| {
        if matches!(x.kind, ExprKind::MacroCall { .. }) {
            found = true;
            false
        } else {
            true
        }
    });
    found
}

/// Names of same-module top-level fns reachable from `root` by a bare-name call.
fn reachable_fns(stmts: &[Stmt], root: &str) -> HashSet<String> {
    let tops: HashMap<String, usize> = stmts
        .iter()
        .enumerate()
        .filter_map(|(i, s)| {
            if let StmtKind::Fn(d) = &s.kind {
                Some((d.name.clone(), i))
            } else {
                None
            }
        })
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut work = vec![root.to_string()];
    // `stmts` is borrowed immutably here; `visit_exprs` wants `&mut`. The call graph is read from a
    // clone of each body, which keeps that boundary honest and costs one copy per fn visited.
    while let Some(name) = work.pop() {
        if !seen.insert(name.clone()) {
            continue;
        }
        let Some(&idx) = tops.get(&name) else {
            continue;
        };
        let StmtKind::Fn(decl) = &stmts[idx].kind else {
            continue;
        };
        let mut body = decl.body.clone();
        let mut called: Vec<String> = Vec::new();
        visit_exprs_in_block(&mut body, &mut |e| {
            if let ExprKind::Call { callee, .. } = &e.kind
                && let ExprKind::Ident(n) = &callee.kind
                && tops.contains_key(n)
            {
                called.push(n.clone());
            }
            true
        });
        for n in called {
            if !seen.contains(&n) {
                work.push(n);
            }
        }
    }
    seen
}

/// Refuse any reachable macro code that names a banned std module, or calls `print`.
fn sandbox_check(stmts: &[Stmt], reachable: &HashSet<String>) -> Result<(), ResolveError> {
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
            reachable.contains(&decl.name)
        } else {
            matches!(&stmt.kind, StmtKind::Let { .. })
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
            if let ExprKind::Call { callee, .. } = &e.kind
                && matches!(&callee.kind, ExprKind::Ident(n) if n == "print")
            {
                offender = Some((
                    e.span,
                    "a macro may not print: it must be pure (use `compile_error` to report failure)"
                        .to_string(),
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
    // Only called for a banned `path == ["std", member]`; leak-free: the strings are static.
    match path.get(1).map(String::as_str) {
        Some("io") => "std.io",
        Some("net") => "std.net",
        Some("os") => "std.os",
        Some("time") => "std.time",
        Some("rand") => "std.rand",
        Some("process") => "std.process",
        Some("fs") => "std.fs",
        Some("ffi") => "std.ffi",
        _ => "a banned std module",
    }
}

/// The synthesized driver: `fn <name>(): print(<macro>(<quoted arg>…).encode())`.
fn driver_stmt(
    macro_name: &str,
    args: &[Expr],
    span: Span,
    driver: &str,
) -> Result<Stmt, ResolveError> {
    let quoted: Vec<Expr> = args
        .iter()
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
    let call = Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(ExprKind::Ident(macro_name.to_string()), span)),
            args: quoted,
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
    Ok(Stmt {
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
    })
}

/// Compile and run the runner program; return its captured stdout.
fn run_runner(
    runner: &ModuleGraph,
    driver: &str,
    call: &MacroCallInfo,
) -> Result<String, ResolveError> {
    let driver = driver.to_string();
    let graph = runner.clone();
    let out: RunOutputRaw = on_vm_stack(move || {
        run_built(
            || crate::compiler::compile_graph(&graph),
            HostConfig::default(),
            Some(&driver),
            false,
        )
    });
    let (stdout, _stderr, result, _code) = out;
    if let Err(e) = result {
        return Err(err(
            call.span,
            format!("macro `@{}` failed while running: {}", call.name, e.message),
        ));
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
            call.span,
            format!("macro `@{}` returned no value", call.name),
        ));
    }
    Ok(line)
}

// ----- decoding the wire form ----------------------------------------------------------

/// One expression kind's payload, decoded into an `ExprKind` (children are already decoded).
fn decode(text: &str, call: &MacroCallInfo) -> Result<Expr, String> {
    let mut d = Wire {
        bytes: text.as_bytes(),
        pos: 0,
        call,
    };
    let expr = d.expr()?;
    d.ws();
    if d.pos != d.bytes.len() {
        return Err(format!(
            "macro `@{}` returned trailing data at byte {}",
            call.name, d.pos
        ));
    }
    Ok(expr)
}

struct Wire<'a> {
    bytes: &'a [u8],
    pos: usize,
    call: &'a MacroCallInfo,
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
            file: self.call.span.file,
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
            "other" => {
                let text = self.wire()?;
                return Err(format!(
                    "macro `@{}` returned an opaque node `{text}`, which this build cannot splice",
                    self.call.name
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
