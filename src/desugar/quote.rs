//! Quote lowering — `@quote:` becomes ordinary `std.meta` value construction (plan M2).
//!
//! The quote body is DATA, not code: this pass turns each captured node into a call that builds a
//! [`std.meta.Expr`] (`Expr(span, kind)`, `ExprKind.Int(1)`, …) and each `$(e)` hole into the
//! expression `e` itself (a hole is an `Expr` the macro already has) or, for a literal hole, a
//! literal node with that hole's own span. The result is plain AST, so the checker types it and the
//! compiler emits it like any other call — there is no separate quote typing and no second parser.
//!
//! Where the constructor NAMES come from is the module's own import of `std.meta`: an un-aliased
//! `import std.meta` gives `std.meta.Expr`; `import std.meta as meta` gives `meta.Expr`; a
//! from-import that binds all three names gives the bare bound names. A quote in a module with no
//! such import is a resolve error at the `@` — a quote cannot be quietly unshadowable without an
//! import to name the types it builds.
//!
//! Scope: expression quotes, (plan D35) an indented statement-list quote that lowers to a
//! `std.meta.ExprKind.Block` of `Let` / `Ret` / `Plain` statements, and (plan T33) a member quote
//! whose body is one or more `fn` declarations. A member quote lowers each `fn` to a
//! `std.meta.Member` value (one `fn` → a `Member`, several → a `List[Member]`), so a derive can
//! return a whole member signature instead of only a body. Any other statement kind or an
//! unsupported node kind is refused with a clear error, never faked. Spans: literal quote nodes
//! carry the quote's own span; a spliced hole keeps its own.

use crate::ast::{
    Expr, ExprKind, FnDecl, Import, Pattern, Quote, Stmt, StmtKind, type_param_text, type_source,
};
use crate::lexer::Span;
use crate::resolver::ResolveError;

/// The spellings that name the `std.meta` types a lowered quote builds. `stmt`, `member`, `param`
/// and `type_expr` are resolved the same way but only needed by the quote shape that uses them, so
/// an expression-only module that from-imports `Expr`/`Span`/`ExprKind` keeps working.
pub(super) struct MetaAccess {
    expr: String,
    span: String,
    kind: String,
    stmt: Option<String>,
    member: Option<String>,
    param: Option<String>,
    type_expr: Option<String>,
}

/// Which names this module's `std.meta` import gives the types a lowered quote builds.
///
/// A module import (aliased or not) wins over a from-import because it is the shorter spelling and
/// the one the error message recommends. `None` means the module does not import `std.meta` at all.
pub(super) fn meta_access(stmts: &[Stmt]) -> Option<MetaAccess> {
    Some(MetaAccess {
        expr: meta_member_name(stmts, "Expr")?,
        span: meta_member_name(stmts, "Span")?,
        kind: meta_member_name(stmts, "ExprKind")?,
        stmt: meta_member_name(stmts, "Stmt"),
        member: meta_member_name(stmts, "Member"),
        param: meta_member_name(stmts, "Param"),
        type_expr: meta_member_name(stmts, "TypeExpr"),
    })
}

impl MetaAccess {
    /// The spelling of `member` this module's import gives, or a resolve error naming the remedy.
    fn need(
        &self,
        member: &str,
        spelling: &Option<String>,
        span: Span,
    ) -> Result<String, ResolveError> {
        spelling.clone().ok_or_else(|| {
            err(
                span,
                format!(
                    "a member `@quote:` needs `{member}` from `std.meta`: add `import std.meta` \
                     (or import `{member}` from std.meta) to this module"
                ),
            )
        })
    }
}

/// The module prefix this module's `std.meta` import gives it: `std.meta`, or an `as` alias, or the
/// `meta` bound by `import meta from std`. `None` when the module does not import `std.meta` that way
/// (a plain from-import of members is not a prefix).
///
/// The one owner of that spelling: quote lowering and the `@generated_by` driver both read it, so
/// they cannot disagree about which import wins.
pub fn meta_prefix(stmts: &[Stmt]) -> Option<String> {
    for s in stmts {
        let StmtKind::Import(import) = &s.kind else {
            continue;
        };
        match import {
            Import::Module { path, alias, .. }
                if path == &["std".to_string(), "meta".to_string()] =>
            {
                return Some(alias.clone().unwrap_or_else(|| "std.meta".to_string()));
            }
            Import::From { path, names, .. } if path == &["std".to_string()] => {
                if let Some((_, a)) = names.iter().find(|(n, _)| n == "meta") {
                    return Some(a.clone().unwrap_or_else(|| "meta".to_string()));
                }
            }
            Import::Module { .. } | Import::From { .. } | Import::Variants { .. } => {}
        }
    }
    None
}

