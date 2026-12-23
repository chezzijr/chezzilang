//! The splice side of quoted code: [`Fresh`] keeps two splices apart, and [`fill`] turns a template
//! that `desugar/quote.rs` kept, plus what its `$` holes evaluated to, into code.
//!
//! An argument of a macro call in that code is quoted again when the call runs, so each hole in it has
//! to stay a hole. [`fill`] therefore keeps every hole and puts a quote of the value in it, and
//! [`flatten`] puts the values in their places everywhere but in such arguments.

use super::*;
use crate::ast::{Block, Quote, Visitor, codec, walk_block};
use crate::desugar::Template;

/// What makes the parts of two macro results distinct. One value serves a whole `expand()` run, so
/// it is deterministic per compilation.
#[derive(Default)]
pub(crate) struct Fresh {
    /// The number of the next renamed binder (`freshen.rs`).
    pub(super) names: u32,
    /// How many nodes at each source position the program has so far. The checker's side tables key
    /// on spans, so each needs its own ([`Span::in_copy`]).
    copies: HashMap<Span, u32>,
}

impl Fresh {
    /// Count the code in `stmts` that a macro result can be a copy of and that is compiled where it
    /// is written: quotes and field defaults.
    pub(super) fn count_written(&mut self, stmts: &mut [Stmt]) {
        for stmt in stmts.iter_mut() {
            if let StmtKind::Struct { fields, .. } = &mut stmt.kind {
                for default in fields.iter_mut().filter_map(|f| f.default.as_mut()) {
                    visit_exprs(default, &mut |e| {
                        self.copy_number(e.span);
                        true
                    });
                }
            }
        }
        visit_exprs_in_block(stmts, &mut |e| {
            if let ExprKind::Quote(q) = &mut e.kind {
                visit_exprs_in_block_all(&mut q.body, &mut |x| {
                    self.copy_number(x.span);
                    true
                });
            }
            true
        });
    }

    /// The number of the next copy of the node at `span`.
    fn copy_number(&mut self, span: Span) -> u32 {
        let next = self.copies.entry(span.in_copy(0)).or_insert(0);
        *next += 1;
        *next - 1
    }

    /// `span` for one more node at that position.
    pub(super) fn place(&mut self, span: Span) -> Span {
        span.in_copy(self.copy_number(span))
    }
}

/// What a `$` hole holds: an expression, or the statements of a `Block`.
#[derive(Clone)]
pub(super) enum HoleValue {
    Expr(Expr),
    Block(Block),
}

/// A copy of `template` with a quote of each of `values` in its holes: a quote of one statement, an
/// expression as an expression statement.
pub(super) fn fill(
    template: &Template,
    values: Vec<HoleValue>,
    fresh: &mut Fresh,
) -> Result<Quote, String> {
    let copy = fresh.copy_number(template.0.span);
    let mut code = codec::copy_of(&template.0, Some(copy));
    let mut filler = Filler {
        used: vec![false; values.len()],
        values,
        error: None,
    };
    walk_block(&mut code.body, &mut filler);
    match filler.error {
        Some(message) => Err(message),
        None => Ok(code),
    }
}

/// `stmts` as one expression: the compiler's quote of them.
fn captured(stmts: Block, span: Span) -> Expr {
    let quote = Quote {
        body: stmts,
        span,
        source: None,
        written: false,
    };
    Expr::new(ExprKind::Quote(Box::new(quote)), span)
}

pub(super) fn captured_expr(e: Expr) -> Expr {
    let span = e.span;
    let kind = StmtKind::Expr(e);
    captured(vec![Stmt { kind, span }], span)
}

struct Filler {
    values: Vec<HoleValue>,
    /// The values already placed: the parser can read one bracket twice, and both readings hold the
    /// hole.
    used: Vec<bool>,
    error: Option<String>,
}

/// The value number of a hole: `desugar/quote.rs` left it as the hole's expression.
fn hole_number(e: &Expr) -> Option<(usize, bool)> {
    if let ExprKind::Hole { expr, spread } = &e.kind
        && let ExprKind::Int(k) = &expr.kind
    {
        Some((*k as usize, *spread))
    } else {
        None
    }
}

