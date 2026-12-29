//! Compiler: `assert`. THE one answer to what a failed `assert` shows ([`Cond`], [`Leaf`]): the
//! condition is `and`, `or` and `not` over leaves, and a leaf is text around values. The VM renders
//! the [`AssertText`] built here.
//!
//! The passing path does no work for the text but one store for each value that is not there to be
//! read again: the failing path alone pushes the values, by [`Value`].

use super::*;
use crate::ast::{SourceText, UnaryOp, type_source};
use crate::base::op::{AssertPart, AssertText, cut_shown};
use crate::checker::Resolution;

/// What stands in a text for code that has no source text, beside parts that show something.
const NO_TEXT: &str = "…";

/// A condition, with what shows how it failed.
enum Cond<'a> {
    Leaf(Leaf<'a>),
    Not(Box<Cond<'a>>),
    /// `a and b and …` (`stop` is false) or `a or b or …` (true): the first side that is `stop`
    /// decides.
    Logic {
        stop: bool,
        sides: Vec<Cond<'a>>,
        /// Set when a failed `assert` means that the value is `stop`, so that one side decided and is
        /// shown alone: the slot that then holds its number.
        decided: Option<usize>,
    },
}

struct Leaf<'a> {
    expr: &'a Expr,
    pieces: Vec<Piece<'a>>,
    /// Two operands and an operator, which need parentheses after `not`.
    is_binary: bool,
}

enum Piece<'a> {
    Text(String),
    Value(Value<'a>),
}