/// Every spelling this module's imports give one `std.meta` member, in the order a name resolves:
/// module prefixes first (`std.meta.Member`, an `as` alias, the `$meta` runner alias), then the
/// names a from-import binds (possibly split across several `from std.meta` lines). Empty when the
/// module binds the member no way.
///
/// [`meta_member_name`] is the first (the one a lowered quote spells); the whole set is for a
/// caller that must RECOGNIZE a type text already written with any legal spelling.
pub fn meta_member_names(stmts: &[Stmt], member: &str) -> Vec<String> {
    let mut out = Vec::new();
    for s in stmts {
        let StmtKind::Import(import) = &s.kind else {
            continue;
        };
        match import {
            Import::Module { path, alias, .. }
                if path == &["std".to_string(), "meta".to_string()] =>
            {
                let prefix = alias.clone().unwrap_or_else(|| "std.meta".to_string());
                out.push(format!("{prefix}.{member}"));
            }
            Import::From { path, names, .. } if path == &["std".to_string()] => {
                if let Some((_, a)) = names.iter().find(|(n, _)| n == "meta") {
                    let prefix = a.clone().unwrap_or_else(|| "meta".to_string());
                    out.push(format!("{prefix}.{member}"));
                }
            }
            Import::Module { .. } | Import::From { .. } | Import::Variants { .. } => {}
        }
    }
    for s in stmts {
        if let StmtKind::Import(Import::From { path, names, .. }) = &s.kind
            && path == &["std".to_string(), "meta".to_string()]
            && let Some((_, a)) = names.iter().find(|(n, _)| n == member)
        {
            out.push(a.clone().unwrap_or_else(|| member.to_string()));
        }
    }
    out
}

/// This module's spelling of one `std.meta` member: `<prefix>.Struct` when the module imports
/// `std.meta` as a module, else the name a from-import binds. `None` when the module binds neither.
pub fn meta_member_name(stmts: &[Stmt], member: &str) -> Option<String> {
    meta_member_names(stmts, member).into_iter().next()
}

/// The AST that builds `e` as a `std.meta.Expr` value, under the capture rules of `@quote: e`; an
/// error when a quotation cannot hold `e`. `expr`, `span` and `kind` spell `std.meta`'s `Expr`, `Span`
/// and `ExprKind` in the module the result goes to.
pub fn capture_expr(
    e: Expr,
    expr: String,
    span: String,
    kind: String,
) -> Result<Expr, ResolveError> {
    let access = MetaAccess {
        expr,
        span,
        kind,
        stmt: None,
        member: None,
        param: None,
        type_expr: None,
    };
    lower(e, Pos::Expr, &access)
}

/// Lower one `@quote:` expression to the AST that builds its `std.meta.Expr` value.
pub(super) fn lower_quote(quote: Quote, access: Option<&MetaAccess>) -> Result<Expr, ResolveError> {
    let Some(access) = access else {
        return Err(err(
            quote.span,
            "an `@quote:` needs `import std.meta` (or `import Expr, Span, ExprKind from std.meta`) \
             in this module: the quote builds the syntax types it names"
                .to_string(),
        ));
    };
    let span = quote.span;
    let mut body = quote.body;
    // One expression keeps the expression shape every existing derive depends on (plan D35): an
    // indented quote is only a `Block` when it actually holds a statement list.
    if body.len() == 1 && matches!(body[0].kind, StmtKind::Expr(_)) {
        let Some(StmtKind::Expr(e)) = body.pop().map(|s| s.kind) else {
            unreachable!("checked above")
        };
        return lower(e, Pos::Expr, access);
    }
    if body.is_empty() {
        return Err(err(span, "an `@quote:` needs a body".to_string()));
    }
    // A member quote (plan T33) is an indented `@quote:` whose body is `fn` declarations: each
    // lowers to a `std.meta.Member` VALUE, not to syntax data. Mixing them with ordinary
    // statements has no meaning, so it is refused here instead of silently picking one shape.
    let fns = body
        .iter()
        .filter(|s| matches!(s.kind, StmtKind::Fn(_)))
        .count();
    if fns > 0 {
        if fns != body.len() {
            return Err(err(
                span,
                "an `@quote:` body is either expression statements or `fn` declarations, not both"
                    .to_string(),
            ));
        }
        return lower_members(span, body, access);
    }
    lower_block(span, body, access)
}