impl Filler {
    fn take(&mut self, k: usize) -> Option<HoleValue> {
        let Some(value) = self.values.get(k) else {
            self.error = Some("a macro changed the `holes` of a `std.meta.Code`".to_string());
            return None;
        };
        let value = value.clone();
        Some(match std::mem::replace(&mut self.used[k], true) {
            false => value,
            true => match value {
                HoleValue::Expr(e) => HoleValue::Expr(codec::copy_of(&e, None)),
                HoleValue::Block(stmts) => HoleValue::Block(codec::copy_of(&stmts, None)),
            },
        })
    }

    /// The quote that stands in the hole `k`; a list of them in a `$(xs...)`.
    fn capture(&mut self, k: usize, spread: bool, span: Span) -> Option<Expr> {
        match (self.take(k)?, spread) {
            (HoleValue::Expr(e), false) => return Some(captured_expr(e)),
            (HoleValue::Block(_), false) => self.error = Some(NESTED_BLOCK.to_string()),
            (
                HoleValue::Expr(Expr {
                    kind: ExprKind::List(xs, _),
                    ..
                }),
                true,
            ) => {
                let xs = xs.into_iter().map(captured_expr).collect();
                return Some(Expr::new(ExprKind::List(xs, None), span));
            }
            (HoleValue::Expr(_) | HoleValue::Block(_), true) => {
                self.error = Some("a `$(xs...)` hole needs a list".to_string());
            }
        }
        None
    }
}

impl Visitor for Filler {
    fn expr(&mut self, e: &mut Expr) -> bool {
        if let Some((k, spread)) = hole_number(e)
            && let Some(value) = self.capture(k, spread, e.span)
        {
            e.kind = ExprKind::Hole {
                expr: Box::new(value),
                spread,
            };
        }
        self.error.is_none()
    }

    /// A hole that is a whole statement can hold a `Block`.
    fn block(&mut self, stmts: &mut Block) {
        for stmt in stmts {
            if let StmtKind::Expr(e) = &mut stmt.kind
                && let Some((k, false)) = hole_number(e)
                && let Some(HoleValue::Block(_)) = self.values.get(k)
                && let Some(HoleValue::Block(inner)) = self.take(k)
            {
                let (expr, spread) = (Box::new(captured(inner, e.span)), false);
                e.kind = ExprKind::Hole { expr, spread };
            }
        }
    }
}

/// Put what each captured hole and quote in `stmts` holds in its place, but not in the arguments of a
/// macro call.
pub(super) fn flatten(stmts: &mut Block) {
    struct Flatten;
    /// Take out the statements that `e` holds, when it is captured code.
    fn open(e: &mut Expr) -> Option<Block> {
        if let ExprKind::Hole { expr, .. } = &mut e.kind {
            open(expr)
        } else if let ExprKind::Quote(q) = &mut e.kind
            && !q.written
        {
            Some(std::mem::take(&mut q.body))
        } else {
            None
        }
    }
    /// Put the elements of each `$(xs...)` in its place in `items`.
    fn spread(items: &mut Vec<Expr>) {
        for mut item in std::mem::take(items) {
            if let ExprKind::Hole { expr, spread: true } = &mut item.kind
                && expr.is_captured()
                && let ExprKind::List(xs, _) = &mut expr.kind
            {
                items.append(xs);
            } else {
                items.push(item);
            }
        }
    }
    impl Visitor for Flatten {
        fn expr(&mut self, e: &mut Expr) -> bool {
            while let Some(mut body) = open(e) {
                let Some(StmtKind::Expr(inner)) = body.pop().map(|s| s.kind) else {
                    unreachable!("`Filler` and the decoder put no statement in an expression")
                };
                *e = inner;
            }
            if let ExprKind::List(xs, _) | ExprKind::Tuple(xs) | ExprKind::Set(xs) = &mut e.kind {
                spread(xs);
            } else if let ExprKind::Call { args, .. } = &mut e.kind {
                spread(args);
            } else if let ExprKind::OptChain { call: Some(c), .. } = &mut e.kind {
                spread(&mut c.args);
            }
            true
        }
        fn block(&mut self, stmts: &mut Block) {
            for mut stmt in std::mem::take(stmts) {
                if let StmtKind::Expr(e) = &mut stmt.kind
                    && let Some(mut inner) = open(e)
                {
                    self.block(&mut inner);
                    stmts.append(&mut inner);
                } else {
                    stmts.push(stmt);
                }
            }
        }
        fn macro_args(&self) -> bool {
            false
        }
    }
    walk_block(stmts, &mut Flatten);
}
