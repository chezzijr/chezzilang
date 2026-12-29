//! Macros that rewrite a `fn` or a method: `@name` above it runs a macro whose first parameter is a
//! `std.meta.Member`, and the body of the member it returns becomes the body of the `fn`.
//!
//! The macro may also return bindings and helper functions, which go next to the `fn`.
//!
//! Of the `fn` only the body changes. The declaration keeps its name, parameters, doc and spans, so
//! whatever reads them (a caller, the editor, `chezzi test`) sees what the user wrote. The macro does not
//! get the body node by node: it moves the tree itself ([`Fresh::declare`]), because the nodes of `std.meta` have no
//! place for the position of a local or a field name.

use super::calls::MAX_JOBS;
use super::generated::{
    FnView, MetaNames, as_returning_body, attr_list, bound_texts, member_view, some, spliced_member,
};
use super::*;
use crate::ast::{ClosureBody, Visitor, codec, walk_block};

/// An attribute whose macro takes the declaration below it.
pub(super) struct Rewrite {
    site: AttrSite,
    m: MacroRef,
}

impl Rewrite {
    /// What tells one `fn` of the program from another.
    fn target(&self) -> (usize, usize, AttrSlot) {
        (self.site.module, self.site.stmt, self.site.slot)
    }

    fn refuse(&self, message: String) -> ResolveError {
        err(self.site.span, message)
    }
}

/// The attributes that rewrite a `fn`, in source order.
pub(super) fn sites(graph: &ModuleGraph) -> Result<Vec<Rewrite>, ResolveError> {
    let mut out = Vec::new();
    for site in collect_attr_sites(graph) {
        let m = resolve_macro(graph, site.module, &site.name, site.name_span)?;
        let home = &graph.modules[m.home];
        let stmts = &home.ast.stmts;
        let (name, label) = (&site.name, home.label());
        let decl = find_macro(stmts, &m.decl_name, name, site.name_span, &label)?;
        let first = decl.params.first().and_then(|p| p.ty.as_ref());
        let spellings = crate::desugar::meta_member_names(stmts, "Member");
        if first.is_none_or(|ty| !spellings.contains(&type_source(ty))) {
            continue;
        }
        let shape = driver_shape(stmts, decl);
        let rewrite = Rewrite { site, m };
        let name = &rewrite.site.name;
        if !matches!(shape, DriverShape::Member | DriverShape::Decls) {
            return Err(rewrite.refuse(format!(
                "macro `@{name}` takes the `fn` below it, so it must return `std.meta.Member` or \
                 `List[std.meta.Decl]`"
            )));
        }
        let written = rewrite.site.args.len();
        if let Some(want) = other_count(&decl.params[1..], written) {
            return Err(rewrite.refuse(format!(
                "macro `@{name}` expects {want} argument(s), got {written}"
            )));
        }
        let Some(decl) = target_fn(graph, &rewrite.site) else {
            return Err(rewrite.refuse(format!(
                "macro `@{name}` rewrites a `fn`: it can stand only above a `fn` or a method"
            )));
        };
        if let Some(why) = refusal(decl) {
            return Err(rewrite.refuse(format!("`@{name}` cannot rewrite `{}`: {why}", decl.name)));
        }
        out.push(rewrite);
    }
    Ok(out)
}

/// How many arguments `params` take, when that is not `written`.
fn other_count(params: &[Param], written: usize) -> Option<String> {
    let is_needed = |p: &&Param| p.default.is_none() && !p.is_variadic;
    let min = params.iter().filter(is_needed).count();
    if params.iter().any(|p| p.is_variadic) {
        return (written < min).then(|| format!("at least {min}"));
    }
    let max = params.len();
    match (min..=max).contains(&written) {
        true => None,
        false if min == max => Some(min.to_string()),
        false => Some(format!("{min}–{max}")),
    }
}

/// The attributes in `sites` that are not in `rewrites`.
pub(super) fn labels(mut sites: Vec<AttrSite>, rewrites: &[Rewrite]) -> Vec<AttrSite> {
    sites.retain(|s| rewrites.iter().all(|r| r.site.span != s.span));
    sites
}

fn target_fn<'a>(graph: &'a ModuleGraph, site: &AttrSite) -> Option<&'a FnDecl> {
    match (
        &graph.modules[site.module].ast.stmts[site.stmt].kind,
        site.slot,
    ) {
        (StmtKind::Fn(decl), AttrSlot::Header) => Some(decl),
        (
            StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. },
            AttrSlot::Method(d),
        ) => Some(&methods[d]),
        _ => None,
    }
}

/// The type whose method `site` stands above.
fn owner_type(graph: &ModuleGraph, site: &AttrSite) -> Option<Type> {
    let kind = &graph.modules[site.module].ast.stmts[site.stmt].kind;
    let (StmtKind::Struct {
        name, type_params, ..
    }
    | StmtKind::Enum {
        name, type_params, ..
    }) = kind
    else {
        return None;
    };
    if type_params.is_empty() {
        return Some(Type::named(name.clone()));
    }
    let args = type_params.iter().map(|t| Type::named(t.name.clone()));
    Some(Type::Generic(name.clone(), args.collect(), Span::default()))
}