/// An indented expression quote: the statement list as a `std.meta.ExprKind.Block` value.
fn lower_block(span: Span, body: Vec<Stmt>, access: &MetaAccess) -> Result<Expr, ResolveError> {
    let Some(stmt_name) = access.stmt.clone() else {
        return Err(err(
            span,
            "a block `@quote:` needs `Stmt` from `std.meta`: add `import std.meta` (or import \
             `Stmt` from std.meta)"
                .to_string(),
        ));
    };
    let mut values = Vec::with_capacity(body.len());
    for s in body {
        values.push(lower_stmt(s, &stmt_name, access)?);
    }
    let list = Expr::new(ExprKind::List(values, None), span);
    Ok(expr_node(
        span,
        some(access, span, "Block", vec![list]),
        access,
    ))
}

/// The `fn` declarations of a member quote as one `Member` value (one `fn`) or a `List[Member]`.
fn lower_members(span: Span, body: Vec<Stmt>, access: &MetaAccess) -> Result<Expr, ResolveError> {
    let member = access.need("Member", &access.member, span)?;
    let mut values = Vec::with_capacity(body.len());
    for s in body {
        let StmtKind::Fn(decl) = s.kind else {
            unreachable!("the caller checked that every statement is a fn")
        };
        values.push(lower_member(decl, &member, access)?);
    }
    if values.len() == 1 {
        return Ok(values.pop().expect("one member"));
    }
    Ok(Expr::new(ExprKind::List(values, None), span))
}

/// One quoted `fn` as `std.meta.Member(name, params, ret, type_params, where_bounds, body, span)`.
///
/// The parameter/return types keep their SURFACE spelling (the one owner is `ast::type_source`), so
/// the spliced member parses back to the same type. `self` has no annotation; it is spelled `None`,
/// the void text the input view already uses for it, and the decoder restores it as untyped.
fn lower_member(decl: FnDecl, member: &str, access: &MetaAccess) -> Result<Expr, ResolveError> {
    let span = decl.name_span;
    let param_name = access.need("Param", &access.param, span)?;
    let type_name = access.need("TypeExpr", &access.type_expr, span)?;
    let mut params = Vec::with_capacity(decl.params.len());
    for p in &decl.params {
        // The Member wire form carries a param as (name, type text) only: a default, a variadic
        // marker or a missing type would splice a silently changed signature. Refuse them here,
        // at the param, like `lower_stmt` refuses statements it cannot capture — never fake.
        if p.default.is_some() {
            return Err(err(
                p.name_span,
                format!(
                    "a quoted member's parameter `{}` cannot carry a default value yet (the \
                     `Member` form has no cell for it)",
                    p.name
                ),
            ));
        }
        if p.is_variadic {
            return Err(err(
                p.name_span,
                format!(
                    "a quoted member's parameter `{}` cannot be variadic yet (the `Member` form \
                     has no cell for it)",
                    p.name
                ),
            ));
        }
        if p.ty.is_none() && !crate::ast::is_self_name(&p.name) {
            return Err(err(
                p.name_span,
                format!(
                    "a quoted member's parameter `{}` needs a type (only `self` may be untyped)",
                    p.name
                ),
            ));
        }
        let text =
            p.ty.as_ref()
                .map(type_source)
                .unwrap_or_else(|| "None".to_string());
        let ty = call(
            &type_name,
            vec![str_lit(text, p.name_span), span_cell(p.name_span, access)],
            p.name_span,
        );
        params.push(call(
            &param_name,
            vec![
                str_lit(p.name.clone(), p.name_span),
                ty,
                span_cell(p.name_span, access),
            ],
            p.name_span,
        ));
    }
    let ret_text = decl
        .ret
        .as_ref()
        .map(type_source)
        .unwrap_or_else(|| "None".to_string());
    let ret = call(
        &type_name,
        vec![str_lit(ret_text, span), span_cell(span, access)],
        span,
    );
    let type_params = str_list(
        decl.type_params.iter().map(|t| t.name.clone()).collect(),
        span,
    );
    // Bounds live in TWO surface places (`fn f[T: Schema]` and `where T: Schema`); `Member` has one
    // text list, so both are rendered here, type-parameter entries first. T34 merges them by name.
    let mut bounds: Vec<String> = decl
        .type_params
        .iter()
        .filter(|t| !t.bounds.is_empty())
        .map(type_param_text)
        .collect();
    bounds.extend(decl.where_bounds.iter().map(type_param_text));
    let where_bounds = str_list(bounds, span);
    let body = lower_block(span, decl.body, access)?;
    Ok(call(
        member,
        vec![
            str_lit(decl.name, span),
            Expr::new(ExprKind::List(params, None), span),
            ret,
            type_params,
            where_bounds,
            wrap_some(body, span),
            span_cell(span, access),
        ],
        span,
    ))
}

