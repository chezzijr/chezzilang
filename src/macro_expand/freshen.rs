//! Splice hygiene for macro results (productionization item 5): `gensym`-marked binders stay
//! unique per call site after splicing.
//!
//! The hygiene contract is by NAME SPELLING, decided when a macro author builds a binder: a
//! binder named with `std.meta.gensym` (`prefix$n`, unspellable in Chezzi source because `$`
//! starts a hole) can never capture a call-site name, and a plain-spelled binder can. Plain binders
//! keep capture-by-spelling semantics, by contract.
//!
//! What splice freshening DOES guarantee is that `$`-marked names stay unique across a whole
//! compilation. The batch runner gives each call site a fresh VM, so the Chezzi-side gensym
//! counter restarts at 1 per site and two sites mint the same `value$1`; freshening each
//! decoded result from a counter shared over the whole `expand()` run makes every site's
//! binders distinct, including nested-collision shapes (two binders that minted one spelling)
//! once macro-in-hole expansions exist. Only the reference in a binder's own scope follows.
//!
//! A `$` binder can only be one that a macro builds node by node: a `match` arm's or a block's
//! `let`. This walk carries the scope `env` for those. Every other kind comes from a template
//! (`template.rs`), whose own binders have a number each, so no scope starts there: the flat
//! `visit_exprs` renames the uses in it. The binders in a template's holes are already renamed
//! ([`freshen_values`]). Fresh names are `{old}${n}`.
//!
//! A name that an `@quote` binds is hidden already (`t$q41`, `desugar/quote.rs`), and code in a
//! `$` hole never holds it, except a second copy of the same quote. The code of an inner copy
//! stands in a scope of its own, or it is a block whose statements join those of the outer block:
//! [`number_copy`] gives each block its own number.
//!
//! A result can hold a macro call, whose macro gets these names in its arguments and can bind them
//! again: it can be the same quote, or a macro whose first `gensym` is `v$1` too. So [`number_rest`]
//! numbers what is left in each result.

use super::template::HoleValue;
use super::wire::QuotedDecl;
use crate::ast::{
    Binder, Block, Expr, ExprKind, Param, Pattern, Stmt, StmtKind, Visitor, visit_exprs,
    visit_exprs_in_block, walk_block,
};
use crate::base::provider_name::{is_uncopied_gensym, is_uncopied_local};

/// Freshen every `$`-marked binder `e` introduces (plain-spelled binders keep their spelling by
/// contract). `counter` is shared across a whole `expand()` run so two sites of one macro (each
/// run in a fresh VM, where a Chezzi-side counter repeats) still splice distinct binder names.
pub fn freshen_binders(e: &mut Expr, counter: &mut u32) {
    let mut env: Vec<(String, String)> = Vec::new();
    freshen_expr(e, &mut env, counter);
}

/// Freshen a generated body's statement list. Statements are walked in order, so a `$`-marked
/// `let` binder is visible (and renamed) in the statements after it.
pub fn freshen_statements(stmts: &mut [Stmt], counter: &mut u32) {
    let mut env: Env = Vec::new();
    for stmt in stmts {
        freshen_stmt(stmt, &mut env, counter);
    }
}

/// Freshen the binders in the holes of one template, in source order. A `let` in one hole is visible
/// in the holes after it (`$(setup)` and then `$(use)` in one loop body).
pub(super) fn freshen_values(values: &mut [HoleValue], counter: &mut u32) {
    let mut env: Env = Vec::new();
    for value in values {
        match value {
            HoleValue::Expr(e) => freshen_expr(e, &mut env, counter),
            HoleValue::Block(stmts) => {
                for stmt in stmts {
                    freshen_stmt(stmt, &mut env, counter);
                }
            }
        }
    }
}

/// Give the hidden locals of one decoded block the number of this copy. The blocks inside it have
/// theirs.
pub(super) fn number_copy(stmts: &mut Block, counter: &mut u32) {
    number(stmts, &is_uncopied_local, false, counter);
}

