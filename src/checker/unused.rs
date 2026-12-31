//! TICKET-090 — the unused-local warning (Rust's shape: `unused variable`, or rustc's `function 'f' is never used` for a nested `fn`; never Go's error).
//!
//! A separate SYNTACTIC pass over one module's statements, run once per module after the type-check
//! loop. It is not folded into inference because inference re-checks fn bodies (return-inference
//! pass, pass 2, speculative probes) and calls `lookup` for non-reading purposes; a lexical walk
//! reads each identifier exactly once.
//!
//! The warn/silent table is measured against the runtime (`docs/reference/syntax/` §"Unused locals warn"):
//! candidates are fn-local and block-local `:=`/`let` names, nested `fn` names and `for` loop
//! variables. Never a candidate: module-scope bindings (an importer may read them), parameters (Go
//! does not warn), `match`/`wait`/comprehension bindings, and any `_`-prefixed name. A call inside a
//! nested fn's own body is not a read of its name (rustc `dead_code`). A plain `=` is a write, not a
//! read; a compound `+=` counts as a read (Go counts it as a use).

use crate::ast::{
    Block, ClosureBody, DeferTarget, Expr, ExprKind, FnDecl, Import, Param, Pattern, Span,
    SpawnTarget, Stmt, StmtKind, WaitArmKind, written_path,
};
use crate::compiler::chunk_exprs;
use crate::lexer::IdentWords;
use std::collections::{HashMap, HashSet};

/// What a never-read binding reports: rustc's `unused_variables` for a local, `dead_code` for a
/// nested `fn`.
#[derive(Clone, Copy)]
enum Report {
    /// A binding that shadows but is never reported (a parameter, a `match` binding…).
    Never,
    Variable,
    Function,
}

struct Binding {
    name: String,
    span: Span,
    report: Report,
    read: bool,
}

#[derive(Default)]
struct Scan {
    /// Lexical scope stack of indices into `all`. Empty at module scope, whose bindings are never
    /// candidates, so a name that resolves nowhere is a module global or a builtin.
    scopes: Vec<Vec<usize>>,
    all: Vec<Binding>,
}

/// Every never-read local of the module, as `(span of the binding, warning text)`, in source order.
pub(super) fn unused_locals(stmts: &[Stmt]) -> Vec<(Span, String)> {
    let mut s = Scan::default();
    s.block_items(stmts);
    s.all
        .into_iter()
        .filter(|b| !b.read)
        .filter_map(|b| {
            let name = &b.name;
            let msg = match b.report {
                Report::Never => return None,
                Report::Variable => format!(
                    "unused variable '{name}': it is never read; prefix it with '_' if that is intended"
                ),
                Report::Function => {
                    format!("function '{name}' is never used; prefix it with '_' if that is intended")
                }
            };
            Some((b.span, msg))
        })
        .collect()
}

/// Every import of the module whose bound name stands nowhere else in it, as `(span of the name,
/// warning text)`, in source order. `words` are the identifiers of the module's source and of the
/// macro output spliced into it, so a use that is gone before the check (a macro call, a quote)
/// counts. A name that is spelled but means something else hides the warning: it never fires on an
/// import that is used.
///
/// `used` are the import statements that count as used although nothing names them
/// (`ModuleGraph::default_bringers`). When one name of such a statement is used, the statement stays,
/// so its other names are judged as usual. `kept` are the statements that never warn: a front file holds
/// them for its importers (`resolver::is_for_importers`).
///
/// Two spellings say the import is wanted as it is, so they never warn: a name with an alias
/// (`import f as f from a`, `import f as g from a`) is passed on to the importers of this module, and
/// a `_` name (`import a as _`) only runs `a`. A whole-module import and a variant import are no
/// members of this module, so their alias passes nothing on.
pub(super) fn unused_imports(
    stmts: &[Stmt],
    words: &IdentWords,
    used: &[Span],
    kept: &[Span],
) -> Vec<(Span, String)> {
    // Line 0 is an import that a macro splice added; no one wrote it.
    let imports = || {
        stmts.iter().filter_map(|s| {
            if let StmtKind::Import(import) = &s.kind
                && s.span.line != 0
            {
                return Some((s.span, import));
            }
            None
        })
    };
    let mut uses: HashMap<&str, i64> = HashMap::new();
    for (_, range) in &words.at {
        *uses.entry(&words.text[range.clone()]).or_default() += 1;
    }
    for name in imports().flat_map(|(_, import)| import_words(import)) {
        *uses.entry(name).or_default() -= 1;
    }
    let named = |name: &str| uses.get(name).is_some_and(|&n| n > 0);
    imports()
        .filter(|(span, import)| {
            !kept.contains(span)
                && (!used.contains(span) || bound_names(import).iter().any(|b| named(b.name)))
        })
        .flat_map(|(_, import)| bound_names(import))
        .filter(|b| !b.name.starts_with('_') && !b.kept && !named(b.name))
        .map(|b| {
            let ImportedName { name, keep, .. } = b;
            (b.span, format!("unused import '{name}': remove it{keep}"))
        })
        .collect()
}

