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
//! `std.meta.ExprKind.Block`, and (plan T33) a member quote whose body is one or more `fn`
//! declarations. A member quote lowers each `fn` to a `std.meta.Member` value (one `fn` → a
//! `Member`, several → a `List[Member]`), so a derive can return a whole member signature instead of
//! only a body. An expression or statement that `std.meta` has no variant for stays in the compiler
//! as a [`Template`]; the macro gets `ExprKind.Other(text)` with a `Code` that names it ([`code`]).
//! Spans: literal quote nodes carry the quote's own span; a spliced hole keeps its own.

use crate::ast::{
    Binder, Block, Expr, ExprKind, FnDecl, Import, LitPattern, MatchExprArm, NodeId, Pattern,
    Quote, SourceText, Stmt, StmtKind, TextRange, Visitor, type_param_text, type_source,
    walk_block,
};
use crate::base::provider_name::{hidden_local, module_name, split_module_name};
use crate::compiler::free_reads;
use crate::lexer::Span;
use crate::resolver::{ModuleGraph, ResolveError};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

/// Quoted code that `std.meta` has no variant for, waiting for the splice.
///
/// The body is one statement; an expression is an expression statement. Each `$` hole's expression is
/// `Int(k)`: the hole takes value `k` of the `std.meta.Code`. The source is the code as written, each
/// hole a `$`, with the places in it that a copy needs when a macro takes it as an argument in turn.
/// Every name in the code is in its text.
#[derive(Debug)]
pub struct Template(pub Quote);

/// The templates of one [`super::run`], by `std.meta.Code.id`.
pub type Templates = HashMap<u32, Template>;

/// What lowering one quote reads and writes. It derefs to the module's names for `std.meta`.
struct Lower<'a> {
    meta: &'a MetaAccess,
    source: Option<SourceText>,
    templates: RefCell<&'a mut Templates>,
}

impl std::ops::Deref for Lower<'_> {
    type Target = MetaAccess;
    fn deref(&self) -> &MetaAccess {
        self.meta
    }
}

/// The spellings that name the `std.meta` types a lowered quote builds. `stmt`, `member`, `param`,
/// `type_expr`, `code`, `arm` and `pat` are resolved the same way but only needed by the quote shape
/// that uses them, so an expression-only module that from-imports `Expr`/`Span`/`ExprKind` keeps
/// working.
pub(super) struct MetaAccess {
    expr: String,
    span: String,
    kind: String,
    stmt: Option<String>,
    member: Option<String>,
    param: Option<String>,
    type_expr: Option<String>,
    code: Option<String>,
    arm: Option<String>,
    pat: Option<String>,
    /// Empty for a module without a graph.
    pub(super) arm_names: ArmNames,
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
        code: meta_member_name(stmts, "Code"),
        arm: meta_member_name(stmts, "Arm"),
        pat: meta_member_name(stmts, "Pat"),
        arm_names: ArmNames::default(),
    })
}

/// Where a binder stands, for [`ArmNames::holds`].
#[derive(Clone, Copy, PartialEq)]
pub enum ArmAt {
    /// In no `match` arm.
    Outside,
    /// In an arm, where code around it binds the same name.
    Bound,
    /// In an arm, where the name can only be a top-level one.
    Open,
}

/// The names that are no binder in a `match` arm of one module.
#[derive(Default)]
pub struct ArmNames {
    /// The module's enum variants, and the variants it imports.
    variants: HashSet<String>,
    /// The constants it declares or imports. A local of the same name shadows one.
    consts: HashSet<String>,
}

impl ArmNames {
    /// Those of module `at` of `graph`, whose statements are `stmts`.
    pub fn of(stmts: &[Stmt], graph: &ModuleGraph, at: usize) -> ArmNames {
        let mut out = ArmNames {
            variants: HashSet::from([crate::lexer::NONE.to_string()]),
            consts: consts(stmts).collect(),
        };
        for s in stmts {
            if let StmtKind::Import(Import::Variants { names, .. }) = &s.kind {
                let bound = names.iter().map(|(n, alias)| alias.as_ref().unwrap_or(n));
                out.variants.extend(bound.cloned());
            } else if let StmtKind::Enum { variants, .. } = &s.kind {
                out.variants.extend(variants.iter().map(|v| v.name.clone()));
            }
        }
        for ri in &graph.modules[at].imports {
            if let Import::From { names, .. } = &ri.import
                && let Some(from) = graph.modules.iter().position(|m| m.id == ri.target)
            {
                let bound = names.iter().filter(|(n, _)| {
                    let (home, name) = crate::resolver::declaring(graph, from, n);
                    consts(&graph.modules[home].ast.stmts).any(|c| c == name)
                });
                out.consts
                    .extend(bound.map(|(n, alias)| alias.as_ref().unwrap_or(n).clone()));
            }
        }
        out
    }

