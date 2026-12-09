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
//! Scope handled here is exactly the scope the wire decoder can produce: `match` arm patterns.
//! Closure params, comprehension targets and `else:` error names cannot appear in a decoded
//! result today; when the decoder learns those kinds, this pass must learn their binders too
//! (their bodies are still walked transparently, so an OUTER freshened binder's references
//! inside them rename correctly). Fresh names are `{old}${n}`.

use crate::ast::{Chunk, Expr, ExprKind, Pattern};

/// Freshen every `$`-marked binder `e` introduces (plain-spelled binders keep their spelling by
/// contract). `counter` is shared across a whole `expand()` run so two sites of one macro (each
/// run in a fresh VM, where a Chezzi-side counter repeats) still splice distinct binder names.
pub fn freshen_binders(e: &mut Expr, counter: &mut u32) {
    let mut env: Vec<(String, String)> = Vec::new();
    freshen_expr(e, &mut env, counter);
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
        // Transparent constructors: recurse under the same env so outer binders still capture
        // correctly through them and nested matches freshen their own binders.
        ExprKind::List(items, _) | ExprKind::Tuple(items) | ExprKind::Set(items) => {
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
        ExprKind::OptChain { obj, call, .. } => {
            freshen_expr(obj, env, counter);
            if let Some(call) = call {
                for arg in &mut call.args {
                    freshen_expr(arg, env, counter);
                }
                for (_, value) in &mut call.named {
                    freshen_expr(value, env, counter);
                }
                if let Some(bracket) = &mut call.bracket {
                    freshen_expr(bracket, env, counter);
                }
            }
        }
        ExprKind::Unary { expr, .. } => freshen_expr(expr, env, counter),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::NullCoalesce { lhs, rhs, .. } => {
            freshen_expr(lhs, env, counter);
            freshen_expr(rhs, env, counter);
        }
        ExprKind::Compare { operands, .. } => {
            for operand in operands {
                freshen_expr(operand, env, counter);
            }
        }
        ExprKind::Range { start, end, .. } => {
            if let Some(start) = start {
                freshen_expr(start, env, counter);
            }
            if let Some(end) = end {
                freshen_expr(end, env, counter);
            }
        }
        ExprKind::Try(inner) => freshen_expr(inner, env, counter),
        ExprKind::IfElse { cond, then, els } => {
            freshen_expr(cond, env, counter);
            freshen_expr(then, env, counter);
            freshen_expr(els, env, counter);
        }
        ExprKind::Interp(chunks) => {
            for chunk in chunks {
                if let Chunk::Expr(expr, _, fields) = chunk {
                    freshen_expr(expr, env, counter);
                    for field in fields {
                        freshen_expr(field, env, counter);
                    }
                }
            }
        }
        ExprKind::Hole { expr, .. } => freshen_expr(expr, env, counter),
        ExprKind::MacroCall { args, .. } => {
            for arg in args {
                freshen_expr(arg, env, counter);
            }
        }
        ExprKind::Closure { body, .. } => freshen_expr(body, env, counter),
        ExprKind::Comprehension {
            key, elem, clauses, ..
        } => {
            if let Some(key) = key {
                freshen_expr(key, env, counter);
            }
            freshen_expr(elem, env, counter);
            for clause in clauses {
                freshen_expr(&mut clause.iter, env, counter);
                for guard in &mut clause.guards {
                    freshen_expr(guard, env, counter);
                }
            }
        }
        // Leaves carry no reference to rename. A nested quote is data, not code in this scope.
        // `recover:`/`else` guard bodies are statement blocks the wire decoder cannot produce.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Pass
        | ExprKind::Quote(_)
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
