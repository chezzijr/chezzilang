//! The loop that runs `@name(…)` calls until none is left. A result can hold calls: an argument that had
//! one, or a quote that wrote one. Outer calls run first, so a call gets the calls in its arguments as
//! syntax.

use super::*;
use crate::ast::{Block, Visitor, walk_block};
use crate::base::provider_name::split_module_name;

/// How deep a call may expand to further calls. Rust's default `recursion_limit`.
const MAX_CALL_DEPTH: u32 = 128;

/// How many calls the results of one written macro use may hold: a macro that calls itself twice is
/// 2^128 calls away from [`MAX_CALL_DEPTH`].
const MAX_RESULT_CALLS: usize = 10_000;

/// How many calls one runner program serves. Each call runs in its own VM, whose start takes time in
/// proportion to the program, so one program for thousands of calls costs the square of their number.
pub(super) const MAX_JOBS: usize = 256;

/// The macro use in the source that a call comes from.
#[derive(Clone, Copy)]
pub(super) struct Origin {
    span: Span,
    /// The index in [`Calls::made`].
    use_id: usize,
    depth: u32,
}

/// The calls that results hold.
#[derive(Default)]
pub(super) struct Calls {
    /// By the id of the call.
    origins: HashMap<u32, Origin>,
    /// How many calls the results of each written use held so far.
    made: Vec<usize>,
}

impl Calls {
    /// The origin of a macro use that the source writes at `span`.
    pub(super) fn written(&mut self, span: Span) -> Origin {
        self.made.push(0);
        Origin {
            span,
            use_id: self.made.len() - 1,
            depth: 1,
        }
    }

    /// Record the calls that the source writes in `code`, which goes to a macro: they stay calls of
    /// their own in its result.
    pub(super) fn keep(&mut self, code: &Block) {
        for call in outer_calls(&mut code.clone()) {
            let origin = self.written(call.span);
            self.origins.entry(call.id.0).or_insert(origin);
        }
    }

    /// Record the calls in `result`, which the use `from` expanded to.
    pub(super) fn enter(&mut self, from: Origin, result: &mut Block) -> Result<(), ResolveError> {
        let mut calls = outer_calls(result);
        calls.retain(|call| !self.origins.contains_key(&call.id.0));
        let made = &mut self.made[from.use_id];
        *made += calls.len();
        let (made, depth) = (*made, from.depth + 1);
        for call in calls {
            let name = call_name(&call);
            if depth > MAX_CALL_DEPTH {
                return Err(err(
                    from.span,
                    format!(
                        "macro `@{name}` expands to itself more than {MAX_CALL_DEPTH} levels deep"
                    ),
                ));
            }
            if made > MAX_RESULT_CALLS {
                return Err(err(
                    from.span,
                    format!(
                        "macro `@{name}` expands to more than {MAX_RESULT_CALLS} further macro calls"
                    ),
                ));
            }
            self.origins.insert(call.id.0, Origin { depth, ..from });
        }
        Ok(())
    }
}

/// The name of the called macro, without the module that a quote adds.
fn call_name(call: &MacroCallInfo) -> &str {
    split_module_name(&call.name).map_or(&call.name, |(_, name)| name)
}

/// The macro calls in `stmts` that are in no other call's arguments, in source order.
pub(super) fn outer_calls(stmts: &mut Block) -> Vec<MacroCallInfo> {
    struct Outer(Vec<MacroCallInfo>);
    impl Visitor for Outer {
        fn expr(&mut self, e: &mut Expr) -> bool {
            if let ExprKind::MacroCall {
                name,
                name_span,
                args,
                arg_sources,
            } = &e.kind
            {
                self.0.push(MacroCallInfo {
                    id: e.id,
                    name: name.clone(),
                    name_span: *name_span,
                    args: args.clone(),
                    arg_sources: arg_sources.clone(),
                    span: e.span,
                });
            }
            true
        }
        fn macro_args(&self) -> bool {
            false
        }
    }
    let mut outer = Outer(Vec::new());
    walk_block(stmts, &mut outer);
    outer.0
}