    /// Does `name` in a binder's place at `at` name a variant or a constant?
    pub fn holds(&self, name: &str, at: ArmAt) -> bool {
        at != ArmAt::Outside && self.variants.contains(name)
            || at == ArmAt::Open && self.consts.contains(name)
    }
}

fn consts(stmts: &[Stmt]) -> impl Iterator<Item = String> {
    stmts.iter().flat_map(|s| {
        if let StmtKind::Let {
            target,
            is_const: true,
            ..
        } = &s.kind
        {
            target.binder_names()
        } else {
            Vec::new()
        }
    })
}

/// Give every name that `code` binds a spelling no `$` hole can hold ([`hidden_local`]), and each use
/// of it with it. What a hole holds stays as it is. `params` are bound around `code`.
fn hide_locals(code: &mut Block, meta: &MetaAccess, params: &HashSet<String>) {
    let hidden = |name: &str, at: ArmAt| {
        let at = match at {
            ArmAt::Open if params.contains(name) => ArmAt::Bound,
            ArmAt::Open | ArmAt::Bound | ArmAt::Outside => at,
        };
        let fixed = crate::ast::is_blank_name(name) || crate::ast::is_self_name(name);
        (!fixed && !meta.arm_names.holds(name, at)).then(|| hidden_local(name, NodeId::fresh().0))
    };
    rename_binders(code, &hidden, &HashSet::new());
}

/// Give each binder in `code` the spelling that `rename(name, its place)` answers, and each use of it
/// with it. The identifiers with an id in `stay` keep their name.
///
/// The compiler's free-name walk says what a use means: when one binder gets its new name, the uses
/// that are free now, and were not before, are its uses. The walk visits an outer binder first, so a
/// use that an inner binder of the same name catches stays bound until that one's turn.
pub fn rename_binders(
    code: &mut Block,
    rename: &dyn Fn(&str, ArmAt) -> Option<String>,
    stay: &HashSet<u32>,
) {
    struct RenameNth<'a> {
        nth: usize,
        free: &'a HashSet<u32>,
        rename: &'a dyn Fn(&str, ArmAt) -> Option<String>,
        renamed: Option<HashMap<String, String>>,
    }
    impl Visitor for RenameNth<'_> {
        fn expr(&mut self, _: &mut Expr) -> bool {
            self.renamed.is_none()
        }
        fn binder(&mut self, binder: Binder<'_>) {
            if self.nth > 0 || self.renamed.is_some() {
                self.nth = self.nth.saturating_sub(1);
                return;
            }
            let mut open: HashSet<String> = HashSet::new();
            let in_arm = if let Binder::Arm(p) = &binder {
                let free = p.bare_ids().filter(|(_, id)| self.free.contains(&id.0));
                open.extend(free.map(|(name, _)| name.to_string()));
                true
            } else {
                false
            };
            let mut renamed: HashMap<String, String> = HashMap::new();
            for name in binder.names() {
                let new = match renamed.get(name) {
                    Some(new) => new.clone(),
                    None => {
                        let at = match (in_arm, open.contains(name)) {
                            (false, _) => ArmAt::Outside,
                            (true, false) => ArmAt::Bound,
                            (true, true) => ArmAt::Open,
                        };
                        let Some(new) = (self.rename)(name, at) else {
                            continue;
                        };
                        renamed.insert(name.clone(), new.clone());
                        new
                    }
                };
                *name = new;
            }
            self.renamed = Some(renamed);
        }
    }
    struct Follow(HashMap<String, String>, HashSet<u32>);
    impl Visitor for Follow {
        fn expr(&mut self, e: &mut Expr) -> bool {
            if let ExprKind::Ident(name) = &mut e.kind
                && self.1.contains(&e.id.0)
                && let Some(new) = self.0.get(name)
            {
                name.clone_from(new);
            }
            true
        }
    }
    let free = free_reads(code);
    for nth in 0.. {
        let mut visitor = RenameNth {
            nth,
            free: &free,
            rename,
            renamed: None,
        };
        walk_block(code, &mut visitor);
        let Some(renamed) = visitor.renamed else {
            return;
        };
        if renamed.is_empty() {
            continue;
        }
        let mut uses = free_reads(code);
        uses.retain(|id| !free.contains(id) && !stay.contains(id));
        walk_block(code, &mut Follow(renamed, uses));
    }
}

