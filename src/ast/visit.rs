//! AST: the expression-order traversal the `@macro` expander and its reachability scan walk (M3).
//!
//! [`visit_exprs_in_block`] visits every expression a statement list contains — nested fn, struct,
//! enum and protocol bodies, closures, match arms, comprehensions and `wait:` arms included — in
//! source order. `f` returns `false` to stop the whole walk, which is how the expander finds and
//! replaces ONE `MacroCall` at a time.
//!
//! A `@quote:` body is DATA (a captured fragment) and is skipped by [`visit_exprs_in_block`]; use
//! [`visit_exprs_in_block_all`] to enter it too. That variant exists for the macro runner's
//! REACHABILITY scan: a `$(…)` hole inside a quote IS macro code (evaluated when the macro runs), and
//! a quoted identifier may still name a module-level binding the runner must keep. Expansion itself
//! never enters a quote — its contents are not expanded.

use super::*;

type Visit<'a> = dyn FnMut(&mut Expr) -> bool + 'a;

/// Visit every expression of `stmts` in source order, skipping `@quote:` bodies.
/// Returns `false` when `f` stopped the walk.
pub fn visit_exprs_in_block(stmts: &mut [Stmt], f: &mut Visit<'_>) -> bool {
    visit_block(stmts, f, false)
}

/// Like [`visit_exprs_in_block`], but also enters `@quote:` bodies and `$(…)` holes.
pub fn visit_exprs_in_block_all(stmts: &mut [Stmt], f: &mut Visit<'_>) -> bool {
    visit_block(stmts, f, true)
}

/// Visit `e`, then its children, skipping `@quote:` bodies. `f` returning `false` stops the walk.
pub fn visit_exprs(e: &mut Expr, f: &mut Visit<'_>) -> bool {
    visit_expr(e, f, false)
}

/// Like [`visit_exprs`], but also enters `@quote:` bodies and `$(…)` holes.
pub fn visit_expr_all(e: &mut Expr, f: &mut Visit<'_>) -> bool {
    visit_expr(e, f, true)
}

fn visit_block(stmts: &mut [Stmt], f: &mut Visit<'_>, quotes: bool) -> bool {
    for s in stmts {
        if !visit_stmt(s, f, quotes) {
            return false;
        }
    }
    true
}

fn visit_block_ref(stmts: &mut Block, f: &mut Visit<'_>, quotes: bool) -> bool {
    visit_block(stmts, f, quotes)
}

