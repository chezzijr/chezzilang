//! AST: the expression-order traversal the `@macro` expander walks (plan M3).
//!
//! [`visit_exprs_in_block`] visits every expression a statement list contains — nested fn, struct,
//! enum and protocol bodies, closures, match arms, comprehensions and `wait:` arms included — in
//! source order. `f` returns `false` to stop the whole walk, which is how the expander finds and
//! replaces ONE `MacroCall` at a time.
//!
//! Two expression kinds are DATA, not code, and are not descended into:
//! - `@quote:` bodies (a quoted fragment is captured, not executed);
//! - `$(…)` holes (they exist only inside a quote).
//!
//! A `MacroCall`'s arguments ARE visited (they are ordinary expressions that the capture lowers).

use super::*;

/// Visit every expression of `stmts` in source order. Returns `false` when `f` stopped the walk.
pub fn visit_exprs_in_block(stmts: &mut [Stmt], f: &mut dyn FnMut(&mut Expr) -> bool) -> bool {
    for s in stmts {
        if !visit_exprs_in_stmt(s, f) {
            return false;
        }
    }
    true
}

fn visit_exprs_in_block_ref(stmts: &mut Block, f: &mut dyn FnMut(&mut Expr) -> bool) -> bool {
    visit_exprs_in_block(stmts, f)
}

fn visit_exprs_in_stmt(stmt: &mut Stmt, f: &mut dyn FnMut(&mut Expr) -> bool) -> bool {
    match &mut stmt.kind {
        StmtKind::Let { value, .. } => visit_exprs(value, f),
        StmtKind::Assign { target, value, .. } => visit_exprs(target, f) && visit_exprs(value, f),
        StmtKind::Fn(decl) => visit_fn(decl, f),
        StmtKind::Struct {
            fields, methods, ..
        } => {
            for field in fields.iter_mut() {
                if let Some(d) = &mut field.default
                    && !visit_exprs(d, f)
                {
                    return false;
                }
            }
            methods.iter_mut().all(|m| visit_fn(m, f))
        }
        StmtKind::Enum { methods, .. } => methods.iter_mut().all(|m| visit_fn(m, f)),
        StmtKind::Protocol { methods, .. } => {
            for m in methods.iter_mut() {
                if let Some(body) = &mut m.body
                    && !visit_exprs_in_block_ref(body, f)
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
                if !visit_exprs(cond, f) || !visit_exprs_in_block_ref(body, f) {
                    return false;
                }
            }
            match else_block {
                Some(b) => visit_exprs_in_block_ref(b, f),
                None => true,
            }
        }
        StmtKind::For { iter, body, .. } => {
            visit_exprs(iter, f) && visit_exprs_in_block_ref(body, f)
        }
        StmtKind::While { cond, body } => visit_exprs(cond, f) && visit_exprs_in_block_ref(body, f),
        StmtKind::Match { scrutinee, arms } => {
            if !visit_exprs(scrutinee, f) {
                return false;
            }
            for arm in arms.iter_mut() {
                if let Some(g) = &mut arm.guard
                    && !visit_exprs(g, f)
                {
                    return false;
                }
                if !visit_exprs_in_block_ref(&mut arm.body, f) {
                    return false;
                }
            }
            true
        }
        StmtKind::Return(Some(e)) | StmtKind::Yield(e) | StmtKind::Expr(e) => visit_exprs(e, f),
        StmtKind::Defer(target) => match target {
            DeferTarget::Call(e) => visit_exprs(e, f),
            DeferTarget::Block(b) => visit_exprs_in_block_ref(b, f),
        },
        StmtKind::Spawn(target) => match target {
            SpawnTarget::Call(e) => visit_exprs(e, f),
            SpawnTarget::Block(b) => visit_exprs_in_block_ref(b, f),
        },
        StmtKind::Parallel { body } => visit_exprs_in_block_ref(body, f),
        StmtKind::Wait { arms, else_block } => {
            for arm in arms.iter_mut() {
                if let Some(g) = &mut arm.guard
                    && !visit_exprs(g, f)
                {
                    return false;
                }
                let ok = match &mut arm.kind {
                    WaitArmKind::Recv { chan, .. } => visit_exprs(chan, f),
                    WaitArmKind::Send { chan, value } => {
                        visit_exprs(chan, f) && visit_exprs(value, f)
                    }
                };
                if !ok || !visit_exprs_in_block_ref(&mut arm.body, f) {
                    return false;
                }
            }
            match else_block {
                Some(b) => visit_exprs_in_block_ref(b, f),
                None => true,
            }
        }
        StmtKind::Assert { cond, msg } => {
            visit_exprs(cond, f)
                && match msg {
                    Some(m) => visit_exprs(m, f),
                    None => true,
                }
        }
        StmtKind::NativeStruct { bodied_methods, .. } => {
            bodied_methods.iter_mut().all(|m| visit_fn(m, f))
        }
        // No expression children.
        StmtKind::Return(None)
        | StmtKind::Break
        | StmtKind::Continue
        | StmtKind::Pass
        | StmtKind::Import(_)
        | StmtKind::Extern { .. }
        | StmtKind::Native(_)
        | StmtKind::NativeEnum { .. }
        | StmtKind::NativeType { .. }
        | StmtKind::TypeAlias { .. } => true,
    }
}

fn visit_fn(decl: &mut FnDecl, f: &mut dyn FnMut(&mut Expr) -> bool) -> bool {
    for p in decl.params.iter_mut() {
        if let Some(d) = &mut p.default
            && !visit_exprs(d, f)
        {
            return false;
        }
    }
    visit_exprs_in_block_ref(&mut decl.body, f)
}

/// Visit `e`, then its children. `f` returning `false` stops the walk immediately.
pub fn visit_exprs(e: &mut Expr, f: &mut dyn FnMut(&mut Expr) -> bool) -> bool {
    if !f(e) {
        return false;
    }
    let go = |x: &mut Expr, f: &mut dyn FnMut(&mut Expr) -> bool| visit_exprs(x, f);
    match &mut e.kind {
        // Leaves and DATA (a quote body is captured, not walked; a hole lives only in a quote).
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bytes(_)
        | ExprKind::RawStr(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Pass
        | ExprKind::Ident(_)
        | ExprKind::Quote(_)
        | ExprKind::Hole { .. } => true,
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
            go(body, f)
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
        ExprKind::Recover(body, _) => visit_exprs_in_block_ref(body, f),
        ExprKind::ElseGuard { value, body, .. } => {
            go(value, f) && visit_exprs_in_block_ref(body, f)
        }
    }
}