/// Put each result in the place of the call with that id.
fn replace_calls(stmts: &mut Block, mut results: HashMap<u32, Expr>) {
    visit_exprs_in_block(stmts, &mut |e| {
        if let Some(value) = results.remove(&e.id.0) {
            *e = value;
        }
        true
    });
}

/// [`replace_calls`] in code that a macro takes as an argument next: a result fills a hole, and the
/// source that has the call's text has that hole.
fn fill_calls(stmts: &mut Block, mut results: HashMap<u32, Expr>) {
    visit_exprs_in_block(stmts, &mut |e| {
        if let ExprKind::Quote(q) = &mut e.kind
            && let Some(source) = &mut q.source
        {
            let calls = source.nodes.iter().filter(|n| results.contains_key(&n.0.0));
            source.holes.extend(calls.map(|n| n.1));
            source.holes.sort_unstable();
        }
        if let Some(value) = results.remove(&e.id.0) {
            e.kind = ExprKind::Hole {
                expr: Box::new(template::captured_expr(value)),
                spread: false,
            };
        }
        true
    });
}

/// The code to expand, each with its module: `held`, or else every user module.
fn places<'a>(
    graph: &'a mut ModuleGraph,
    held: &'a mut Option<&mut Vec<(usize, Block)>>,
) -> Vec<(usize, &'a mut Block)> {
    if let Some(held) = held {
        return held.iter_mut().map(|(m, code)| (*m, code)).collect();
    }
    // Std modules hold no macro use.
    let modules = graph.modules.iter_mut().enumerate();
    let user = modules.filter(|(_, m)| !m.is_std());
    user.map(|(i, m)| (i, &mut m.ast.stmts)).collect()
}