/// Where the failing path gets a value.
#[derive(Clone, Copy)]
enum Value<'a> {
    /// A literal, or a local that no closure captures: evaluated again. No assignment can come
    /// between, because an expression holds no statement of its own frame.
    Again(&'a Expr),
    /// The slot that keeps the value of the node ([`FnComp::kept`]).
    Kept(&'a Expr, usize),
    Slot(usize),
}

/// A jump out of a condition, and the slots to set on its way ([`Cond::Logic`]'s `decided`).
struct Edge {
    at: usize,
    sets: Vec<(usize, i64)>,
}

impl Compiler {
    pub(super) fn compile_assert<'a>(
        &mut self,
        fc: &mut FnComp,
        cond: &'a Expr,
        msg: Option<&Expr>,
        source: Option<&'a SourceText>,
        span: Span,
    ) -> Result<(), CompileError> {
        fc.begin_scope();
        let mut shape = self.assert_cond(fc, cond, false, source);
        // The whole text belongs to the condition, whatever node a macro put in its place.
        if let Cond::Leaf(leaf) = &mut shape
            && leaf.pieces.is_empty()
            && let Some(source) = source
        {
            let whole = (0, source.text.chars().count() as u32);
            leaf.pieces
                .extend(shown_text(source, whole).map(Piece::Text));
        }
        let fails = self.compile_cond(fc, &shape, false, span)?;
        let to_end = fc.emit_jump(Op::Jump(0), span);
        land(fc, fails, span);

        let mut text = Text {
            source,
            parts: Vec::new(),
            values: Vec::new(),
        };
        if let Cond::Leaf(leaf) = &shape {
            let cut = !matches!(&cond.kind, ExprKind::Binary { op, .. } if is_comparison(*op));
            text.leaf(fc, leaf, cut, "");
        } else {
            text.cond(fc, &shape, false, true);
        }
        // A slot of a part that did not run holds an older value, or none: no part of the text that
        // is shown reads it.
        for value in &text.values {
            match value {
                Value::Again(e) => self.compile_expr(fc, e)?,
                Value::Kept(e, slot) => fc.emit_hidden_get(*slot, e.span),
                Value::Slot(slot) => fc.emit_hidden_get(*slot, span),
            }
        }
        // Lazy: a passing `assert` never evaluates its message.
        if let Some(m) = msg {
            self.compile_expr(fc, m)?;
        }
        let op = Op::Assert {
            has_msg: msg.is_some(),
            text: self.program.assert_texts.len() as u32,
        };
        self.program.assert_texts.push(AssertText {
            values: text.values.len(),
            parts: text.parts.into_boxed_slice(),
        });
        fc.emit(op, span);
        fc.patch_jump(to_end);
        forget(fc, &shape);
        fc.end_scope();
        Ok(())
    }

    /// The shape of `e`, whose value is `fails` when the `assert` fails.
    fn assert_cond<'a>(
        &self,
        fc: &mut FnComp,
        e: &'a Expr,
        fails: bool,
        source: Option<&SourceText>,
    ) -> Cond<'a> {
        if let ExprKind::Unary {
            op: UnaryOp::Not,
            expr,
        } = &e.kind
        {
            Cond::Not(Box::new(self.assert_cond(fc, expr, !fails, source)))
        } else if let ExprKind::Binary {
            op: op @ (BinaryOp::And | BinaryOp::Or),
            ..
        } = &e.kind
        {
            let stop = *op == BinaryOp::Or;
            // A chain is one level, whatever its length: the parser lets one be thousands long.
            let mut sides = Vec::new();
            let mut rest = vec![e];
            while let Some(side) = rest.pop() {
                if let ExprKind::Binary { op: o, lhs, rhs } = &side.kind
                    && o == op
                {
                    rest.extend([&**rhs, &**lhs]);
                } else {
                    sides.push(self.assert_cond(fc, side, fails, source));
                }
            }
            Cond::Logic {
                stop,
                sides,
                decided: (stop == fails).then(|| fc.add_hidden()),
            }
        } else if let ExprKind::Binary { op, lhs, rhs } = &e.kind
            && (is_comparison(*op) || *op == BinaryOp::In)
        {
            Cond::Leaf(Leaf {
                expr: e,
                pieces: vec![
                    self.assert_value(fc, lhs),
                    Piece::Text(format!(" {} ", crate::desugar::binary_text(*op))),
                    self.assert_value(fc, rhs),
                ],
                is_binary: true,
            })
        } else {
            let pieces = if let ExprKind::Call { .. } = &e.kind {
                self.assert_call(fc, e, source)
            } else {
                node_text(source, e).map(|t| vec![Piece::Text(t)])
            };
            Cond::Leaf(Leaf {
                expr: e,
                pieces: pieces.unwrap_or_default(),
                is_binary: false,
            })
        }
    }

    /// The call `e` with the values of its receiver and its arguments. `None` when a part has no
    /// source text.
    fn assert_call<'a>(
        &self,
        fc: &mut FnComp,
        e: &'a Expr,
        source: Option<&SourceText>,
    ) -> Option<Vec<Piece<'a>>> {
        let ExprKind::Call {
            callee,
            args,
            named,
            type_args,
            bracket,
        } = &e.kind
        else {
            return None;
        };
        let mut pieces = if let ExprKind::Field { obj, name, .. } = &callee.kind
            && !crate::ast::is_tuple_index(name)
            && matches!(self.resolution(callee), Ok(Resolution::Member))
        {
            vec![self.assert_value(fc, obj), Piece::Text(format!(".{name}"))]
        } else {
            vec![Piece::Text(node_text(source, callee)?)]
        };
        let mut open = String::new();
        if let Some(index) = bracket {
            open = format!("[{}]", node_text(source, index)?);
        } else if !type_args.is_empty() {
            let types: Vec<String> = type_args.iter().map(type_source).collect();
            open = format!("[{}]", types.join(", "));
        }
        open.push('(');
        pieces.push(Piece::Text(open));
        let named = named.iter().map(|(name, a)| (Some(name), a));
        let all = args.iter().map(|a| (None, a)).chain(named);
        for (i, (name, arg)) in all.enumerate() {
            let sep = if i > 0 { ", " } else { "" };
            let name = name.map(|n| format!("{n}=")).unwrap_or_default();
            pieces.push(Piece::Text(format!("{sep}{name}")));
            // The value of a lambda says less than its code.
            pieces.push(if let ExprKind::Closure { .. } = &arg.kind {
                Piece::Text(node_text(source, arg)?)
            } else {
                self.assert_value(fc, arg)
            });
        }
        pieces.push(Piece::Text(")".to_string()));
        Some(pieces)
    }

    fn assert_value<'a>(&self, fc: &mut FnComp, e: &'a Expr) -> Piece<'a> {
        let literal = if let ExprKind::Unary {
            op: UnaryOp::Neg,
            expr,
        } = &e.kind
        {
            expr
        } else {
            e
        };
        let again = if let ExprKind::Ident(name) = &e.kind {
            matches!(self.resolution(e), Ok(Resolution::Local))
                && fc.resolve_local(name).is_some_and(|s| !fc.is_boxed_slot(s))
        } else {
            matches!(
                &literal.kind,
                ExprKind::Int(_)
                    | ExprKind::Float(_)
                    | ExprKind::Str(_)
                    | ExprKind::RawStr(_)
                    | ExprKind::Bytes(_)
                    | ExprKind::Bool(_)
                    | ExprKind::NoneLit
            )
        };
        if again {
            return Piece::Value(Value::Again(e));
        }
        let slot = fc.add_hidden();
        if e.id.0 != crate::ast::NodeId::SYNTH.0 {
            let stored = false;
            fc.kept.insert(e.id.0, Kept { slot, stored });
        }
        Piece::Value(Value::Kept(e, slot))
    }

    /// Evaluate `cond`, each part of it at most once, in the order that `and` and `or` have. The
    /// answer is the jumps to take when it is `jump_when`; else the code falls through.
    fn compile_cond(
        &mut self,
        fc: &mut FnComp,
        cond: &Cond,
        jump_when: bool,
        span: Span,
    ) -> Result<Vec<Edge>, CompileError> {
        match cond {
            Cond::Leaf(leaf) => {
                let at = leaf.expr.span;
                self.compile_expr(fc, leaf.expr)?;
                if jump_when {
                    fc.emit(Op::Not, at);
                }
                Ok(vec![Edge {
                    at: fc.emit_jump(Op::JumpIfFalse(0), span),
                    sets: Vec::new(),
                }])
            }
            Cond::Not(inner) => self.compile_cond(fc, inner, !jump_when, span),
            Cond::Logic {
                stop,
                sides,
                decided,
            } => {
                let mut stops = Vec::new();
                let mut set = Vec::new();
                for (i, side) in sides.iter().enumerate() {
                    set.clear();
                    set.extend(decided.map(|slot| (slot, i as i64)));
                    let is_last = i + 1 == sides.len();
                    let when = if is_last { jump_when } else { *stop };
                    let mut edges = self.compile_cond(fc, side, when, span)?;
                    if when == *stop {
                        for edge in &mut edges {
                            edge.sets.extend_from_slice(&set);
                        }
                        stops.append(&mut edges);
                        continue;
                    }
                    // `stop` falls through, from the last side and from each one before it.
                    if set.is_empty() {
                        land(fc, stops, span);
                    } else {
                        emit_sets(fc, &set, span);
                        let over = fc.emit_jump(Op::Jump(0), span);
                        land(fc, stops, span);
                        fc.patch_jump(over);
                    }
                    return Ok(edges);
                }
                Ok(stops)
            }
        }
    }
}