/// `[a, b]` as a `List[str]` value of string literals.
fn str_list(items: Vec<String>, span: Span) -> Expr {
    Expr::new(
        ExprKind::List(items.into_iter().map(|s| str_lit(s, span)).collect(), None),
        span,
    )
}

/// `Span(line, col, file)` for a node.
fn span_cell(span: Span, access: &MetaAccess) -> Expr {
    call(
        &access.span,
        vec![
            int_lit(i64::from(span.line), span),
            int_lit(i64::from(span.col), span),
            int_lit(i64::from(span.file), span),
        ],
        span,
    )
}

/// One statement of an indented `@quote:`. The meta `Stmt` set is `Let`, `Ret` and `Plain`; every
/// other statement is refused AT ITS OWN SPAN, never dropped (plan D35).
fn lower_stmt(s: Stmt, stmt_name: &str, a: &MetaAccess) -> Result<Expr, ResolveError> {
    let span = s.span;
    let (variant, args) = match s.kind {
        StmtKind::Let {
            target,
            ty,
            value,
            is_const,
            ..
        } => {
            let Pattern::Ident(name, _, _) = target else {
                return Err(err(
                    span,
                    "an indented `@quote:` supports `name := …` with a plain name, not a \
                     destructuring pattern"
                        .to_string(),
                ));
            };
            if ty.is_some() {
                return Err(err(
                    span,
                    "an indented `@quote:` let cannot carry a type annotation yet".to_string(),
                ));
            }
            if is_const {
                return Err(err(
                    span,
                    "an indented `@quote:` cannot capture a `const` binding yet".to_string(),
                ));
            }
            (
                "Let",
                vec![str_lit(name, span), lower(value, Pos::Expr, a)?],
            )
        }
        StmtKind::Return(value) => {
            let payload = match value {
                Some(e) => wrap_some(lower(e, Pos::Expr, a)?, span),
                None => Expr::new(ExprKind::NoneLit, span),
            };
            ("Ret", vec![payload])
        }
        StmtKind::Expr(e) => ("Plain", vec![lower(e, Pos::Expr, a)?]),
        other @ (StmtKind::Assign { .. }
        | StmtKind::Fn(_)
        | StmtKind::Struct { .. }
        | StmtKind::Protocol { .. }
        | StmtKind::Enum { .. }
        | StmtKind::TypeAlias { .. }
        | StmtKind::If { .. }
        | StmtKind::For { .. }
        | StmtKind::While { .. }
        | StmtKind::Match { .. }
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
        | StmtKind::Assert { .. }) => {
            return Err(err(
                span,
                format!(
                    "an indented `@quote:` supports `let`, `return` and expression statements; \
                     {} is not implemented yet",
                    stmt_kind_name(&other)
                ),
            ));
        }
    };
    Ok(call(&format!("{stmt_name}.{variant}"), args, span))
}

/// `?e` — an `Option[Expr]` payload for `Stmt.Ret`. Chezzi spells `Some` as the prefix `?`; a bare
/// `Some` name is not resolvable.
fn wrap_some(e: Expr, span: Span) -> Expr {
    Expr::new(
        ExprKind::Unary {
            op: crate::ast::UnaryOp::Wrap,
            expr: Box::new(e),
        },
        span,
    )
}

/// Where a hole sits. It only changes how a *literal* hole is read: a string splice in a name
/// position becomes an identifier, everywhere else a string literal (plan: position-typed holes).
#[derive(Clone, Copy, PartialEq)]
enum Pos {
    Expr,
    Name,
}