/// Give each hidden local and `gensym` name in one freshened result that has no number yet the number
/// of this result. `params` are the parameters of a returned member, which are its signature.
pub(super) fn number_rest(stmts: &mut Block, params: &[Param], counter: &mut u32) {
    number(stmts, &|name| is_rest(name, params), false, counter);
}

fn is_rest(name: &str, params: &[Param]) -> bool {
    is_uncopied_local(name) || is_uncopied_gensym(name) && params.iter().all(|p| p.name != name)
}

/// [`number_rest`] for declarations that one macro returned: they get one number, so that a `gensym`
/// name that one of them declares is the same name in the others, and in no other result.
pub(super) fn number_decls(decls: &mut [QuotedDecl], counter: &mut u32) {
    let n = *counter;
    *counter += 1;
    for decl in decls {
        let name = decl.name_mut();
        if is_uncopied_gensym(name) {
            *name = format!("{name}${n}");
        }
        decl.each_code(&mut |code, params| {
            number(code, &|name| is_rest(name, params), true, &mut n.clone());
        });
    }
}

/// `members` says that a `gensym` name after a `.` is numbered too: it is a helper method.
fn number(
    stmts: &mut Block,
    is_unnumbered: &dyn Fn(&str) -> bool,
    members: bool,
    counter: &mut u32,
) {
    struct Copy<'a> {
        is_unnumbered: &'a dyn Fn(&str) -> bool,
        members: bool,
        n: u32,
        used: bool,
    }
    impl Copy<'_> {
        fn number(&mut self, name: &mut String) {
            if (self.is_unnumbered)(name) {
                *name = format!("{name}${}", self.n);
                self.used = true;
            }
        }
    }
    impl Visitor for Copy<'_> {
        fn expr(&mut self, e: &mut Expr) -> bool {
            if let ExprKind::Ident(name) = &mut e.kind {
                self.number(name);
            } else if let ExprKind::Field { name, .. } = &mut e.kind
                && self.members
                && is_uncopied_gensym(name)
            {
                self.number(name);
            }
            true
        }
        fn binder(&mut self, binder: Binder<'_>) {
            for name in binder.names() {
                self.number(name);
            }
        }
    }
    let mut copy = Copy {
        is_unnumbered,
        members,
        n: *counter,
        used: false,
    };
    walk_block(stmts, &mut copy);
    *counter += u32::from(copy.used);
}

/// Rename `e` itself when it is a use of a binder in `env`.
fn rename_use(e: &mut Expr, env: &Env) {
    if let ExprKind::Ident(name) = &mut e.kind
        && let Some(fresh) = lookup(env, name)
    {
        *name = fresh;
    }
}

fn freshen_stmt(stmt: &mut Stmt, env: &mut Env, counter: &mut u32) {
    match &mut stmt.kind {
        StmtKind::Let { target, value, .. } => {
            // The initializer runs before the binder exists, so it is renamed under the OUTER env.
            freshen_expr(value, env, counter);
            if let Pattern::Ident(name, ..) = target
                && name.contains('$')
            {
                let fresh = fresh_name(name, counter);
                let old = std::mem::replace(name, fresh.clone());
                env.push((old, fresh));
            }
        }
        StmtKind::Return(Some(e)) | StmtKind::Expr(e) => freshen_expr(e, env, counter),
        StmtKind::Return(None) => {}
        // Template code.
        StmtKind::Assign { .. }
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
        | StmtKind::Import(_)
        | StmtKind::Extern { .. }
        | StmtKind::Native(_)
        | StmtKind::NativeStruct { .. }
        | StmtKind::NativeEnum { .. }
        | StmtKind::NativeType { .. }
        | StmtKind::Assert { .. } => {
            visit_exprs_in_block(std::slice::from_mut(stmt), &mut |e| {
                rename_use(e, env);
                true
            });
        }
    }
}

/// `(old, fresh)` substitutions in scope, innermost last.
type Env = Vec<(String, String)>;