/// Gives each free name of quoted code the [`module_name`] of the module that holds the quote. A
/// quoted local has its hidden spelling by now ([`hide_locals`]), so every other name is free.
struct Homes {
    file: u32,
    /// The type parameters: they keep their spelling.
    types: HashSet<String>,
    /// The parameters of a quoted member, which keep it too, but name no type.
    params: HashSet<String>,
}

impl Homes {
    fn mark(&self, name: &mut String) {
        let kept =
            crate::ast::is_blank_name(name) || name.contains('$') || crate::ast::is_self_name(name);
        // File 0 is code that no file holds.
        if !kept && self.file != 0 && !self.types.contains(name) {
            *name = module_name(self.file, name);
        }
    }

    /// A bare name that [`hide_locals`] left is a variant or a constant.
    fn pattern(&self, p: &mut Pattern) {
        match p {
            Pattern::Ident(name, ..) => self.mark(name),
            Pattern::Variant {
                name,
                bindings,
                enum_name,
                module_name,
                ..
            } => {
                if let Some(head) = module_name.as_mut().or(enum_name.as_mut()) {
                    self.mark(head);
                } else {
                    self.mark(name);
                }
                bindings.iter_mut().for_each(|b| self.pattern(b));
            }
            Pattern::Tuple(ps) | Pattern::Or(ps) => ps.iter_mut().for_each(|p| self.pattern(p)),
            Pattern::Carrier { inner, .. } => self.pattern(inner),
            Pattern::Literal(_) | Pattern::Range { .. } | Pattern::Wildcard => {}
        }
    }
}