fn target_fn_mut<'a>(graph: &'a mut ModuleGraph, site: &AttrSite) -> &'a mut FnDecl {
    let stmt = &mut graph.modules[site.module].ast.stmts[site.stmt];
    match (&mut stmt.kind, site.slot) {
        (StmtKind::Fn(decl), AttrSlot::Header) => decl,
        (
            StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. },
            AttrSlot::Method(d),
        ) => &mut methods[d],
        _ => unreachable!("`sites` found a fn here"),
    }
}

/// Why no macro can rewrite `decl`.
fn refusal(decl: &FnDecl) -> Option<String> {
    if decl.attrs.iter().any(|a| a.name == "macro") {
        return Some("it is a macro".to_string());
    }
    // The checker infers the type of such a body, and it runs after the macros.
    if decl.inline_expr_body && decl.ret.is_none() {
        return Some(
            "a `: expr` body with no `->` has an inferred type, which a macro cannot see; write \
             the type, `-> int` for example, or `-> ()` for no value"
                .to_string(),
        );
    }
    let defaults = decl.params.iter().filter_map(|p| p.default.clone());
    let mut code: Block = decl.body.clone();
    code.extend(defaults.map(|e| Stmt {
        span: e.span,
        kind: StmtKind::Expr(e),
    }));
    let mut has_quote = false;
    visit_exprs_in_block(&mut code, &mut |e| {
        has_quote |= matches!(e.kind, ExprKind::Quote(_));
        !has_quote
    });
    has_quote.then(|| "it holds an `@quote`".to_string())
}

/// Run `rewrites`. Of the macros above one `fn`, the nearest runs first and the next gets its result.
pub(super) fn expand_rewrites(
    graph: &mut ModuleGraph,
    mut rewrites: Vec<Rewrite>,
    calls: &mut Calls,
    fresh: &mut Fresh,
    entries: &mut Vec<(Span, String)>,
    with_source: bool,
) -> Result<(), ResolveError> {
    let entry = graph.modules.len().saturating_sub(1);
    let modules: Vec<usize> = rewrites.iter().map(|r| r.site.module).collect();
    let spans: HashSet<Span> = rewrites.iter().map(|r| r.site.span).collect();
    let mut tables = names::Tables::default();
    let mut round = 0;
    while !rewrites.is_empty() {
        let last: Vec<bool> = (0..rewrites.len())
            .map(|i| rewrites.get(i + 1).map(Rewrite::target) != Some(rewrites[i].target()))
            .collect();
        let mut last = last.into_iter();
        let (now, later) = rewrites
            .into_iter()
            .partition::<Vec<_>, _>(|_| last.next() == Some(true));
        rewrites = later;
        let mut groups: Vec<Vec<Rewrite>> = Vec::new();
        for r in now {
            let same = |g: &&mut Vec<Rewrite>| {
                g.len() < MAX_JOBS && g[0].m == r.m && g[0].site.name == r.site.name
            };
            match groups.iter_mut().find(same) {
                Some(group) => group.push(r),
                None => groups.push(vec![r]),
            }
        }
        for k in 0..groups.len() {
            let group = &groups[k];
            let mut jobs = Vec::with_capacity(group.len());
            for r in group {
                let decl = target_fn(graph, &r.site).expect("`sites` found a fn here");
                if round == 0 {
                    calls.keep(&decl.body);
                }
                let names = MetaNames {
                    stmts: &graph.modules[entry].ast.stmts,
                };
                let mut args = vec![fn_view(
                    decl,
                    owner_type(graph, &r.site),
                    &r.site,
                    &spans,
                    &names,
                    fresh,
                )?];
                args.extend(quote_args(&r.site.args, &r.site.arg_sources)?);
                jobs.push(Job {
                    span: r.site.span,
                    module: r.site.module,
                    args,
                });
            }
            let first = &group[0];
            let values = run_batch(
                graph,
                entry,
                &first.m,
                &first.site.name,
                first.site.name_span,
                &jobs,
                &format!("$macro_fn_{round}_{k}"),
                fresh,
                // The next macro can read this text, so it may not depend on who asks for a report.
                true,
                false,
                false,
            )?;
            for (i, (value, sources)) in values.into_iter().enumerate() {
                let r = &groups[k][i];
                let (site, name) = (&r.site, &r.site.name);
                let decl = target_fn_mut(graph, site);
                let (member, at, extras) = own_member(r, &decl.name, value)?;
                let source = &sources[at];
                if let Some(what) = changed(decl, &member) {
                    return Err(r.refuse(format!(
                        "macro `@{name}` changes {what} of `{}`: the signature of a `fn` may not \
                         change (return `f.with_body(…)`, which keeps it)",
                        decl.name
                    )));
                }
                let Some(mut body) = member.body else {
                    return Err(r.refuse(format!(
                        "macro `@{name}` returns `{}` without a body",
                        decl.name
                    )));
                };
                // The user's own last statement keeps its meaning: a `return` that it lacks is an error.
                let end = |code: &Block| code.last().map(|s| s.span.in_copy(0));
                let is_generator = crate::parser::body_contains_yield(&body);
                if body.len() == 1 && end(&body) != end(&decl.body) {
                    // One expression is the value. A last one after other statements is not: it can stand
                    // after the `return` of the user's code. A generator returns no value.
                    body = as_returning_body(body, decl.ret.is_some() && !is_generator);
                }
                let written = calls.written(site.span);
                calls.enter(written, &mut body)?;
                place_built(&mut body, site.span, fresh);
                decl.body_source = body_text(decl, source);
                decl.is_generator = is_generator;
                decl.inline_expr_body = false;
                decl.body = body;
                decl.attrs.retain(|a| a.span != site.span);
                if with_source && site.module == entry {
                    let (at, target) = (site.span, &decl.name);
                    for source in &sources {
                        let line = format!("{}:{} @{name} {target} -> {source}", at.line, at.col);
                        entries.push((at, line));
                    }
                }
                let mut extras = extra_stmts(graph, &mut tables, r, extras, fresh)?;
                calls.enter(written, &mut extras)?;
                place_built(&mut extras, site.span, fresh);
                let (module, stmt) = (site.module, site.stmt);
                let added = place(graph, site, extras);
                let waiting = groups[k..].iter_mut().flatten().chain(&mut rewrites);
                for r in waiting.filter(|r| r.site.module == module && r.site.stmt >= stmt) {
                    r.site.stmt += added;
                }
            }
            fresh.drop_declared();
        }
        round += 1;
    }
    names::settle(graph, modules, fresh);
    Ok(())
}