/// Let `edges` go on at the next instruction. When one has slots to set, no code falls through to it.
fn land(fc: &mut FnComp, edges: Vec<Edge>, span: Span) {
    let mut ends = Vec::new();
    let mut edges = edges.into_iter().peekable();
    while let Some(edge) = edges.next() {
        fc.patch_jump(edge.at);
        if edges.peek().is_some_and(|next| next.sets == edge.sets) {
            continue;
        }
        emit_sets(fc, &edge.sets, span);
        if edges.peek().is_some() {
            ends.push(fc.emit_jump(Op::Jump(0), span));
        }
    }
    for at in ends {
        fc.patch_jump(at);
    }
}

fn emit_sets(fc: &mut FnComp, sets: &[(usize, i64)], span: Span) {
    for (slot, side) in sets {
        fc.emit(Op::ConstInt(*side), span);
        fc.emit_hidden_set(*slot, span);
    }
}

/// Stop keeping the values that [`Compiler::assert_value`] asked for.
fn forget(fc: &mut FnComp, cond: &Cond) {
    match cond {
        Cond::Leaf(leaf) => {
            for piece in &leaf.pieces {
                if let Piece::Value(Value::Kept(e, _)) = piece {
                    fc.kept.remove(&e.id.0);
                }
            }
        }
        Cond::Not(inner) => forget(fc, inner),
        Cond::Logic { sides, .. } => sides.iter().for_each(|side| forget(fc, side)),
    }
}