/// One name an import binds.
struct ImportedName<'a> {
    name: &'a str,
    span: Span,
    /// Written with an alias that importers of this module see.
    kept: bool,
    /// The end of the warning: what to write when the import is wanted as it is.
    keep: String,
}

fn bound_names(import: &Import) -> Vec<ImportedName<'_>> {
    let module = |name, span, path: String| ImportedName {
        name,
        span,
        kept: false,
        keep: format!(", or write 'import {path} as _' if only its top level must run"),
    };
    let (path, names, spans) = match import {
        Import::Module {
            path,
            relative,
            alias,
            name_span,
        } => {
            let name = alias.as_ref().or(path.last()).map_or("", String::as_str);
            return vec![module(name, *name_span, written_path(path, *relative))];
        }
        Import::From {
            path,
            names,
            name_spans,
            ..
        } => (Some(path), names, name_spans),
        Import::Variants {
            names, name_spans, ..
        } => (None, names, name_spans),
    };
    names
        .iter()
        .zip(spans)
        .map(|((member, alias), &span)| {
            let name = alias.as_deref().unwrap_or(member);
            match path {
                // `import json from std` binds a module.
                Some(path) if crate::resolver::is_std_namespace_from(path) => {
                    module(name, span, format!("std.{member}"))
                }
                Some(_) => ImportedName {
                    name,
                    span,
                    kept: alias.is_some(),
                    keep: format!(", or write '{name} as {name}' to pass it on to importers"),
                },
                None => ImportedName {
                    name,
                    span,
                    kept: false,
                    keep: String::new(),
                },
            }
        })
        .collect()
}

/// The identifiers an import statement spells that are no use of an imported name. The enum of a
/// variant import (`import Red from Color`) is a use of `Color`, so it is not here. Neither is the
/// directory of a relative import, which no one wrote.
fn import_words(import: &Import) -> Vec<&str> {
    let (path, names) = match import {
        Import::Module {
            path,
            relative,
            alias,
            ..
        } => {
            let path = &path[relative.unwrap_or(0)..];
            return path.iter().chain(alias).map(String::as_str).collect();
        }
        Import::From {
            path,
            relative,
            names,
            ..
        } => (&path[relative.unwrap_or(0)..], names),
        Import::Variants { names, .. } => (&[][..], names),
    };
    names
        .iter()
        .flat_map(|(name, alias)| std::iter::once(name).chain(alias))
        .chain(path)
        .map(String::as_str)
        .collect()
}

impl Scan {
    fn bind(&mut self, name: &str, span: Span, report: Report) {
        // Module scope binds nothing: a global may be read by an importer.
        let Some(top) = self.scopes.last_mut() else {
            return;
        };
        let report = if name.starts_with('_') || crate::ast::is_private_name(name) {
            Report::Never
        } else {
            report
        };
        top.push(self.all.len());
        self.all.push(Binding {
            name: name.to_string(),
            span,
            report,
            read: false,
        });
    }

    /// Mark the innermost visible binding of `name` read. A same-scope `:=` is a FRESH binding
    /// (`docs/reference/syntax/`: a fn-local re-declare is Rust-style shadowing), so the latest one wins.
    fn read(&mut self, name: &str) {
        for scope in self.scopes.iter().rev() {
            for &i in scope.iter().rev() {
                if self.all[i].name == name {
                    self.all[i].read = true;
                    return;
                }
            }
        }
    }

    fn scoped(&mut self, f: impl FnOnce(&mut Self)) {
        self.scopes.push(Vec::new());
        f(self);
        self.scopes.pop();
    }