impl Visitor for Homes {
    fn expr(&mut self, e: &mut Expr) -> bool {
        if let ExprKind::Ident(name) | ExprKind::MacroCall { name, .. } = &mut e.kind
            && !self.params.contains(name)
        {
            self.mark(name);
        }
        true
    }
    fn binder(&mut self, binder: Binder<'_>) {
        if let Binder::Arm(p) = binder {
            self.pattern(p);
        }
    }
    fn type_head(&mut self, name: &mut String) {
        self.mark(name);
    }
    fn type_param(&mut self, name: &str) {
        self.types.insert(name.to_string());
    }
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
                    "this `@quote:` needs `{member}` from `std.meta`: add `import std.meta` \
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

/// Run `f` on `e` as a statement list.
pub fn as_block(e: &mut Expr, f: impl FnOnce(&mut Block)) {
    let span = e.span;
    let kind = StmtKind::Expr(std::mem::replace(e, int_lit(0, span)));
    let mut code = vec![Stmt { kind, span }];
    f(&mut code);
    if let Some(StmtKind::Expr(done)) = code.pop().map(|s| s.kind) {
        *e = done;
    }
}

/// Lower one `@quote:` expression to the AST that builds its `std.meta.Expr` value.
pub(super) fn lower_quote(
    quote: Quote,
    access: Option<&MetaAccess>,
    templates: &mut Templates,
) -> Result<Expr, ResolveError> {
    let Some(meta) = access else {
        return Err(err(
            quote.span,
            "an `@quote:` needs `import std.meta` (or `import Expr, Span, ExprKind from std.meta`) \
             in this module: the quote builds the syntax types it names"
                .to_string(),
        ));
    };
    let access = &Lower {
        meta,
        source: quote.source,
        templates: RefCell::new(templates),
    };
    let span = quote.span;
    let mut body = quote.body;
    let mut homes = Homes {
        file: if quote.written { span.source_file() } else { 0 },
        types: HashSet::new(),
        params: HashSet::new(),
    };
    if quote.written {
        // The name, the parameters and the type parameters of a quoted member are its signature.
        if body.iter().all(|s| matches!(s.kind, StmtKind::Fn(_))) {
            for s in &mut body {
                let StmtKind::Fn(decl) = &mut s.kind else {
                    unreachable!("checked above")
                };
                homes.types = decl.type_params.iter().map(|t| t.name.clone()).collect();
                for default in decl.params.iter_mut().filter_map(|p| p.default.as_mut()) {
                    as_block(default, |code| {
                        hide_locals(code, meta, &HashSet::new());
                        walk_block(code, &mut homes);
                    });
                }
                homes.params = decl.params.iter().map(|p| p.name.clone()).collect();
                hide_locals(&mut decl.body, meta, &homes.params);
                walk_block(&mut decl.body, &mut homes);
                homes.params.clear();
            }
        } else {
            hide_locals(&mut body, meta, &HashSet::new());
            walk_block(&mut body, &mut homes);
        }
    }
    // One expression keeps the expression shape every existing derive depends on (plan D35): an
    // indented quote is only a `Block` when it actually holds a statement list.
    if body.len() == 1 && matches!(body[0].kind, StmtKind::Expr(_)) {
        let Some(StmtKind::Expr(e)) = body.pop().map(|s| s.kind) else {
            unreachable!("checked above")
        };
        return lower(e, Pos::Expr, access);
    }
    // The statement of a `Template` that fills a hole; any other statement list is a `Block`.
    if !quote.written && access.source.is_some() && body.len() == 1 {
        return code(body.remove(0), false, access);
    }
    if body.is_empty() && quote.written {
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
        return lower_members(span, body, homes.file, access);
    }
    lower_block(span, body, access)
}

/// An indented expression quote: the statement list as a `std.meta.ExprKind.Block` value.
fn lower_block(span: Span, body: Vec<Stmt>, access: &Lower) -> Result<Expr, ResolveError> {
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
fn lower_members(
    span: Span,
    body: Vec<Stmt>,
    home: u32,
    access: &Lower,
) -> Result<Expr, ResolveError> {
    let member = access.need("Member", &access.member, span)?;
    let mut values = Vec::with_capacity(body.len());
    for s in body {
        let StmtKind::Fn(decl) = s.kind else {
            unreachable!("the caller checked that every statement is a fn")
        };
        values.push(lower_member(decl, &member, home, access)?);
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
fn lower_member(
    decl: FnDecl,
    member: &str,
    home: u32,
    access: &Lower,
) -> Result<Expr, ResolveError> {
    let span = decl.name_span;
    let home = || int_lit(i64::from(home), span);
    let param_name = access.need("Param", &access.param, span)?;
    let type_name = access.need("TypeExpr", &access.type_expr, span)?;
    let mut params = Vec::with_capacity(decl.params.len());
    for p in decl.params {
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
            vec![
                str_lit(text, p.name_span),
                span_cell(p.name_span, access),
                home(),
            ],
            p.name_span,
        );
        let default = match p.default {
            Some(e) => wrap_some(lower(e, Pos::Expr, access)?, p.name_span),
            None => Expr::new(ExprKind::NoneLit, p.name_span),
        };
        params.push(call(
            &param_name,
            vec![
                str_lit(p.name, p.name_span),
                ty,
                span_cell(p.name_span, access),
                default,
                bool_lit(p.is_variadic, p.name_span),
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
        vec![str_lit(ret_text, span), span_cell(span, access), home()],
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
            str_lit(String::new(), span),
            home(),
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
fn span_cell(span: Span, access: &Lower) -> Expr {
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

/// One statement of an indented `@quote:`. A plain `name := …`, a `return` and an expression have a
/// `std.meta.Stmt` variant; every other statement is a [`Template`] inside `Stmt.Plain`.
fn lower_stmt(s: Stmt, stmt_name: &str, a: &Lower) -> Result<Expr, ResolveError> {
    let span = s.span;
    let (variant, args) = match s.kind {
        StmtKind::Let {
            target: Pattern::Ident(name, _, _),
            ty: None,
            value,
            is_const: false,
            ..
        } => (
            "Let",
            vec![str_lit(name, span), lower(value, Pos::Expr, a)?],
        ),
        StmtKind::Return(value) => {
            let payload = match value {
                Some(e) => wrap_some(lower(e, Pos::Expr, a)?, span),
                None => Expr::new(ExprKind::NoneLit, span),
            };
            ("Ret", vec![payload])
        }
        StmtKind::Expr(e) => ("Plain", vec![lower(e, Pos::Expr, a)?]),
        kind @ (StmtKind::Let { .. }
        | StmtKind::Assign { .. }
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
        | StmtKind::Assert { .. }) => ("Plain", vec![code(Stmt { kind, span }, false, a)?]),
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

fn lower(e: Expr, pos: Pos, a: &Lower) -> Result<Expr, ResolveError> {
    let span = e.span;
    let kind = match e.kind {
        ExprKind::Int(n) => some(a, span, "Int", vec![int_lit(n, span)]),
        ExprKind::Float(f) => some(a, span, "Float", vec![float_lit(f, span)]),
        ExprKind::Str(s) | ExprKind::RawStr(s) => some(a, span, "Str", vec![str_lit(s, span)]),
        ExprKind::Bool(b) => some(a, span, "Bool", vec![bool_lit(b, span)]),
        ExprKind::NoneLit => some(a, span, "NoneLit", vec![]),
        ExprKind::Ident(n) => {
            let (home, name) = split_module_name(&n).unwrap_or((0, &n));
            let kind = some(a, span, "Ident", vec![str_lit(name.to_string(), span)]);
            return Ok(homed_node(span, kind, home, a));
        }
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
        // `callee(args)` with positional arguments; `ExprKind.Call` has no place for a name or a type.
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
        // `xs[i]` can also be read as a type application: only a bracket that no type fits is an
        // `ExprKind.Index`, and the checker chooses for the others after the splice.
        ExprKind::Index {
            obj,
            index: Some(ix),
            types,
        } if types.is_empty() => some(
            a,
            span,
            "Index",
            vec![lower(*obj, Pos::Expr, a)?, lower(*ix, Pos::Expr, a)?],
        ),
        ExprKind::Try(inner) => some(a, span, "Try", vec![lower(*inner, Pos::Expr, a)?]),
        ExprKind::Hole {
            expr,
            spread: false,
        } => return hole(*expr, pos, a),
        ExprKind::Hole { spread: true, .. } => return Err(misplaced_spread(span)),
        // A `match` that a macro built: it came as this variant, and no text has it.
        ExprKind::Match { scrutinee, arms }
            if a.source.is_none() && arms.iter().all(is_meta_arm) =>
        {
            let scrutinee = lower(*scrutinee, Pos::Expr, a)?;
            let mut values = Vec::with_capacity(arms.len());
            for arm in arms {
                values.push(lower_arm(arm, a)?);
            }
            let arms = Expr::new(ExprKind::List(values, None), span);
            some(a, span, "Match", vec![scrutinee, arms])
        }
        // Its code has a source of its own; the walk over the result lowers it.
        ExprKind::Quote(ref q) if !q.written => return Ok(e),
        kind @ (ExprKind::Interp(_)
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
        | ExprKind::MacroCall { .. }) => {
            let loose = is_loose(&kind);
            let e = Expr {
                kind,
                span,
                id: e.id,
            };
            let kind = StmtKind::Expr(e);
            return code(Stmt { kind, span }, loose, a);
        }
    };
    Ok(expr_node(span, kind, a))
}

/// Can `std.meta.Arm` hold this arm?
fn is_meta_arm(arm: &MatchExprArm) -> bool {
    let is_name = |p: &Pattern| matches!(p, Pattern::Ident(..));
    arm.guard.is_none()
        && match &arm.pattern {
            Pattern::Variant {
                bindings,
                module_name,
                ..
            } => module_name.is_none() && bindings.iter().all(is_name),
            Pattern::Literal(literal) => matches!(literal, LitPattern::Str(_)),
            Pattern::Wildcard => true,
            Pattern::Ident(..)
            | Pattern::Range { .. }
            | Pattern::Tuple(_)
            | Pattern::Or(_)
            | Pattern::Carrier { .. } => false,
        }
}

/// `Arm(pat, body)` for an arm that [`is_meta_arm`] accepts.
fn lower_arm(arm: MatchExprArm, a: &Lower) -> Result<Expr, ResolveError> {
    let span = arm.span;
    let pat = a.need("Pat", &a.pat, span)?;
    let pattern = if let Pattern::Variant {
        name,
        enum_name,
        bindings,
        ..
    } = &arm.pattern
    {
        let names = bindings.iter().flat_map(Pattern::binder_names).collect();
        let args = vec![
            str_lit(enum_name.clone().unwrap_or_default(), span),
            str_lit(name.clone(), span),
            str_list(names, span),
        ];
        call(&format!("{pat}.Variant"), args, span)
    } else if let Pattern::Literal(LitPattern::Str(s)) = &arm.pattern {
        call(&format!("{pat}.Str"), vec![str_lit(s.clone(), span)], span)
    } else {
        dotted(&format!("{pat}.Wild"), span)
    };
    let body = lower(arm.body, Pos::Expr, a)?;
    Ok(call(
        &a.need("Arm", &a.arm, span)?,
        vec![pattern, body],
        span,
    ))
}

/// One `$(e)` hole: a literal becomes a literal NODE (so `$(1)` is an `Int` quote and `$(x)` in a
/// callee position is an `Ident`); anything else is already an `Expr` value in the macro's scope
/// and splices as itself.
fn hole(e: Expr, pos: Pos, a: &Lower) -> Result<Expr, ResolveError> {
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
fn list_value(items: Vec<Expr>, span: Span, a: &Lower) -> Result<Expr, ResolveError> {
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

fn misplaced_spread(span: Span) -> ResolveError {
    err(
        span,
        "`$(xs...)` spreads only inside a list, tuple, map, set or call argument list".to_string(),
    )
}

// ----- code that std.meta has no variant for -----------------------------------------------

/// Whether code of this kind, written without parentheses, needs them as an operand.
fn is_loose(kind: &ExprKind) -> bool {
    matches!(
        kind,
        ExprKind::Compare { .. }
            | ExprKind::Range { .. }
            | ExprKind::NullCoalesce { .. }
            | ExprKind::Closure { .. }
            | ExprKind::Match { .. }
            | ExprKind::IfElse { .. }
            | ExprKind::Recover(..)
            | ExprKind::ElseGuard { .. }
    )
}

/// A `$` hole inside a template.
struct FoundHole {
    id: NodeId,
    span: Span,
    expr: Expr,
    spread: bool,
    pos: Pos,
    /// Where the hole sits in the quote's text.
    at: TextRange,
}

/// Takes the holes out of a template.
struct TakeHoles<'a> {
    source: Option<&'a SourceText>,
    found: Vec<FoundHole>,
    /// The ids of holes that are a callee.
    callees: HashSet<u32>,
    /// The ids of holes that stand in a list, where `$(xs...)` is legal.
    items: HashSet<u32>,
    /// The ids of the macro calls: the expander puts a result in the place of one that waits in a quote
    /// of its own.
    calls: HashSet<u32>,
    refused: Option<ResolveError>,
}

impl Visitor for TakeHoles<'_> {
    fn expr(&mut self, e: &mut Expr) -> bool {
        if let ExprKind::List(xs, _) | ExprKind::Tuple(xs) | ExprKind::Set(xs) = &e.kind {
            self.items.extend(xs.iter().map(|x| x.id.0));
        } else if let ExprKind::Call { callee, args, .. } = &e.kind {
            self.callees.insert(callee.id.0);
            self.items.extend(args.iter().map(|x| x.id.0));
        } else if let ExprKind::OptChain { call: Some(c), .. } = &e.kind {
            self.items.extend(c.args.iter().map(|x| x.id.0));
        } else if let ExprKind::MacroCall { .. } = &e.kind {
            self.calls.insert(e.id.0);
        }
        let ExprKind::Hole { expr, spread } = &mut e.kind else {
            return true;
        };
        if *spread && !self.items.contains(&e.id.0) {
            self.refused = Some(misplaced_spread(e.span));
            return false;
        }
        let written = self.source.and_then(|s| {
            let (from, to) = node_range(s, e.id)?;
            // The node's range has the parentheses around the hole.
            s.holes.iter().find(|h| h.0 >= from && h.1 <= to)
        });
        let nth = self.found.len() as u32;
        self.found.push(FoundHole {
            id: e.id,
            span: e.span,
            expr: std::mem::replace(expr, int_lit(0, e.span)),
            spread: *spread,
            pos: match self.callees.contains(&e.id.0) {
                true => Pos::Name,
                false => Pos::Expr,
            },
            at: written.copied().unwrap_or((nth, nth)),
        });
        true
    }
}

fn node_range(source: &SourceText, id: NodeId) -> Option<TextRange> {
    let at = source.nodes.iter().find(|(n, _)| n.0 == id.0);
    at.map(|(_, range)| *range)
}

/// `Code.node(…)`: one statement, or one expression as an expression statement, as a value of kind
/// `Other(text)`. The tree goes to [`Lower::templates`], and the value holds its id and what the
/// holes evaluate to, each once. `loose` is [`is_loose`].
///
/// The text is what was written, each hole replaced by the text of its value. A tree that came with
/// no source text (only `parser::parse` makes one) has the text `…`.
fn code(stmt: Stmt, loose: bool, a: &Lower) -> Result<Expr, ResolveError> {
    let span = stmt.span;
    let source = a.source.as_ref();
    let range = source.and_then(|s| {
        if let StmtKind::Expr(e) = &stmt.kind {
            return node_range(s, e.id);
        }
        let at = s.stmts.iter().find(|(at, _)| *at == span);
        at.map(|(_, range)| *range)
    });
    let mut take = TakeHoles {
        source,
        found: Vec::new(),
        callees: HashSet::new(),
        items: HashSet::new(),
        calls: HashSet::new(),
        refused: None,
    };
    let mut template = vec![stmt];
    walk_block(&mut template, &mut take);
    if let Some(e) = take.refused {
        return Err(e);
    }
    // The parser can read one bracket twice, so two nodes can be one written hole.
    let mut holes = take.found;
    holes.sort_by_key(|h| h.at);
    let mut index: HashMap<u32, i64> = HashMap::new();
    let mut written: Vec<FoundHole> = Vec::new();
    for h in holes {
        if written.last().is_none_or(|w| w.at != h.at) {
            written.push(h);
            index.insert(written[written.len() - 1].id.0, written.len() as i64 - 1);
        } else {
            index.insert(h.id.0, written.len() as i64 - 1);
        }
    }
    struct Number(HashMap<u32, i64>);
    impl Visitor for Number {
        fn expr(&mut self, e: &mut Expr) -> bool {
            if let ExprKind::Hole { expr, .. } = &mut e.kind {
                expr.kind = ExprKind::Int(self.0[&e.id.0]);
            }
            true
        }
    }
    walk_block(&mut template, &mut Number(index.clone()));

    let mut parts = vec!["…".to_string()];
    let mut nodes: Vec<(NodeId, TextRange)> = Vec::new();
    let mut open = loose;
    let chars: Vec<char> = source.map(|s| s.text.chars().collect()).unwrap_or_default();
    if let Some((from, to)) = range {
        let ends = written.iter().map(|h| h.at.0).chain([to]);
        let starts = [from].into_iter().chain(written.iter().map(|h| h.at.1));
        let pad = indent_of(&chars, from as usize);
        let cut = |i: u32, j: u32| {
            let part: String = chars[i as usize..j as usize].iter().collect();
            part.replace(&pad, "\n")
        };
        let spans: Vec<TextRange> = starts.zip(ends).collect();
        parts = spans.iter().map(|(i, j)| cut(*i, *j)).collect();
        // Where the char `at` of the quote's text is in the template's.
        let place = |at: u32| {
            let k = spans.iter().position(|(_, j)| at <= *j).unwrap_or(0);
            let before: usize = parts[..k].iter().map(|p| p.chars().count() + 1).sum();
            (before + cut(spans[k].0, at.max(spans[k].0)).chars().count()) as u32
        };
        let first = first_operand(&template).map(|x| x.id.0);
        let kept = source.iter().flat_map(|s| &s.nodes).filter(|(id, at)| {
            let wanted = take.calls.contains(&id.0) || first == Some(id.0);
            wanted && at.0 >= from && at.1 <= to
        });
        nodes.extend(kept.map(|(id, at)| (*id, (place(at.0), place(at.1)))));
        open &= !is_parenthesized(&template, source, from, &chars);
    }
    let mut values = Vec::with_capacity(written.len());
    let mut forms = Vec::with_capacity(written.len());
    for h in written {
        forms.push(str_lit(
            match (h.spread, stands_alone(&chars, h.at)) {
                (true, _) => "list",
                (false, true) => "whole",
                (false, false) => "operand",
            }
            .to_string(),
            h.span,
        ));
        values.push(match h.spread {
            true => expr_node(h.span, some(a, h.span, "List", vec![h.expr]), a),
            false => hole(h.expr, h.pos, a)?,
        });
    }
    let text = parts.join("$");
    let whole = (0, text.chars().count() as u32);
    let mut stmts = Vec::new();
    if let StmtKind::Expr(e) = &template[0].kind {
        nodes.push((e.id, whole));
    } else {
        stmts.push((span, whole));
    }
    let mut end = 0;
    let gaps = parts.iter().take(values.len()).map(|part| {
        let at = end + part.chars().count() as u32;
        end = at + 1;
        (at, end)
    });
    let holes: Vec<TextRange> = gaps.collect();
    nodes.extend(index.iter().filter_map(|(id, k)| {
        let at = holes.get(*k as usize)?;
        Some((NodeId(*id), *at))
    }));
    let list = |items| Expr::new(ExprKind::List(items, None), span);
    let id = NodeId::fresh().0;
    let node = format!("{}.node", a.need("Code", &a.code, span)?);
    let args = vec![
        span_cell(span, a),
        int_lit(i64::from(id), span),
        bool_lit(open, span),
        list(parts.into_iter().map(|p| str_lit(p, span)).collect()),
        list(values),
        list(forms),
    ];
    let source = SourceText {
        text,
        holes,
        nodes,
        stmts,
    };
    let template = Template(Quote {
        body: template,
        span,
        source: Some(source),
        written: false,
    });
    a.templates.borrow_mut().insert(id, template);
    Ok(call(&node, args, span))
}

/// The line end and the indentation of the line where char `at` starts, or the line end alone when
/// other text stands before `at`: a statement cut from its block loses the block's indentation.
fn indent_of(chars: &[char], at: usize) -> String {
    let pad = chars[..at].iter().rev().take_while(|c| **c == ' ').count();
    let starts_line = at == pad || chars[at - pad - 1] == '\n';
    format!("\n{}", " ".repeat(if starts_line { pad } else { 0 }))
}

/// The operand that the expression of `template` starts with.
fn first_operand(template: &[Stmt]) -> Option<&Expr> {
    let StmtKind::Expr(e) = &template[0].kind else {
        return None;
    };
    if let ExprKind::Compare { operands, .. } = &e.kind {
        operands.first()
    } else if let ExprKind::NullCoalesce { lhs: value, .. } | ExprKind::ElseGuard { value, .. } =
        &e.kind
    {
        Some(&**value)
    } else if let ExprKind::Range { start, .. } = &e.kind {
        start.as_deref()
    } else {
        None
    }
}

/// Is the expression of `template`, whose text starts at `from`, written inside parentheses?
fn is_parenthesized(
    template: &[Stmt],
    source: Option<&SourceText>,
    from: u32,
    chars: &[char],
) -> bool {
    // `(a) ?? b` starts with a parenthesis too, but it is the operand's.
    let operand = first_operand(template).and_then(|x| node_range(source?, x.id));
    let is_expr = matches!(template[0].kind, StmtKind::Expr(_));
    is_expr && chars[from as usize] == '(' && operand.is_none_or(|(start, _)| start != from)
}

/// Does the hole at `at` stand between brackets, commas, colons or line ends, so that no text of its
/// value needs parentheses there?
fn stands_alone(chars: &[char], at: TextRange) -> bool {
    let before = |n: usize| {
        let mut left = chars[..(at.0 as usize).min(chars.len())].iter().rev();
        left.by_ref()
            .find(|c| **c != ' ')
            .into_iter()
            .chain(left)
            .nth(n)
    };
    let opened = match before(0) {
        None => true,
        Some('=') => before(1).is_none_or(|c| !"=!<>".contains(*c)),
        Some(c) => "([{,:\n".contains(*c),
    };
    let mut right = chars[(at.1 as usize).min(chars.len())..].iter();
    opened
        && right
            .find(|c| **c != ' ')
            .is_none_or(|c| ")]},:\n".contains(*c))
}

// ----- AST builders -------------------------------------------------------------------------

/// The `ExprKind` value for a captured node (`ExprKind.Int(1)`, …).
fn some(a: &Lower, span: Span, variant: &str, args: Vec<Expr>) -> Expr {
    call(&format!("{}.{}", a.kind, variant), args, span)
}

/// `Expr(span, kind)` — one captured node.
fn expr_node(span: Span, kind: Expr, a: &Lower) -> Expr {
    homed_node(span, kind, 0, a)
}

/// `Expr(span, kind, None, home)`. Every field is written: `Checker::bind_call` copies the arguments of
/// a call that leaves out a default, so a nested quote would be copied once for each level.
fn homed_node(span: Span, kind: Expr, home: u32, a: &Lower) -> Expr {
    let no_code = Expr::new(ExprKind::NoneLit, span);
    let home = int_lit(i64::from(home), span);
    call(&a.expr, vec![span_cell(span, a), kind, no_code, home], span)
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

fn err(span: Span, message: String) -> ResolveError {
    super::err(span, message)
}