fn lower(e: Expr, pos: Pos, a: &MetaAccess) -> Result<Expr, ResolveError> {
    let span = e.span;
    // The refusal names WHICH node is uncapturable; computed before the kind is moved.
    let refused = kind_name(&e.kind);
    let kind = match e.kind {
        ExprKind::Int(n) => some(a, span, "Int", vec![int_lit(n, span)]),
        ExprKind::Float(f) => some(a, span, "Float", vec![float_lit(f, span)]),
        ExprKind::Str(s) | ExprKind::RawStr(s) => some(a, span, "Str", vec![str_lit(s, span)]),
        ExprKind::Bool(b) => some(a, span, "Bool", vec![bool_lit(b, span)]),
        ExprKind::NoneLit => some(a, span, "NoneLit", vec![]),
        ExprKind::Ident(n) => some(a, span, "Ident", vec![str_lit(n, span)]),
        ExprKind::List(items, _) => some(a, span, "List", vec![list_value(items, span, a)?]),
        ExprKind::Tuple(items) => some(a, span, "Tuple", vec![list_value(items, span, a)?]),
        ExprKind::Map(pairs) => {
            let mut flat = Vec::with_capacity(pairs.len() * 2);
            for (k, v) in pairs {
                flat.push(k);
                flat.push(v);
            }
            some(a, span, "Map", vec![list_value(flat, span, a)?])
        }
        ExprKind::Binary { op, lhs, rhs } => some(
            a,
            span,
            "Binary",
            vec![
                str_lit(binary_text(op), span),
                lower(*lhs, Pos::Expr, a)?,
                lower(*rhs, Pos::Expr, a)?,
            ],
        ),
        ExprKind::Unary { op, expr } => some(
            a,
            span,
            "Unary",
            vec![str_lit(unary_text(op), span), lower(*expr, Pos::Expr, a)?],
        ),
        // `callee(args)`: positional args only in M2. A named argument or a type application needs
        // a wider meta vocabulary than the kind enum has today, so it is refused, not lost.
        ExprKind::Call {
            callee,
            args,
            named,
            type_args,
            bracket,
        } if named.is_empty() && type_args.is_empty() && bracket.is_none() => some(
            a,
            span,
            "Call",
            vec![lower(*callee, Pos::Name, a)?, list_value(args, span, a)?],
        ),
        ExprKind::Field { obj, name, .. } => some(
            a,
            span,
            "Field",
            vec![lower(*obj, Pos::Expr, a)?, str_lit(name, span)],
        ),
        ExprKind::Index { obj, index, types } if types.is_empty() => match index {
            Some(ix) => some(
                a,
                span,
                "Index",
                vec![lower(*obj, Pos::Expr, a)?, lower(*ix, Pos::Expr, a)?],
            ),
            None => return Err(unsupported(span, "a type application")),
        },
        ExprKind::Try(inner) => some(a, span, "Try", vec![lower(*inner, Pos::Expr, a)?]),
        ExprKind::Hole {
            expr,
            spread: false,
        } => return hole(*expr, pos, a),
        ExprKind::Hole { spread: true, .. } => {
            return Err(err(
                span,
                "`$(xs...)` spreads only inside a list, tuple, map or call argument list"
                    .to_string(),
            ));
        }
        // Everything else has no meta representation in this build; the error names it.
        ExprKind::Interp(_)
        | ExprKind::Bytes(_)
        | ExprKind::Pass
        | ExprKind::Compare { .. }
        | ExprKind::Range { .. }
        | ExprKind::Set(_)
        | ExprKind::Comprehension { .. }
        | ExprKind::Call { .. }
        | ExprKind::Index { .. }
        | ExprKind::OptChain { .. }
        | ExprKind::NullCoalesce { .. }
        | ExprKind::Closure { .. }
        | ExprKind::Match { .. }
        | ExprKind::IfElse { .. }
        | ExprKind::Recover(..)
        | ExprKind::ElseGuard { .. }
        | ExprKind::Quote(_)
        | ExprKind::MacroCall { .. } => return Err(unsupported(span, refused)),
    };
    Ok(expr_node(span, kind, a))
}