/// Run every macro call in the user modules, or in `held`: code of a module that a macro gets as an
/// argument next, so that a result stays apart from the code around it (`template::fill`).
///
/// One runner program serves the call sites of one macro in one round, in every module, up to
/// [`MAX_JOBS`], so N sites cost one compile, not N (productionization item 4).
pub(super) fn expand_calls(
    graph: &mut ModuleGraph,
    mut held: Option<&mut Vec<(usize, Block)>>,
    calls: &mut Calls,
    fresh: &mut Fresh,
    entries: &mut Vec<(Span, String)>,
    with_source: bool,
) -> Result<(), ResolveError> {
    let entry = graph.modules.len().saturating_sub(1);
    loop {
        let mut batch: Vec<(usize, usize, MacroCallInfo)> = Vec::new();
        for (place, (module, code)) in places(graph, &mut held).into_iter().enumerate() {
            batch.extend(outer_calls(code).into_iter().map(|c| (place, module, c)));
        }
        let Some((_, scope, first)) = batch.first() else {
            return Ok(());
        };
        let first = first.clone();
        let m = resolve_macro(graph, *scope, &first.name, first.name_span)?;
        let name = call_name(&first).to_string();
        // The same spelling may name another macro in another module; that one gets its own program.
        let mut same: HashMap<(usize, String), bool> = HashMap::new();
        batch.retain(|(_, module, c)| {
            call_name(c) == name
                && *same.entry((*module, c.name.clone())).or_insert_with(|| {
                    resolve_macro(graph, *module, &c.name, c.name_span).is_ok_and(|o| o == m)
                })
        });
        let mut jobs: Vec<Job> = Vec::with_capacity(batch.len());
        let mut origins: Vec<Origin> = Vec::with_capacity(batch.len());
        for (_, module, c) in &batch {
            let known = calls.origins.remove(&c.id.0);
            let origin = known.unwrap_or_else(|| calls.written(c.span));
            origins.push(origin);
            jobs.push(Job {
                // Where the user called: the place of a call in a macro's quote says less.
                span: origin.span,
                module: *module,
                args: quote_args(&c.args, &c.arg_sources)
                    .map_err(|e| in_module(graph, *module, e))?,
            });
        }
        let driver = format!("$macro_batch_{}", first.id.0);
        let mut values = Vec::with_capacity(jobs.len());
        for jobs in jobs.chunks(MAX_JOBS) {
            values.extend(run_batch(
                graph,
                entry,
                &m,
                &name,
                first.name_span,
                jobs,
                &driver,
                fresh,
                with_source,
                // A call's arguments are quoted source; only a generated member builds `Item` views.
                false,
                held.is_some(),
            )?);
        }
        let mut results: HashMap<usize, HashMap<u32, Expr>> = HashMap::new();
        for (((place, module, call), origin), (value, sources)) in
            batch.iter().zip(origins).zip(values)
        {
            let source = sources.join("\n");
            let span = origin.span;
            if *module == entry && !source.is_empty() {
                entries.push((
                    span,
                    format!("{}:{} @{name} -> {source}", span.line, span.col),
                ));
            }
            let value = match value {
                Decoded::Expr(e) => e,
                Decoded::Block(_) => {
                    return Err(err(
                        span,
                        "an expression macro's result must be one expression; a `@quote` block \
                         is only legal as a `@generated_by` member body"
                            .to_string(),
                    ));
                }
                Decoded::Member(_) => {
                    unreachable!("decode_lines aggregates a member into Members")
                }
                Decoded::Members(_) => {
                    return Err(err(
                        span,
                        "a macro that returns members can only expand a `@generated_by` member; \
                         an expression call site needs one expression"
                            .to_string(),
                    ));
                }
                Decoded::Attr(_) | Decoded::Attrs(_) => {
                    return Err(err(
                        span,
                        "a macro that returns an attribute can only decorate a declaration; an \
                         expression call site needs one expression"
                            .to_string(),
                    ));
                }
                Decoded::Decls(_) => {
                    return Err(err(
                        span,
                        "a macro that returns declarations can only stand above a `fn`; an \
                         expression call site needs one expression"
                            .to_string(),
                    ));
                }
            };
            let mut code = vec![Stmt {
                kind: StmtKind::Expr(value),
                span,
            }];
            calls.enter(origin, &mut code)?;
            if let Some(StmtKind::Expr(value)) = code.pop().map(|s| s.kind) {
                let at = results.entry(*place).or_default();
                at.insert(call.id.0, value);
            }
        }
        let is_held = held.is_some();
        for (place, (_, code)) in places(graph, &mut held).into_iter().enumerate() {
            match (results.remove(&place), is_held) {
                (Some(results), true) => fill_calls(code, results),
                (Some(results), false) => replace_calls(code, results),
                (None, _) => {}
            }
        }
        if !is_held {
            names::settle(graph, batch.iter().map(|(_, module, _)| *module), fresh);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::macro_expand::{build_graph, build_graph_report};
    use crate::test_support::TmpDir;

    /// The macros of the tests; no caller sees `_` ones.
    const LIB: &str = "import std.meta\n\
        @macro\nfn _one() -> std.meta.Expr {\n    return @quote: 1\n}\n\
        @macro\nfn one() -> std.meta.Expr {\n    return @quote: @_one()\n}\n\
        @macro\nfn forever(e: std.meta.Expr) -> std.meta.Expr {\n    return @quote: @forever($(e))\n}\n\
        @macro\nfn many() -> std.meta.Expr {\n    xs: List[std.meta.Expr] = []\n    \
            one := @quote: @_one()\n    for i in 0..10001 {\n        xs.push(one)\n    }\n    \
            return @quote: [$(xs...)]\n}\n\
        @macro\nfn _block() -> std.meta.Expr {\n    return @quote {\n        a := 1\n        a\n    }\n}\n\
        @macro\nfn block() -> std.meta.Expr {\n    return @quote: 1 + @_block()\n}\n\
        @macro\nfn lost() -> std.meta.Expr {\n    return @quote: 1 + @nowhere()\n}\n\
        protocol P {\n    @generated_by(derive)\n    fn p(self) -> int\n}\n\
        @macro\nfn derive(sig: std.meta.Member, item: std.meta.Item) -> std.meta.Expr {\n    \
            return @quote: @many()\n}\n";

    /// The error of `main`, which can import from `lib.chz`: its file, its line and its message.
    fn error(main: &str) -> (String, u32, String) {
        let dir = TmpDir::new();
        dir.write("lib.chz", LIB);
        let entry = dir.write("main.chz", main);
        // As the CLI and the editor do.
        let r = crate::on_frontend_stack(move || build_graph(&entry, None, None, None).err());
        let e = r.expect("an expansion error");
        let file = e.path.as_deref().and_then(|p| p.file_name());
        let file = file.map(|f| f.to_string_lossy().into_owned());
        (file.expect("a file"), e.span.line, e.message)
    }

    #[test]
    fn a_result_that_never_ends_is_an_error_at_the_written_code() {
        for (main, line, want) in [
            (
                "import forever from lib\n\nprint(@forever(0))\n",
                3,
                "macro `@forever` expands to itself more than 128 levels deep",
            ),
            (
                "import many from lib\n\n\nprint(@many())\n",
                4,
                "macro `@_one` expands to more than 10000 further macro calls",
            ),
            (
                "import P from lib\n\nstruct S(P) {\n    x: int\n}\nprint(S(1).p())\n",
                3,
                "macro `@_one` expands to more than 10000 further macro calls",
            ),
        ] {
            let got = error(main);
            assert_eq!(got, ("main.chz".to_string(), line, want.to_string()));
        }
    }

    /// What is wrong with a result shows at the call the user wrote; a call of no macro, where it is
    /// written.
    #[test]
    fn an_error_in_a_call_that_a_macro_returned() {
        let (file, line, message) = error("import block from lib\n\nprint(@block())\n");
        assert_eq!((file.as_str(), line), ("main.chz", 3));
        assert!(message.contains("must be one expression"), "{message}");
        let (file, line, message) = error("import lost from lib\nprint(@lost())\n");
        let at = LIB.lines().position(|l| l.contains("@nowhere")).unwrap() + 1;
        assert_eq!((file.as_str(), line as usize), ("lib.chz", at));
        assert!(message.contains("unknown macro `@nowhere`"), "{message}");
    }

    #[test]
    fn code_that_a_macro_runs_may_not_call_a_macro() {
        let one = "import std.meta\nimport one from lib\n";
        let call = "print(@m())\n";
        for (label, code) in [
            (
                "its body",
                "@macro\nfn m() -> std.meta.Expr {\n    n := @one()\n    return @quote: 1\n}\n",
            ),
            (
                "its default",
                "@macro\nfn m(n: int = @one()) -> std.meta.Expr {\n    return @quote: 1\n}\n",
            ),
            (
                "a helper",
                "@macro\nfn m() -> std.meta.Expr {\n    return h()\n}\n\
                 fn h() -> std.meta.Expr {\n    n := @one()\n    return @quote: 1\n}\n",
            ),
            (
                "a binding",
                "@macro\nfn m() -> std.meta.Expr {\n    n := K\n    return @quote: 1\n}\nK := @one()\n",
            ),
        ] {
            let (_, _, message) = error(&format!("{one}{call}{code}"));
            let want = "may not call another macro (`@one`) while it runs";
            assert!(message.contains(want), "{label}: {message}");
        }
    }

    #[test]
    fn a_report_shows_a_returned_call_at_the_written_one() {
        let dir = TmpDir::new();
        dir.write("lib.chz", LIB);
        let main = "import one from lib\nprint([@one() for x in 0..2])\n";
        let entry = dir.write("main.chz", main);
        let mut lines = Vec::new();
        build_graph_report(&entry, None, None, None, &mut |l| lines.push(l.to_string()))
            .expect("the macros expand");
        assert_eq!(lines, ["2:8 @one -> @_one()", "2:8 @_one -> 1"]);
    }
}
