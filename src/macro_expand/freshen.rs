//! Splice hygiene for macro results (productionization item 5): `gensym`-marked binders stay
//! unique per call site after splicing.
//!
//! The hygiene contract is by NAME SPELLING, decided when a macro author builds a binder: a
//! binder named with `std.meta.gensym` (`prefix$n`, unspellable in Chezzi source because `$`
//! starts a hole) can never capture a call-site name, and a plain-spelled binder can. Renaming
//! plain binders at splice cannot change that: a hole's reference with the same spelling is
//! indistinguishable from the macro's own reference in the decoded tree, so α-renaming renames
//! both and capture survives (the pre-revision probe printed `2` either way). Plain binders
//! therefore keep capture-by-spelling semantics, by contract.
//!
//! What splice freshening DOES guarantee is that `$`-marked names stay unique across a whole
//! compilation. The batch runner gives each call site a fresh VM, so the Chezzi-side gensym
//! counter restarts at 1 per site and two sites mint the same `value$1`; freshening each
//! decoded result from a counter shared over the whole `expand()` run makes every site's
//! binders distinct, including nested-collision shapes (two binders that minted one spelling)
//! once macro-in-hole expansions exist. Only the reference in a binder's own scope follows.
//!
//! Scope handled here is exactly what the wire decoder can produce: literals, name/list/map/call/
//! field/index/operator/`try` nodes, `match` expressions (whose arm patterns are the only binders
//! inside a decoded expression) and a generated body's statement list (`Let`, `Ret`, `Plain` — see
//! `Wire::block`). This walk is not `ast::visit`'s: it carries a scope `env`, which that flat
//! visitor cannot, so the kinds it enters are the producible ones and no others — a kind with no
//! wire tag (a closure, a comprehension, an `else:` guard) is NOT entered, and adding one to the
//! wire format means teaching its scope here in the same change. A binder the pass does not know
//! would keep a repeatable spelling, which is the failure this pass exists to prevent. Fresh names
//! are `{old}${n}`.

use crate::ast::{Expr, ExprKind, Pattern, Stmt, StmtKind};

/// Freshen every `$`-marked binder `e` introduces (plain-spelled binders keep their spelling by
/// contract). `counter` is shared across a whole `expand()` run so two sites of one macro (each
/// run in a fresh VM, where a Chezzi-side counter repeats) still splice distinct binder names.
pub fn freshen_binders(e: &mut Expr, counter: &mut u32) {
    let mut env: Vec<(String, String)> = Vec::new();
    freshen_expr(e, &mut env, counter);
}

/// Freshen a generated body's statement list. Statements are walked in order, so a `$`-marked
/// `let` binder is visible (and renamed) in the statements after it. Only `Let`, `Ret` and `Plain`
/// can reach here (`Wire::block`); any other statement kind binds nothing and is left untouched.
pub fn freshen_statements(stmts: &mut [Stmt], counter: &mut u32) {
    let mut env: Env = Vec::new();
    for stmt in stmts {
        freshen_stmt(stmt, &mut env, counter);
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
        // The decoder never produces these in a block (`Wire::stmt`); they bind nothing here.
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
        | StmtKind::Pass
        | StmtKind::Import(_)
        | StmtKind::Extern { .. }
        | StmtKind::Native(_)
        | StmtKind::NativeStruct { .. }
        | StmtKind::NativeEnum { .. }
        | StmtKind::NativeType { .. }
        | StmtKind::Assert { .. } => {}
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
        ExprKind::Ident(name) => {
            if let Some(fresh) = lookup(env, name) {
                *name = fresh;
            }
        }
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
            // The decoder builds every call with `named` and `bracket` empty. Walking them costs
            // nothing and means a decoder that starts filling them cannot leave a value unrenamed.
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
        // No wire tag, so a decoded result cannot hold one: leaves carry nothing to rename, and
        // the structured kinds (a closure, a comprehension, an `if` expression, `recover:`, an
        // `else:` guard, a nested quote, a hole, a macro call) are refused by quote lowering and
        // have no wire form, so their bodies are not entered. A kind that gains a tag is a new
        // arm above, with its binders' scope.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Interp(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Pass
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
        | ExprKind::ElseGuard { .. } => {}
    }
}

/// Rename a pattern's `$`-marked binder `Ident`s, recording each `(old, fresh)` once per arm —
/// two occurrences of one name (an or-pattern's alternatives) are one binder and share a fresh
/// name. Plain-spelled binders are left untouched by contract (see the module doc); variant
/// heads, literal patterns and wildcards bind nothing here.
fn freshen_pattern(p: &mut Pattern, map: &mut Env, counter: &mut u32) {
    match p {
        Pattern::Ident(name, ..) if !name.contains('$') => {}
        Pattern::Ident(name, ..) => {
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
        Pattern::Variant { bindings, .. } => {
            for binding in bindings {
                freshen_pattern(binding, map, counter);
            }
        }
        Pattern::Tuple(patterns) | Pattern::Or(patterns) => {
            for pattern in patterns {
                freshen_pattern(pattern, map, counter);
            }
        }
        Pattern::Carrier { inner, .. } => freshen_pattern(inner, map, counter),
        Pattern::Literal(_) | Pattern::Range { .. } | Pattern::Wildcard => {}
    }
}