/// Put the nodes that a macro built with no position (`std.meta.ident`, `gensym`) at `span`, the
/// `@name`, so that a fault in one shows there.
fn place_built(code: &mut Block, span: Span, fresh: &mut Fresh) {
    visit_exprs_in_block(code, &mut |e| {
        if e.span.line == 0 {
            e.span = fresh.place(span);
        }
        true
    });
}

/// The member in `value` that `r` puts in the place of `fn_name`, its index in the result, and the
/// declarations that go next to it.
fn own_member(
    r: &Rewrite,
    fn_name: &str,
    value: Decoded,
) -> Result<(QuotedMember, usize, Vec<QuotedDecl>), ResolveError> {
    let mut decls = if let Decoded::Decls(decls) = value {
        decls
    } else if let Decoded::Members(mut members) = value {
        let member = members.pop().expect("a member driver prints one member");
        return Ok((member, 0, Vec::new()));
    } else {
        unreachable!("`sites` read the macro's return type")
    };
    let is_own = |d: &QuotedDecl| matches!(d, QuotedDecl::Fn(m) if m.name == fn_name);
    let own: Vec<usize> = (0..decls.len()).filter(|&i| is_own(&decls[i])).collect();
    if let [at] = own[..]
        && let QuotedDecl::Fn(member) = decls.remove(at)
    {
        return Ok((member, at, decls));
    }
    let found = match own.is_empty() {
        true => "does not return",
        false => "returns more than once",
    };
    Err(r.refuse(format!(
        "macro `@{}` {found} `{fn_name}`: its list must hold the `fn` below it once, as \
         `std.meta.Decl.Fn(f.with_body(…))`",
        r.site.name
    )))
}

/// `extras` as statements at the `@name` of `r`, which is where an error in one of them shows.
fn extra_stmts(
    graph: &ModuleGraph,
    tables: &mut names::Tables,
    r: &Rewrite,
    extras: Vec<QuotedDecl>,
    fresh: &mut Fresh,
) -> Result<Block, ResolveError> {
    let mut out = Block::with_capacity(extras.len());
    for mut extra in extras {
        let span = fresh.place(r.site.span);
        let is_method = is_method(&r.site) && matches!(extra, QuotedDecl::Fn(_));
        let name = extra.name_mut();
        // The checker reports the lower one of two declarations, which can be the user's.
        if !is_method && tables.get(graph, r.site.module, name).is_some() {
            return Err(r.refuse(format!(
                "macro `@{}` adds `{name}`, but '{name}' is already defined in this module: a macro \
                 makes a name of its own with `std.meta.gensym`",
                r.site.name
            )));
        }
        let kind = match extra {
            QuotedDecl::Let { name, ty, value } => StmtKind::Let {
                target: Pattern::Ident(name, span, NodeId::fresh()),
                ty: Some(ty),
                value,
                is_const: false,
                doc: None,
            },
            QuotedDecl::Fn(mut m) => {
                m.span = span;
                StmtKind::Fn(spliced_member(&m, &HashMap::new(), &[])?)
            }
        };
        out.push(Stmt { kind, span });
    }
    Ok(out)
}

fn is_method(site: &AttrSite) -> bool {
    matches!(site.slot, AttrSlot::Method(_))
}

/// Put `extras` just above the statement of `site`; next to a method, a `fn` becomes a method of the
/// same type. The answer is how many statements stand before that statement now that did not.
fn place(graph: &mut ModuleGraph, site: &AttrSite, extras: Block) -> usize {
    let stmts = &mut graph.modules[site.module].ast.stmts;
    let mut above = Block::new();
    for extra in extras {
        match (&mut stmts[site.stmt].kind, extra.kind) {
            (
                StmtKind::Struct { methods, .. } | StmtKind::Enum { methods, .. },
                StmtKind::Fn(decl),
            ) => methods.push(decl),
            (_, kind) => above.push(Stmt { kind, ..extra }),
        }
    }
    let added = above.len();
    stmts.splice(site.stmt..site.stmt, above);
    added
}