    fn block(&mut self, b: &Block) {
        self.scoped(|s| s.block_items(b));
    }

    fn params(&mut self, params: &[Param]) {
        for p in params {
            if let Some(d) = &p.default {
                self.expr(d);
            }
        }
        for p in params {
            self.bind(&p.name, p.name_span, Report::Never);
        }
    }

    fn fn_decl(&mut self, d: &FnDecl) {
        self.scoped(|s| {
            s.params(&d.params);
            s.block_items(&d.body);
        });
    }

    fn pattern(&mut self, p: &Pattern) {
        let mut names = HashSet::new();
        names.extend(p.binder_names());
        for n in names {
            self.bind(&n, Span::RUNTIME, Report::Never);
        }
    }

    fn block_items(&mut self, stmts: &[Stmt]) {
        for st in stmts {
            self.stmt(st);
        }
    }

    fn stmt(&mut self, st: &Stmt) {
        match &st.kind {
            StmtKind::Let { target, value, .. } => {
                self.expr(value);
                for (n, span) in target.binders() {
                    self.bind(n, span, Report::Variable);
                }
            }
            StmtKind::Assign { target, op, value } => {
                self.expr(value);
                match &target.kind {
                    // A plain `x = e` writes `x` and reads nothing; `_ = e` names no binding.
                    ExprKind::Ident(_) if *op == crate::ast::AssignOp::Eq => {}
                    // `x += e` reads `x` (Go counts it as a use); `p.f = e` / `xs[i] = e` read `p`/`xs`.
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
                    | ExprKind::ElseGuard { .. } => self.expr(target),
                }
            }
            StmtKind::Fn(d) => {
                self.bind(&d.name, d.name_span, Report::Function);
                // Module scope binds nothing, so only a nested fn has a binding to reset.
                let own = (!self.scopes.is_empty()).then(|| self.all.len() - 1);
                self.fn_decl(d);
                if let Some(i) = own {
                    self.all[i].read = false;
                }
            }
            StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. } => {
                for m in methods {
                    self.fn_decl(m);
                }
            }
            StmtKind::NativeStruct { bodied_methods, .. }
            | StmtKind::NativeEnum { bodied_methods, .. } => {
                for m in bodied_methods {
                    self.fn_decl(m);
                }
            }
            StmtKind::If {
                branches,
                else_block,
            } => {
                for (c, b) in branches {
                    self.expr(c);
                    self.block(b);
                }
                if let Some(b) = else_block {
                    self.block(b);
                }
            }
            StmtKind::For { target, iter, body } => {
                self.expr(iter);
                self.scoped(|s| {
                    for (v, span) in target.binders() {
                        s.bind(v, span, Report::Variable);
                    }
                    s.block_items(body);
                });
            }
            StmtKind::While { cond, body } => {
                self.expr(cond);
                self.block(body);
            }
            StmtKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    self.scoped(|s| {
                        s.pattern(&arm.pattern);
                        if let Some(g) = &arm.guard {
                            s.expr(g);
                        }
                        s.block_items(&arm.body);
                    });
                }
            }
            StmtKind::Return(Some(e)) | StmtKind::Yield(e) | StmtKind::Expr(e) => self.expr(e),
            StmtKind::Defer(DeferTarget::Call(e)) | StmtKind::Spawn(SpawnTarget::Call(e)) => {
                self.expr(e)
            }
            StmtKind::Defer(DeferTarget::Block(b))
            | StmtKind::Spawn(SpawnTarget::Block(b))
            | StmtKind::Parallel { body: b } => self.block(b),
            StmtKind::Wait { arms, else_block } => {
                for arm in arms {
                    self.scoped(|s| {
                        if let Some(g) = &arm.guard {
                            s.expr(g);
                        }
                        match &arm.kind {
                            WaitArmKind::Recv { target, chan } => {
                                s.expr(chan);
                                for (n, _) in target.binders() {
                                    s.bind(n, arm.span, Report::Never);
                                }
                            }
                            WaitArmKind::Send { chan, value } => {
                                s.expr(chan);
                                s.expr(value);
                            }
                        }
                        s.block_items(&arm.body);
                    });
                }
                if let Some(b) = else_block {
                    self.block(b);
                }
            }
            StmtKind::Assert { cond, msg, .. } => {
                self.expr(cond);
                if let Some(m) = msg {
                    self.expr(m);
                }
            }
            // Returns/break/pass, and type/import/native/extern declarations, read no local.
            StmtKind::Protocol { .. }
            | StmtKind::TypeAlias { .. }
            | StmtKind::Return(_)
            | StmtKind::Break
            | StmtKind::Continue
            | StmtKind::Import(_)
            | StmtKind::Extern { .. }
            | StmtKind::Native(_)
            | StmtKind::NativeType { .. } => {}
        }
    }

    fn expr(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Ident(n) => self.read(n),
            ExprKind::Interp(chunks) => {
                for ie in chunk_exprs(chunks) {
                    self.expr(ie);
                }
            }
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Bytes(_)
            | ExprKind::RawStr(_)
            | ExprKind::Bool(_)
            | ExprKind::NoneLit
            | ExprKind::Void => {}
            // A hole's inner expression and a macro call's arguments are read; a quote body is data
            // and names inside it are not uses of the enclosing function's bindings.
            ExprKind::Hole { expr, .. } => self.expr(expr),
            ExprKind::MacroCall { args, .. } => args.iter().for_each(|a| self.expr(a)),
            ExprKind::Quote(_) => {}
            ExprKind::List(es, _) | ExprKind::Tuple(es) | ExprKind::Set(es) => {
                es.iter().for_each(|x| self.expr(x))
            }
            ExprKind::Map(pairs) => pairs.iter().for_each(|(k, v)| {
                self.expr(k);
                self.expr(v);
            }),
            ExprKind::Comprehension {
                key, elem, clauses, ..
            } => self.scoped(|s| {
                for c in clauses {
                    s.expr(&c.iter);
                    for (v, _) in c.target.binders() {
                        s.bind(v, Span::RUNTIME, Report::Never);
                    }
                    c.guards.iter().for_each(|g| s.expr(g));
                }
                if let Some(k) = key {
                    s.expr(k);
                }
                s.expr(elem);
            }),
            ExprKind::Unary { expr, .. } | ExprKind::Try(expr) => self.expr(expr),
            ExprKind::Compare { operands, .. } => operands.iter().for_each(|o| self.expr(o)),
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::NullCoalesce { lhs, rhs, .. } => {
                self.expr(lhs);
                self.expr(rhs);
            }
            ExprKind::Range { start, end, .. } => {
                if let Some(start) = start {
                    self.expr(start);
                }
                if let Some(end) = end {
                    self.expr(end);
                }
            }
            ExprKind::Call {
                callee,
                args,
                named,
                bracket,
                ..
            } => {
                self.expr(callee);
                args.iter().for_each(|a| self.expr(a));
                bracket.iter().for_each(|b| self.expr(b));
                named.iter().for_each(|(_, v)| self.expr(v));
            }
            ExprKind::Field { obj, .. } => self.expr(obj),
            ExprKind::OptChain { obj, call, .. } => {
                self.expr(obj);
                if let Some(c) = call {
                    c.args.iter().for_each(|a| self.expr(a));
                    c.bracket.iter().for_each(|b| self.expr(b));
                    c.named.iter().for_each(|(_, v)| self.expr(v));
                }
            }
            ExprKind::Index { obj, index, .. } => {
                self.expr(obj);
                if let Some(index) = index {
                    self.expr(index);
                }
            }
            ExprKind::Closure { params, body, .. } => self.scoped(|s| {
                s.params(params);
                match body {
                    ClosureBody::Expr(body) => s.expr(body),
                    ClosureBody::Block(block) => s.block(block),
                }
            }),
            ExprKind::Match { scrutinee, arms } => {
                self.expr(scrutinee);
                for arm in arms {
                    self.scoped(|s| {
                        s.pattern(&arm.pattern);
                        if let Some(g) = &arm.guard {
                            s.expr(g);
                        }
                        s.expr(&arm.body);
                    });
                }
            }
            ExprKind::IfElse { cond, then, els } => {
                self.expr(cond);
                self.expr(then);
                self.expr(els);
            }
            ExprKind::Recover(b, _) => self.block(b),
            // The error name binds like a match-arm binding: never reported as unread.
            ExprKind::ElseGuard { value, err, body } => {
                self.expr(value);
                self.scoped(|s| {
                    if let Some((name, span)) = err {
                        s.bind(name, *span, Report::Never);
                    }
                    s.block_items(body);
                });
            }
        }
    }
}