fn visit_stmt(stmt: &mut Stmt, f: &mut Visit<'_>, quotes: bool) -> bool {
    match &mut stmt.kind {
        StmtKind::Let { value, .. } => visit_expr(value, f, quotes),
        StmtKind::Assign { target, value, .. } => {
            visit_expr(target, f, quotes) && visit_expr(value, f, quotes)
        }
        StmtKind::Fn(decl) => visit_fn(decl, f, quotes),
        StmtKind::Struct {
            fields, methods, ..
        } => {
            for field in fields.iter_mut() {
                if let Some(d) = &mut field.default
                    && !visit_expr(d, f, quotes)
                {
                    return false;
                }
            }
            methods.iter_mut().all(|m| visit_fn(m, f, quotes))
        }
        StmtKind::Enum { methods, .. } => methods.iter_mut().all(|m| visit_fn(m, f, quotes)),
        StmtKind::Protocol { methods, .. } => {
            for m in methods.iter_mut() {
                if let Some(body) = &mut m.body
                    && !visit_block_ref(body, f, quotes)
                {
                    return false;
                }
            }
            true
        }
        StmtKind::If {
            branches,
            else_block,
        } => {
            for (cond, body) in branches.iter_mut() {
                if !visit_expr(cond, f, quotes) || !visit_block_ref(body, f, quotes) {
                    return false;
                }
            }
            match else_block {
                Some(b) => visit_block_ref(b, f, quotes),
                None => true,
            }
        }
        StmtKind::For { iter, body, .. } => {
            visit_expr(iter, f, quotes) && visit_block_ref(body, f, quotes)
        }
        StmtKind::While { cond, body } => {
            visit_expr(cond, f, quotes) && visit_block_ref(body, f, quotes)
        }
        StmtKind::Match { scrutinee, arms } => {
            if !visit_expr(scrutinee, f, quotes) {
                return false;
            }
            for arm in arms.iter_mut() {
                if let Some(g) = &mut arm.guard
                    && !visit_expr(g, f, quotes)
                {
                    return false;
                }
                if !visit_block_ref(&mut arm.body, f, quotes) {
                    return false;
                }
            }
            true
        }
        StmtKind::Return(Some(e)) | StmtKind::Yield(e) | StmtKind::Expr(e) => {
            visit_expr(e, f, quotes)
        }
        StmtKind::Defer(target) => match target {
            DeferTarget::Call(e) => visit_expr(e, f, quotes),
            DeferTarget::Block(b) => visit_block_ref(b, f, quotes),
        },
        StmtKind::Spawn(target) => match target {
            SpawnTarget::Call(e) => visit_expr(e, f, quotes),
            SpawnTarget::Block(b) => visit_block_ref(b, f, quotes),
        },
        StmtKind::Parallel { body } => visit_block_ref(body, f, quotes),
        StmtKind::Wait { arms, else_block } => {
            for arm in arms.iter_mut() {
                if let Some(g) = &mut arm.guard
                    && !visit_expr(g, f, quotes)
                {
                    return false;
                }
                let ok = match &mut arm.kind {
                    WaitArmKind::Recv { chan, .. } => visit_expr(chan, f, quotes),
                    WaitArmKind::Send { chan, value } => {
                        visit_expr(chan, f, quotes) && visit_expr(value, f, quotes)
                    }
                };
                if !ok || !visit_block_ref(&mut arm.body, f, quotes) {
                    return false;
                }
            }
            match else_block {
                Some(b) => visit_block_ref(b, f, quotes),
                None => true,
            }
        }
        StmtKind::Assert { cond, msg } => {
            visit_expr(cond, f, quotes)
                && match msg {
                    Some(m) => visit_expr(m, f, quotes),
                    None => true,
                }
        }
        StmtKind::NativeStruct { bodied_methods, .. }
        | StmtKind::NativeEnum { bodied_methods, .. } => {
            bodied_methods.iter_mut().all(|m| visit_fn(m, f, quotes))
        }
        // No expression children.
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Pass
        | StmtKind::Import(_)
        | StmtKind::Extern { .. }
        | StmtKind::Native(_)
        | StmtKind::NativeType { .. }
        | StmtKind::TypeAlias { .. } => true,
    }
}

fn visit_fn(decl: &mut FnDecl, f: &mut Visit<'_>, quotes: bool) -> bool {
    for p in decl.params.iter_mut() {
        if let Some(d) = &mut p.default
            && !visit_expr(d, f, quotes)
        {
            return false;
        }
    }
    visit_block_ref(&mut decl.body, f, quotes)
}