/// The source text of `e`, for a shown text. Code that a macro put in the condition has none there,
/// but a name is its own text.
fn node_text(source: Option<&SourceText>, e: &Expr) -> Option<String> {
    let source = source?;
    if let Some(range) = source.node_range(e.id) {
        return shown_text(source, range);
    }
    let name = if let ExprKind::Ident(name) = &e.kind {
        Some(name.clone())
    } else {
        crate::ast::dotted_path(e)
    };
    name.filter(|n| !n.contains('$'))
}

/// The text at `range` as one line, cut. `None` when a `$` hole is in it: what a macro put there has
/// no text here.
fn shown_text(source: &SourceText, range: (u32, u32)) -> Option<String> {
    let (from, to) = range;
    if source.holes.iter().any(|h| h.0 < to && h.1 > from) {
        return None;
    }
    let chars = source.text.chars().skip(from as usize);
    let text: String = chars.take((to - from) as usize).collect();
    let mut line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    cut_shown(&mut line, 0);
    Some(line)
}

fn is_comparison(op: BinaryOp) -> bool {
    matches!(
        op,
        BinaryOp::Lt
            | BinaryOp::LtEq
            | BinaryOp::Gt
            | BinaryOp::GtEq
            | BinaryOp::Eq
            | BinaryOp::NotEq
    )
}

/// An [`AssertText`] being built.
struct Text<'a> {
    source: Option<&'a SourceText>,
    parts: Vec<AssertPart>,
    values: Vec<Value<'a>>,
}

impl<'a> Text<'a> {
    fn text(&mut self, text: impl Into<String>) {
        let text = text.into();
        if !text.is_empty() {
            self.parts.push(AssertPart::Text(text));
        }
    }

    fn value(&mut self, value: Value<'a>) -> usize {
        self.values.push(value);
        self.values.len() - 1
    }

    /// `in_not`: the text stands after a `not`. `alone`: it is the whole text.
    fn cond(&mut self, fc: &FnComp, cond: &Cond<'a>, in_not: bool, alone: bool) {
        match cond {
            Cond::Leaf(leaf) => {
                let in_parens = in_not && leaf.is_binary;
                self.text(if in_parens { "(" } else { "" });
                self.leaf(fc, leaf, true, if alone { "" } else { NO_TEXT });
                self.text(if in_parens { ")" } else { "" });
            }
            Cond::Not(inner) => {
                self.text("not ");
                self.cond(fc, inner, true, false);
            }
            Cond::Logic {
                sides,
                decided: Some(slot),
                ..
            } => {
                let at = self.value(Value::Slot(*slot));
                for (i, side) in sides.iter().enumerate() {
                    let start = self.parts.len();
                    let is = i as i64;
                    self.parts.push(AssertPart::Only { at, is, n: 0 });
                    self.cond(fc, side, in_not, alone);
                    let len = self.parts.len() - start - 1;
                    if let AssertPart::Only { n, .. } = &mut self.parts[start] {
                        *n = len;
                    }
                }
            }
            Cond::Logic {
                stop,
                sides,
                decided: None,
            } => {
                self.text(if in_not { "(" } else { "" });
                for (i, side) in sides.iter().enumerate() {
                    let word = if *stop { " or " } else { " and " };
                    self.text(if i > 0 { word } else { "" });
                    self.cond(fc, side, false, false);
                }
                self.text(if in_not { ")" } else { "" });
            }
        }
    }

    /// `no_text` stands for a leaf that has nothing to show.
    fn leaf(&mut self, fc: &FnComp, leaf: &Leaf<'a>, cut: bool, no_text: &str) {
        // A call form that did not evaluate one of these nodes as an argument has no value of it.
        let lost = |p: &Piece| {
            let Piece::Value(Value::Kept(e, _)) = p else {
                return false;
            };
            fc.kept.get(&e.id.0).is_none_or(|kept| !kept.stored)
        };
        if leaf.pieces.is_empty() || leaf.pieces.iter().any(lost) {
            let written = node_text(self.source, leaf.expr);
            self.text(written.unwrap_or_else(|| no_text.to_string()));
            return;
        }
        for piece in &leaf.pieces {
            match piece {
                Piece::Text(text) => self.text(text),
                Piece::Value(value) => {
                    let at = self.value(*value);
                    self.parts.push(AssertPart::Value { at, cut });
                }
            }
        }
    }
}