/// The body in `source`, the text of `decl` with another body.
fn body_text(decl: &FnDecl, source: &str) -> Option<String> {
    let bounds = bound_texts(&decl.type_params, &decl.where_bounds);
    let bounds = match bounds.is_empty() {
        true => String::new(),
        false => format!(" where {}", bounds.join(", ")),
    };
    let (_, body) =
        source.split_once(&format!(") -> {}{bounds} {{", ret_text(decl.ret.as_ref())))?;
    body.strip_suffix('}').map(str::to_string)
}

fn ret_text(ret: Option<&Type>) -> String {
    ret.map_or_else(|| crate::lexer::UNIT.to_string(), type_source)
}

/// The part of `decl`'s signature that `m` has another of.
fn changed(decl: &FnDecl, m: &QuotedMember) -> Option<String> {
    if decl.name != m.name {
        return Some("the name".to_string());
    }
    let own_types: Vec<&String> = decl.type_params.iter().map(|t| &t.name).collect();
    if own_types != m.type_params.iter().collect::<Vec<_>>()
        || bound_texts(&decl.type_params, &decl.where_bounds) != m.where_bounds
    {
        return Some("the type parameters".to_string());
    }
    if ret_text(decl.ret.as_ref()) != ret_text(m.ret.as_ref()) {
        return Some("the return type".to_string());
    }
    let same_names = decl
        .params
        .iter()
        .map(|p| &p.name)
        .eq(m.params.iter().map(|p| &p.name));
    if !same_names {
        return Some("the parameters".to_string());
    }
    // The copy of a default is the tree itself in another copy of its source.
    let plain = |e: &Option<Expr>| e.as_ref().map(|e| codec::copy_of(e, Some(0)));
    let is_same = |(own, new): &(&Param, &Param)| {
        own.is_variadic == new.is_variadic
            && (own.is_self()
                || own.ty.as_ref().map(type_source) == new.ty.as_ref().map(type_source))
            && plain(&own.default) == plain(&new.default)
    };
    let other = decl
        .params
        .iter()
        .zip(&m.params)
        .find(|pair| !is_same(pair));
    other.map(|(p, _)| format!("the parameter `{}`", p.name))
}

/// `decl` as a `std.meta.Member`. `owner` is the type that `decl` is a method of, and `rewrites` are the
/// attributes that are no labels.
fn fn_view(
    decl: &FnDecl,
    owner: Option<Type>,
    site: &AttrSite,
    rewrites: &HashSet<Span>,
    names: &MetaNames,
    fresh: &mut Fresh,
) -> Result<Expr, ResolveError> {
    let span = decl.name_span;
    let text = decl.body_source.clone().unwrap_or_else(|| "…".to_string());
    let (body, text) = own_body(decl, text);

    let mut defaults = Vec::with_capacity(decl.params.len());
    for p in &decl.params {
        defaults.push(match &p.default {
            None => Expr::new(ExprKind::NoneLit, p.name_span),
            Some(e) => {
                // Its kind is for the macro to read; its code is what the result gets.
                let owner = fresh.owner(true);
                let id = fresh.declare(owner, Ok(quote_of(vec![expr_stmt(e.clone())], e.span)));
                let kind = Expr::new(
                    ExprKind::Field {
                        obj: Box::new(quote_expr(e, None)),
                        name: "kind".to_string(),
                        name_span: e.span,
                    },
                    e.span,
                );
                some(coded(kind, id, e.span, names)?, p.name_span)
            }
        });
    }

    // One owner: `body`, `code` and `run` hold the same tree.
    let tree = fresh.owner(false);
    let other = format!("{}.Other", names.get("ExprKind")?);
    let mut stmts = Vec::new();
    if let Some(first) = body.first() {
        let at = if let StmtKind::Expr(e) = &first.kind {
            e.span
        } else {
            first.span
        };
        let id = fresh.declare(tree, Ok(quote_of(body.clone(), at)));
        let code = coded(ctor(&other, vec![str_lit(&text, at)], at), id, at, names)?;
        stmts.push(ctor(
            &format!("{}.Plain", names.get("Stmt")?),
            vec![code],
            at,
        ));
    }
    let stmts = Expr::new(ExprKind::List(stmts, None), span);
    let block = ctor(
        &format!("{}.Block", names.get("ExprKind")?),
        vec![stmts],
        span,
    );
    let block = ctor(
        &names.get("Expr")?,
        vec![span_value(span, names)?, block],
        span,
    );

    // A place that the user's code does not have, so no hover finds the closure.
    let at = fresh.place(site.span);
    let no_run = if decl.is_generator {
        Some("is a generator")
    } else if assigns_self(&body) {
        // A closure has no `self` of its own, so the next run would start with the new one.
        Some("assigns `self`")
    } else {
        None
    };
    let (run, run_text) = match no_run {
        Some(why) => {
            let why = format!(
                "`{}` {why}, so it has no `run`: put its body in place, with `$(f.code)`",
                decl.name
            );
            (Err(why), String::new())
        }
        None => {
            let text = text.lines().map(|l| match l.is_empty() {
                true => "\n".to_string(),
                false => format!("    {l}\n"),
            });
            let ret = decl
                .ret
                .as_ref()
                .map_or(String::new(), |t| format!(" -> {}", type_source(t)));
            let params = run_params(decl);
            let written = |p: &Param| match &p.ty {
                Some(ty) => format!("{}: {}", p.name, type_source(ty)),
                None => p.name.clone(),
            };
            let names: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
            let text = format!(
                "(fn({}){ret} {{\n{}}})({})",
                params.iter().map(written).collect::<Vec<_>>().join(", "),
                text.collect::<String>(),
                names.join(", ")
            );
            let args = params.iter().map(|p| {
                let at = fresh.place(site.span);
                Expr::new(ExprKind::Ident(p.name.clone()), at)
            });
            let args = args.collect();
            let call = call_of(decl, params, args, body, at);
            (Ok(quote_of(vec![expr_stmt(call)], at)), text)
        }
    };
    let id = fresh.declare(tree, run);
    let run = coded(
        ctor(&other, vec![str_lit(&run_text, at)], at),
        id,
        at,
        names,
    )?;

    // `self` is written with no type; a macro that needs one (the key of a cache) gets that of its owner.
    let mut params = decl.params.clone();
    for p in params.iter_mut().filter(|p| p.is_self()) {
        p.ty = owner.clone();
    }
    let mut labels = decl.attrs.clone();
    labels.retain(|a| !rewrites.contains(&a.span));
    let sig = MethodSig {
        name: decl.name.clone(),
        attrs: Vec::new(),
        name_span: span,
        params,
        ret: decl.ret.clone(),
        body: None,
        inline_expr_body: false,
        is_generator: decl.is_generator,
        doc: decl.doc.clone(),
    };
    let parts = FnView {
        where_bounds: &decl.where_bounds,
        defaults,
        body: some(block.clone(), span),
        attrs: attr_list(&labels, span, names)?,
        run,
        code: block,
    };
    member_view(&sig, &decl.type_params, Some(parts), names)
}