fn visit_expr(e: &mut Expr, f: &mut Visit<'_>, quotes: bool) -> bool {
    if !f(e) {
        return false;
    }
    let go = |x: &mut Expr, f: &mut Visit<'_>| visit_expr(x, f, quotes);
    match &mut e.kind {
        // Leaves. A quote body/hole is entered only when `quotes` is set.
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Pass
        | ExprKind::Ident(_) => true,
        ExprKind::Quote(q) => {
            if quotes {
                visit_block_ref(&mut q.body, f, quotes)
            } else {
                true
            }
        }
        ExprKind::Hole { expr, .. } => {
            if quotes {
                go(expr, f)
            } else {
                true
            }
        }
        ExprKind::Interp(chunks) => {
            for c in chunks.iter_mut() {
                if let Chunk::Expr(x, _, fields) = c {
                    if !go(x, f) {
                        return false;
                    }
                    for field in fields.iter_mut() {
                        if !go(field, f) {
                            return false;
                        }
                    }
                }
            }
            true
        }
        ExprKind::MacroCall { args, .. } => args.iter_mut().all(|a| go(a, f)),
        ExprKind::List(xs, _) | ExprKind::Tuple(xs) | ExprKind::Set(xs) => {
            xs.iter_mut().all(|x| go(x, f))
        }
        ExprKind::Map(pairs) => pairs.iter_mut().all(|(k, v)| go(k, f) && go(v, f)),
        ExprKind::Comprehension {
            key, elem, clauses, ..
        } => {
            for clause in clauses.iter_mut() {
                if !go(&mut clause.iter, f) {
                    return false;
                }
                for g in clause.guards.iter_mut() {
                    if !go(g, f) {
                        return false;
                    }
                }
            }
            match key {
                Some(k) => go(k, f) && go(elem, f),
                None => go(elem, f),
            }
        }
        ExprKind::Unary { expr, .. } => go(expr, f),
        ExprKind::Binary { lhs, rhs, .. } => go(lhs, f) && go(rhs, f),
        ExprKind::Compare { operands, .. } => operands.iter_mut().all(|o| go(o, f)),
        ExprKind::Range { start, end, .. } => {
            let ok_start = match start {
                Some(s) => go(s, f),
                None => true,
            };
            ok_start
                && match end {
                    Some(e) => go(e, f),
                    None => true,
                }
        }
        ExprKind::Call {
            callee,
            args,
            named,
            bracket,
            ..
        } => {
            if !go(callee, f) || !args.iter_mut().all(|a| go(a, f)) {
                return false;
            }
            if let Some(b) = bracket
                && !go(b, f)
            {
                return false;
            }
            named.iter_mut().all(|(_, v)| go(v, f))
        }
        ExprKind::Field { obj, .. } => go(obj, f),
        ExprKind::Index { obj, index, .. } => {
            if !go(obj, f) {
                return false;
            }
            match index {
                Some(ix) => go(ix, f),
                None => true,
            }
        }
        ExprKind::Try(inner) => go(inner, f),
        ExprKind::OptChain { obj, call, .. } => {
            if !go(obj, f) {
                return false;
            }
            match call {
                Some(c) => {
                    if !c.args.iter_mut().all(|a| go(a, f)) {
                        return false;
                    }
                    if let Some(b) = c.bracket.as_mut()
                        && !go(b, f)
                    {
                        return false;
                    }
                    c.named.iter_mut().all(|(_, v)| go(v, f))
                }
                None => true,
            }
        }
        ExprKind::NullCoalesce { lhs, rhs, .. } => go(lhs, f) && go(rhs, f),
        ExprKind::Closure { params, body, .. } => {
            for p in params.iter_mut() {
                if let Some(d) = &mut p.default
                    && !go(d, f)
                {
                    return false;
                }
            }
            match body {
                ClosureBody::Expr(body) => go(body, f),
                ClosureBody::Block(block) => visit_block_ref(block, f, quotes),
            }
        }
        ExprKind::Match { scrutinee, arms } => {
            if !go(scrutinee, f) {
                return false;
            }
            for arm in arms.iter_mut() {
                if let Some(g) = &mut arm.guard
                    && !go(g, f)
                {
                    return false;
                }
                if !go(&mut arm.body, f) {
                    return false;
                }
            }
            true
        }
        ExprKind::IfElse { cond, then, els } => go(cond, f) && go(then, f) && go(els, f),
        ExprKind::Recover(body, _) => visit_block_ref(body, f, quotes),
        ExprKind::ElseGuard { value, body, .. } => go(value, f) && visit_block_ref(body, f, quotes),
    }
}