fn lookup(env: &Env, name: &str) -> Option<String> {
    env.iter()
        .rev()
        .find(|(old, _)| old == name)
        .map(|(_, fresh)| fresh.clone())
}

fn fresh_name(old: &str, counter: &mut u32) -> String {
    let n = *counter;
    *counter += 1;
    format!("{old}${n}")
}

fn freshen_expr(e: &mut Expr, env: &mut Env, counter: &mut u32) {
    match &mut e.kind {
        ExprKind::Ident(_) => rename_use(e, env),
        ExprKind::Match { scrutinee, arms } => {
            // Binders scope over their arm's guard and body only — never the scrutinee.
            freshen_expr(scrutinee, env, counter);
            for arm in arms {
                let mut map: Env = Vec::new();
                freshen_pattern(&mut arm.pattern, &mut map, counter);
                let base = env.len();
                env.extend(map);
                if let Some(guard) = &mut arm.guard {
                    freshen_expr(guard, env, counter);
                }
                freshen_expr(&mut arm.body, env, counter);
                env.truncate(base);
            }
        }
        // Transparent constructors: recurse under the same env so an outer binder's references
        // still follow through them, and a nested `match` freshens its own binders.
        ExprKind::List(items, _) | ExprKind::Tuple(items) => {
            for item in items {
                freshen_expr(item, env, counter);
            }
        }
        ExprKind::Map(pairs) => {
            for (key, value) in pairs {
                freshen_expr(key, env, counter);
                freshen_expr(value, env, counter);
            }
        }
        ExprKind::Call {
            callee,
            args,
            named,
            bracket,
            ..
        } => {
            freshen_expr(callee, env, counter);
            for arg in args {
                freshen_expr(arg, env, counter);
            }
            for (_, value) in named {
                freshen_expr(value, env, counter);
            }
            if let Some(bracket) = bracket {
                freshen_expr(bracket, env, counter);
            }
        }
        ExprKind::Field { obj, .. } => freshen_expr(obj, env, counter),
        ExprKind::Index { obj, index, .. } => {
            freshen_expr(obj, env, counter);
            if let Some(index) = index {
                freshen_expr(index, env, counter);
            }
        }
        ExprKind::Unary { expr, .. } => freshen_expr(expr, env, counter),
        ExprKind::Binary { lhs, rhs, .. } => {
            freshen_expr(lhs, env, counter);
            freshen_expr(rhs, env, counter);
        }
        ExprKind::Try(inner) => freshen_expr(inner, env, counter),
        // A leaf, or template code.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Interp(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Void
        | ExprKind::Quote(_)
        | ExprKind::Hole { .. }
        | ExprKind::MacroCall { .. }
        | ExprKind::Set(_)
        | ExprKind::Comprehension { .. }
        | ExprKind::Compare { .. }
        | ExprKind::Range { .. }
        | ExprKind::OptChain { .. }
        | ExprKind::NullCoalesce { .. }
        | ExprKind::Closure { .. }
        | ExprKind::IfElse { .. }
        | ExprKind::Recover(..)
        | ExprKind::ElseGuard { .. } => {
            visit_exprs(e, &mut |x| {
                rename_use(x, env);
                true
            });
        }
    }
}

/// Rename a pattern's `$`-marked binder `Ident`s, recording each `(old, fresh)` once per arm —
/// two occurrences of one name (an or-pattern's alternatives) are one binder and share a fresh
/// name. Plain-spelled binders are left untouched by contract (see the module doc); variant
/// heads, literal patterns and wildcards bind nothing here.
fn freshen_pattern(p: &mut Pattern, map: &mut Env, counter: &mut u32) {
    for name in p.bare_names_mut() {
        if !name.contains('$') {
            continue;
        }
        let fresh = match lookup(map, name) {
            Some(fresh) => fresh,
            None => {
                let fresh = fresh_name(name, counter);
                map.push((name.clone(), fresh.clone()));
                fresh
            }
        };
        *name = fresh;
    }
}