/// The statements of `decl` and their text: a `: expr` body returns its value.
fn own_body(decl: &FnDecl, text: String) -> (Block, String) {
    match (decl.inline_expr_body, decl.body.as_slice()) {
        (
            true,
            [
                Stmt {
                    kind: StmtKind::Expr(e),
                    span,
                },
            ],
        ) => {
            let kind = StmtKind::Return(Some(e.clone()));
            (vec![Stmt { kind, span: *span }], format!("return {text}"))
        }
        (true | false, _) => (decl.body.clone(), text),
    }
}

/// The parameters of a call of the body: those of `decl` but `self`, which a closure cannot have. They are
/// its own, so a run that assigns one does not change it for the next.
fn run_params(decl: &FnDecl) -> Vec<Param> {
    let own = decl.params.iter().filter(|p| !p.is_self());
    own.map(|p| Param {
        name: p.name.clone(),
        name_span: p.name_span,
        ty: match p.is_variadic {
            true => (p.ty.clone()).map(|t| Type::Generic("List".to_string(), vec![t], p.name_span)),
            false => p.ty.clone(),
        },
        default: None,
        is_variadic: false,
    })
    .collect()
}

fn assigns_self(body: &Block) -> bool {
    struct Assigns(bool);
    impl Visitor for Assigns {
        fn expr(&mut self, _: &mut Expr) -> bool {
            true
        }
        fn block(&mut self, stmts: &mut Block) {
            self.0 |= stmts.iter().any(|s| {
                matches!(&s.kind, StmtKind::Assign { target, .. }
                    if matches!(&target.kind, ExprKind::Ident(n) if crate::ast::is_self_name(n)))
            });
        }
    }
    let mut assigns = Assigns(false);
    walk_block(&mut body.clone(), &mut assigns);
    assigns.0
}

/// `(fn(params) -> R { body })(args)` at `at`, so that a `return` and a `?` in `body` leave only the
/// closure.
fn call_of(decl: &FnDecl, params: Vec<Param>, args: Vec<Expr>, body: Block, at: Span) -> Expr {
    let closure = ExprKind::Closure {
        params,
        ret: Some(decl.ret.clone().unwrap_or(Type::Nil(decl.name_span))),
        body: ClosureBody::Block(body),
    };
    Expr::new(
        ExprKind::Call {
            callee: Box::new(Expr::new(closure, at)),
            args,
            named: Vec::new(),
            type_args: Vec::new(),
            bracket: None,
        },
        at,
    )
}

fn expr_stmt(e: Expr) -> Stmt {
    Stmt {
        span: e.span,
        kind: StmtKind::Expr(e),
    }
}

fn quote_of(body: Block, span: Span) -> Quote {
    Quote {
        body,
        span,
        source: None,
        written: false,
    }
}