/// One `$(e)` hole: a literal becomes a literal NODE (so `$(1)` is an `Int` quote and `$(x)` in a
/// callee position is an `Ident`); anything else is already an `Expr` value in the macro's scope
/// and splices as itself.
fn hole(e: Expr, pos: Pos, a: &MetaAccess) -> Result<Expr, ResolveError> {
    let span = e.span;
    let kind = match e.kind {
        ExprKind::Int(n) => some(a, span, "Int", vec![int_lit(n, span)]),
        ExprKind::Float(f) => some(a, span, "Float", vec![float_lit(f, span)]),
        ExprKind::Str(s) | ExprKind::RawStr(s) if pos == Pos::Name => {
            some(a, span, "Ident", vec![str_lit(s, span)])
        }
        ExprKind::Str(s) | ExprKind::RawStr(s) => some(a, span, "Str", vec![str_lit(s, span)]),
        ExprKind::Bool(b) => some(a, span, "Bool", vec![bool_lit(b, span)]),
        ExprKind::NoneLit => some(a, span, "NoneLit", vec![]),
        // The hole's expression is an `Expr` the macro built; splice the value itself.
        ExprKind::Ident(_)
        | ExprKind::Interp(_)
        | ExprKind::Bytes(_)
        | ExprKind::Pass
        | ExprKind::Quote(_)
        | ExprKind::Hole { .. }
        | ExprKind::MacroCall { .. }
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
        | ExprKind::ElseGuard { .. } => return Ok(e),
    };
    Ok(expr_node(span, kind, a))
}

/// A `List[Expr]` value for a list/tuple/map/argument list, flattening `$(xs...)` spreads into
/// `[…] + xs + […]` (list `+` concatenates).
fn list_value(items: Vec<Expr>, span: Span, a: &MetaAccess) -> Result<Expr, ResolveError> {
    if !items
        .iter()
        .any(|i| matches!(i.kind, ExprKind::Hole { spread: true, .. }))
    {
        let mut lowered = Vec::with_capacity(items.len());
        for item in items {
            lowered.push(lower(item, Pos::Expr, a)?);
        }
        return Ok(Expr::new(ExprKind::List(lowered, None), span));
    }
    let mut out: Option<Expr> = None;
    let mut chunk: Vec<Expr> = Vec::new();
    let flush = |chunk: &mut Vec<Expr>, out: &mut Option<Expr>| {
        if chunk.is_empty() {
            return;
        }
        let lit = Expr::new(ExprKind::List(std::mem::take(chunk), None), span);
        *out = Some(match out.take() {
            None => lit,
            Some(prev) => Expr::new(
                ExprKind::Binary {
                    op: crate::ast::BinaryOp::Add,
                    lhs: Box::new(prev),
                    rhs: Box::new(lit),
                },
                span,
            ),
        });
    };
    for item in items {
        if matches!(item.kind, ExprKind::Hole { spread: true, .. }) {
            let ExprKind::Hole { expr, spread: true } = item.kind else {
                unreachable!("checked above")
            };
            flush(&mut chunk, &mut out);
            out = Some(match out.take() {
                None => *expr,
                Some(prev) => Expr::new(
                    ExprKind::Binary {
                        op: crate::ast::BinaryOp::Add,
                        lhs: Box::new(prev),
                        rhs: expr,
                    },
                    span,
                ),
            });
        } else {
            chunk.push(lower(item, Pos::Expr, a)?);
        }
    }
    flush(&mut chunk, &mut out);
    Ok(out.unwrap_or_else(|| Expr::new(ExprKind::List(Vec::new(), None), span)))
}

// ----- AST builders -------------------------------------------------------------------------

/// The `ExprKind` value for a captured node (`ExprKind.Int(1)`, …).
fn some(a: &MetaAccess, span: Span, variant: &str, args: Vec<Expr>) -> Expr {
    call(&format!("{}.{}", a.kind, variant), args, span)
}

/// `Expr(span, kind)` — one captured node.
fn expr_node(span: Span, kind: Expr, a: &MetaAccess) -> Expr {
    call(&a.expr, vec![span_cell(span, a), kind], span)
}