/// `Expr(span, kind, ?Code(id, []))`: the splice puts the code that [`Fresh::declare`] numbered `id`.
fn coded(kind: Expr, id: u32, span: Span, names: &MetaNames) -> Result<Expr, ResolveError> {
    let no_holes = Expr::new(ExprKind::List(Vec::new(), None), span);
    let args = vec![int_lit(i64::from(id), span), no_holes];
    let code = some(ctor(&names.get("Code")?, args, span), span);
    let args = vec![span_value(span, names)?, kind, code];
    Ok(ctor(&names.get("Expr")?, args, span))
}

#[cfg(test)]
mod tests {
    use crate::macro_expand::build_graph;
    use crate::test_support::TmpDir;

    const LIB: &str = "import std.meta\n\
        @macro\nfn same(f: std.meta.Member) -> std.meta.Member {\n    return f\n}\n\
        @macro\nfn called(f: std.meta.Member) -> std.meta.Member {\n    \
            return f.with_body(@quote: $(f.run))\n}\n\
        @macro\nfn bare(f: std.meta.Member) -> std.meta.Member {\n    \
            return std.meta.Member(f.name, f.params, f.ret, f.type_params, f.where_bounds, None, f.span)\n}\n\
        @macro\nfn to_expr(f: std.meta.Member) -> std.meta.Expr {\n    return @quote: 1\n}\n\
        @macro\nfn to_list(f: std.meta.Member) -> List[std.meta.Member] {\n    return [f]\n}\n\
        fn with(f: std.meta.Member, name: str, params: List[std.meta.Param], ret: str, \
            tps: List[str], bounds: List[str]) -> std.meta.Member {\n    \
            return std.meta.Member(name, params, std.meta.TypeExpr(ret, f.span), tps, bounds, f.body, f.span)\n}\n\
        @macro\nfn renamed(f: std.meta.Member) -> std.meta.Member {\n    \
            return with(f, \"other\", f.params, f.ret.text, f.type_params, f.where_bounds)\n}\n\
        @macro\nfn fewer(f: std.meta.Member) -> std.meta.Member {\n    \
            return with(f, f.name, [], f.ret.text, f.type_params, f.where_bounds)\n}\n\
        @macro\nfn retyped(f: std.meta.Member) -> std.meta.Member {\n    \
            p := f.params[0]\n    \
            ty := std.meta.TypeExpr(\"float\", p.span)\n    \
            return with(f, f.name, [std.meta.Param(p.name, ty, p.span, p.default)], f.ret.text, f.type_params, f.where_bounds)\n}\n\
        @macro\nfn defaulted(f: std.meta.Member) -> std.meta.Member {\n    \
            p := f.params[0]\n    \
            return with(f, f.name, [std.meta.Param(p.name, p.ty, p.span, ?(@quote: 6))], f.ret.text, f.type_params, f.where_bounds)\n}\n\
        @macro\nfn returning(f: std.meta.Member) -> std.meta.Member {\n    \
            return with(f, f.name, f.params, \"int!\", f.type_params, f.where_bounds)\n}\n\
        @macro\nfn generic(f: std.meta.Member) -> std.meta.Member {\n    \
            return with(f, f.name, f.params, f.ret.text, [\"T\"], f.where_bounds)\n}\n\
        fn int_let(name: std.meta.Expr, f: std.meta.Member) -> std.meta.Decl {\n    \
            return std.meta.Decl.Let(name, std.meta.TypeExpr(\"int\", f.span), @quote: 1)\n}\n\
        @macro\nfn no_own(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
            return [int_let(std.meta.ident(\"x\"), f)]\n}\n\
        @macro\nfn nothing(f: std.meta.Member) -> List[std.meta.Decl] {\n    return []\n}\n\
        @macro\nfn two_own(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
            return [std.meta.Decl.Fn(f), std.meta.Decl.Fn(f)]\n}\n\
        @macro\nfn retyped_own(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
            return [std.meta.Decl.Fn(with(f, f.name, f.params, \"str\", [], []))]\n}\n\
        @macro\nfn no_name(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
            return [int_let(@quote: 1 + 2, f), std.meta.Decl.Fn(f)]\n}\n\
        @macro\nfn bad_type(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
            return [std.meta.Decl.Let(std.meta.ident(\"x\"), std.meta.TypeExpr(\"Map[\", f.span), @quote: 1), std.meta.Decl.Fn(f)]\n}\n\
        @macro\nfn adds_k(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
            return [int_let(std.meta.ident(\"k\"), f), std.meta.Decl.Fn(f)]\n}\n\
        @macro\nfn adds_h(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
            h: std.meta.Member = @quote {\n        fn h() -> int {\n            return 1\n        }\n    }\n    \
            return [std.meta.Decl.Fn(h), std.meta.Decl.Fn(f)]\n}\n\
        @macro\nfn one_decl(f: std.meta.Member) -> std.meta.Decl {\n    return std.meta.Decl.Fn(f)\n}\n\
        @macro\nfn free() -> List[std.meta.Decl] {\n    return [std.meta.Decl.Let(std.meta.ident(\"x\"), std.meta.TypeExpr(\"int\", std.meta.Span(0, 0)), @quote: 1)]\n}\n\
        @macro\nfn free_one() -> std.meta.Decl {\n    return std.meta.Decl.Let(std.meta.ident(\"x\"), std.meta.TypeExpr(\"int\", std.meta.Span(0, 0)), @quote: 1)\n}\n\
        protocol Derived {\n    @generated_by(derived)\n    fn d(self) -> int\n}\n\
        @macro\nfn derived(sig: std.meta.Member, item: std.meta.Item) -> List[std.meta.Decl] {\n    \
            return [std.meta.Decl.Fn(sig)]\n}\n";

    /// Expand `main`, which can import from `lib.chz`; the line, the column and the text of its error.
    fn expand(main: &str) -> Result<(), (u32, u32, String)> {
        let dir = TmpDir::new();
        dir.write("lib.chz", LIB);
        let entry = dir.write("main.chz", main);
        let r = crate::on_frontend_stack(move || build_graph(&entry, None, None, None).err());
        r.map_or(Ok(()), |e| Err((e.span.line, e.span.col, e.message)))
    }

    #[test]
    fn each_refusal_is_at_the_attribute() {
        let f = "fn f(n: int = 5) -> int {\n    return n\n}\n";
        for (name, code, want) in [
            ("renamed", f, "changes the name of `f`"),
            ("fewer", f, "changes the parameters of `f`"),
            ("retyped", f, "changes the parameter `n` of `f`"),
            ("defaulted", f, "changes the parameter `n` of `f`"),
            ("returning", f, "changes the return type of `f`"),
            ("generic", f, "changes the type parameters of `f`"),
            ("bare", f, "returns `f` without a body"),
            ("to_expr", f, "must return `std.meta.Member`"),
            ("to_list", f, "must return `std.meta.Member`"),
            (
                "same",
                "struct S {\n    x: int\n}\n",
                "only above a `fn` or a method",
            ),
            (
                "same",
                "enum E {\n    A\n}\n",
                "only above a `fn` or a method",
            ),
            (
                "called",
                "fn f() -> Iterator[int] {\n    yield 1\n}\n",
                "`f` is a generator, so it has no `run`",
            ),
            (
                "same",
                "fn f() -> std.meta.Expr {\n    return @quote: 1\n}\n",
                "it holds an `@quote`",
            ),
            (
                "same",
                "@macro\nfn f() -> std.meta.Expr {\n    return std.meta.ident(\"x\")\n}\n",
                "it is a macro",
            ),
            ("same", "fn f(n: int): n\n", "has an inferred type"),
            ("one_decl", f, "or `List[std.meta.Decl]`"),
            ("no_own", f, "does not return `f`"),
            ("nothing", f, "does not return `f`"),
            ("two_own", f, "returns more than once `f`"),
            ("retyped_own", f, "changes the return type of `f`"),
            ("no_name", f, "first value is not a name"),
            ("bad_type", f, "does not parse"),
            (
                "adds_k",
                "fn f() -> int {\n    return 1\n}\nk := 2\n",
                "'k' is already defined",
            ),
            (
                "adds_h",
                "fn f() -> int {\n    return 1\n}\nfn h() {\n}\n",
                "'h' is already defined",
            ),
            ("free", f, "does not return an attribute"),
        ] {
            let main = format!("import std.meta\nimport {name} from lib\n\n@{name}\n{code}");
            let (line, col, message) = expand(&main).expect_err(want);
            assert_eq!((line, col), (4, 1), "{message}");
            assert!(message.contains(want), "{want}: {message}");
            assert!(message.contains(&format!("@{name}")), "{message}");
        }
    }

    #[test]
    fn a_body_that_assigns_self_has_no_run() {
        let method = |body: &str| {
            format!(
                "import called from lib\nstruct S {{\n    x: int\n    @called\n    \
                 fn f(self) -> int {{\n        {body}\n        return self.x\n    }}\n}}\n"
            )
        };
        let (line, _, message) =
            expand(&method("if true {\n            self = S(2)\n        }")).expect_err("no run");
        assert_eq!(line, 4, "{message}");
        assert!(
            message.contains("`f` assigns `self`, so it has no `run`"),
            "{message}"
        );
        assert_eq!(expand(&method("self.x = 2")), Ok(()));
    }

    #[test]
    fn only_a_macro_above_a_fn_may_return_declarations() {
        for (code, line, want) in [
            (
                "import free from lib\nprint(@free())\n",
                2,
                "can only stand above a `fn`",
            ),
            (
                "import free_one from lib\nprint(@free_one())\n",
                2,
                "only a macro above a `fn`",
            ),
            (
                "import Derived from lib\nstruct S(Derived) {\n    x: int\n}\n",
                LIB.lines().position(|l| l.contains("fn d(self)")).unwrap() as u32 + 1,
                "`@derived` returns declarations",
            ),
        ] {
            let (at, _, message) = expand(code).expect_err(want);
            assert!(message.contains(want), "{want}: {message}");
            assert_eq!(at, line, "{message}");
        }
    }

    /// A `gensym` name that a macro adds to the module shows nowhere in the editor.
    #[test]
    fn the_editor_shows_no_added_name() {
        use crate::editor;
        let dir = TmpDir::new();
        let src = "import std.meta\n\
            @macro\nfn counted(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
                n := std.meta.gensym(\"calls\")\n    \
                return [\n        \
                    std.meta.Decl.Let(n, std.meta.TypeExpr(\"List[int]\", f.span), @quote: []),\n        \
                    std.meta.Decl.Fn(f.with_body(@quote {\n            $n.push(1)\n            $(f.code)\n        })),\n    ]\n}\n\
            @counted\nfn size(k: int) -> int {\n    return k\n}\nprint(size(1))\n";
        let path = dir.write("main.chz", src);
        assert!(editor::diagnostics(&path, src).is_empty());
        let line = src.lines().position(|l| l == "@counted").unwrap() as u32;
        for col in 0..8 {
            let hover = format!("{:?}", editor::hover(&path, src, line, col));
            assert!(!hover.contains('$'), "{hover}");
        }
        let names = format!("{:?}", editor::completions(&path, src, line + 2, 11).items);
        assert!(
            names.contains("\"size\"") && !names.contains('$'),
            "{names}"
        );
    }

    /// Two plain names from macros, and one that the type has: the checker's error, at the later `@name`.
    #[test]
    fn a_name_that_two_uses_add_is_the_checkers_error() {
        for (code, line, want) in [
            (
                "import adds_k from lib\n@adds_k\nfn a() {\n}\n@adds_k\nfn b() {\n}\n",
                5,
                "'k' is already defined",
            ),
            (
                "import adds_h from lib\nstruct S {\n    @adds_h\n    fn a(self) {\n    }\n    \
                 fn h(self) {\n    }\n}\n",
                3,
                "method 'h' is already defined",
            ),
        ] {
            let dir = TmpDir::new();
            dir.write("lib.chz", LIB);
            let entry = dir.write("main.chz", code);
            crate::on_frontend_stack(move || {
                let graph = build_graph(&entry, None, None, None).expect("expands");
                let errors = crate::checker::check_graph(&graph).expect_err("a second name");
                assert!(errors[0].message.contains(want), "{}", errors[0].message);
                assert_eq!(errors[0].span.line, line);
            });
        }
    }

    /// The count is that of the written arguments: the `fn` itself is none.
    #[test]
    fn a_wrong_number_of_arguments_is_refused() {
        let macros: String = [
            ("one", "a: std.meta.Expr"),
            (
                "some",
                "a: std.meta.Expr, b: std.meta.Expr = std.meta.ident(\"b\")",
            ),
            ("many", "a: std.meta.Expr, ...b: std.meta.Expr"),
        ]
        .iter()
        .map(|(name, params)| {
            format!(
                "@macro\nfn {name}(f: std.meta.Member, {params}) -> std.meta.Member {{\n    \
                 return f\n}}\n"
            )
        })
        .collect();
        for (attr, want) in [
            ("same(1)", Some("`@same` expects 0 argument(s), got 1")),
            ("one", Some("`@one` expects 1 argument(s), got 0")),
            ("one(1)", None),
            ("some", Some("`@some` expects 1–2 argument(s), got 0")),
            ("some(1)", None),
            ("some(1, 2)", None),
            (
                "some(1, 2, 3)",
                Some("`@some` expects 1–2 argument(s), got 3"),
            ),
            (
                "many",
                Some("`@many` expects at least 1 argument(s), got 0"),
            ),
            ("many(1)", None),
            ("many(1, 2, 3)", None),
        ] {
            let main =
                format!("import std.meta\nimport same from lib\n@{attr}\nfn f() {{\n}}\n{macros}");
            match (expand(&main), want) {
                (Ok(()), None) => {}
                (Err((line, col, message)), Some(want)) => {
                    assert_eq!((line, col), (3, 1), "{message}");
                    assert!(message.contains(want), "{want}: {message}");
                }
                (Ok(()), Some(_)) | (Err(_), None) => panic!("@{attr}: want {want:?}"),
            }
        }
    }

    #[test]
    fn a_member_of_a_type_that_is_no_method_is_refused() {
        for (code, line) in [
            ("struct S {\n    @same\n    x: int\n}\n", 4),
            ("enum E {\n    @same\n    A\n}\n", 4),
            ("protocol P {\n    @same\n    fn p(self) -> int\n}\n", 4),
        ] {
            let (at, _, message) =
                expand(&format!("import std.meta\nimport same from lib\n{code}")).expect_err(code);
            assert_eq!(at, line, "{message}");
            assert!(
                message.contains("only above a `fn` or a method"),
                "{message}"
            );
        }
    }

    /// The checker reads what the user wrote: a missing `return` stays an error under a macro.
    #[test]
    fn an_error_in_a_moved_body_is_the_plain_ones() {
        for body in ["n", "return \"a\"", "m := n\n    return k"] {
            let error = |attr: &str| {
                let dir = TmpDir::new();
                dir.write("lib.chz", LIB);
                let code = format!(
                    "import same from lib\n{attr}\nfn f(n: int) -> int {{\n    {body}\n}}\n"
                );
                let entry = dir.write("main.chz", &code);
                crate::on_frontend_stack(move || {
                    let graph = build_graph(&entry, None, None, None).expect("expands");
                    let errors = crate::checker::check_graph(&graph).expect_err("a type error");
                    let e = &errors[0];
                    (e.span.line, e.span.col, e.message.clone())
                })
            };
            assert_eq!(error("@same"), error("#"), "{body}");
        }
    }
}