fn call(path: &str, args: Vec<Expr>, span: Span) -> Expr {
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

fn int_lit(n: i64, span: Span) -> Expr {
    Expr::new(ExprKind::Int(n), span)
}

fn float_lit(f: f64, span: Span) -> Expr {
    Expr::new(ExprKind::Float(f), span)
}

fn str_lit(s: String, span: Span) -> Expr {
    Expr::new(ExprKind::Str(s), span)
}

fn bool_lit(b: bool, span: Span) -> Expr {
    Expr::new(ExprKind::Bool(b), span)
}

fn binary_text(op: crate::ast::BinaryOp) -> String {
    use crate::ast::BinaryOp::*;
    match op {
        Add => "+",
        Sub => "-",
        Mul => "*",
        Div => "/",
        Mod => "%",
        Lt => "<",
        LtEq => "<=",
        Gt => ">",
        GtEq => ">=",
        Eq => "==",
        NotEq => "!=",
        And => "and",
        Or => "or",
        BitAnd => "&",
        BitOr => "|",
        BitXor => "^",
        Shl => "<<",
        Shr => ">>",
        In => "in",
    }
    .to_string()
}

fn unary_text(op: crate::ast::UnaryOp) -> String {
    use crate::ast::UnaryOp::*;
    match op {
        Neg => "-",
        Not => "not ",
        ErrVal => "!",
        Wrap => "?",
    }
    .to_string()
}

fn unsupported(span: Span, what: &str) -> ResolveError {
    err(
        span,
        format!("an `@quote:` cannot capture {what} yet (M2 captures expressions only)"),
    )
}

/// The one name each uncapturable node reports, so the refusal says WHICH thing is unsupported.
fn kind_name(k: &ExprKind) -> &'static str {
    match k {
        ExprKind::Interp(_) => "an interpolated string",
        ExprKind::Bytes(_) => "a byte-string literal",
        ExprKind::Pass => "`pass`",
        ExprKind::Compare { .. } => "a chained comparison",
        ExprKind::Range { .. } => "a range",
        ExprKind::Set(_) => "a set literal",
        ExprKind::Comprehension { .. } => "a comprehension",
        ExprKind::Call { .. } => "a call with named or type arguments",
        ExprKind::Index { .. } => "a type application",
        ExprKind::OptChain { .. } => "an optional chain (`?.`)",
        ExprKind::NullCoalesce { .. } => "a null-coalesce (`??`)",
        ExprKind::Closure { .. } => "a closure",
        ExprKind::Match { .. } => "a match expression",
        ExprKind::IfElse { .. } => "an if-else expression",
        ExprKind::Recover(..) => "a `recover:` block",
        ExprKind::ElseGuard { .. } => "an `else` guard",
        ExprKind::Quote(_) => "a nested quote",
        ExprKind::Hole { .. } => "a hole",
        ExprKind::MacroCall { .. } => "a macro call",
        // Captured nodes are matched above; these arms exist only so the match stays exhaustive.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Ident(_)
        | ExprKind::List(..)
        | ExprKind::Tuple(_)
        | ExprKind::Map(_)
        | ExprKind::Unary { .. }
        | ExprKind::Binary { .. }
        | ExprKind::Field { .. }
        | ExprKind::Try(_) => "this node",
    }
}

/// The one name each uncapturable STATEMENT reports (an indented quote captures only `let`,
/// `return` and an expression statement).
fn stmt_kind_name(s: &StmtKind) -> &'static str {
    match s {
        StmtKind::Let { .. } => "a `let`",
        StmtKind::Assign { .. } => "an assignment",
        StmtKind::Fn(_) => "a nested `fn`",
        StmtKind::Struct { .. } => "a nested struct declaration",
        StmtKind::Protocol { .. } => "a nested protocol declaration",
        StmtKind::Enum { .. } => "a nested enum declaration",
        StmtKind::TypeAlias { .. } => "a nested type alias",
        StmtKind::If { .. } => "an `if` statement",
        StmtKind::For { .. } => "a `for` loop",
        StmtKind::While { .. } => "a `while` loop",
        StmtKind::Match { .. } => "a `match` statement",
        StmtKind::Return(_) => "a `return`",
        StmtKind::Yield(_) => "a `yield`",
        StmtKind::Defer(_) => "a `defer`",
        StmtKind::Parallel { .. } => "a `parallel:` block",
        StmtKind::Spawn(_) => "a `spawn`",
        StmtKind::Wait { .. } => "a `wait:` block",
        StmtKind::Break => "`break`",
        StmtKind::Continue => "`continue`",
        StmtKind::Pass => "`pass`",
        StmtKind::Import(_) => "an import",
        StmtKind::Extern { .. } => "an `extern` block",
        StmtKind::Native(_) => "a `native fn`",
        StmtKind::NativeStruct { .. } => "a `native struct`",
        StmtKind::NativeEnum { .. } => "a `native enum`",
        StmtKind::NativeType { .. } => "a `native type`",
        StmtKind::Assert { .. } => "an `assert`",
        StmtKind::Expr(_) => "an expression statement",
    }
}

fn err(span: Span, message: String) -> ResolveError {
    super::err(span, message)
}
