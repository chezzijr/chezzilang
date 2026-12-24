//! Parser: control flow: if, for, comprehension clauses, while, match, `if`/`match` expressions,
//! else guards, `recover`.
//! Split out of `src/parser/mod.rs`. `super::*` is the parent module.

use super::*;
use crate::lexer::{Span, Token};

impl Parser {
    pub(super) fn parse_if(&mut self) -> PResult<StmtKind> {
        let span = self.cur_span();
        let start = self.cur_start();
        self.expect(&Token::If)?;
        let cond = self.parse_expr()?;
        let inline = self.check(&Token::Colon);
        let mut body = self.parse_block()?;
        if inline
            && !self.ended_at_block()
            && (self.check(&Token::Elif)
                || (self.check(&Token::Else) && self.peek_at(1) == &Token::Colon))
        {
            // TICKET-242 -- `if c: a() else: b()` on one line is the if-expression with its value
            // discarded: the body is its first branch, and the expression form's tail reads the rest.
            let Some(Stmt {
                kind: StmtKind::Expr(then),
                ..
            }) = body.pop()
            else {
                unreachable!("a `:` body is one expression");
            };
            let expr = self.parse_if_expr_tail(span, cond, then)?;
            self.note_expr(expr.id, start);
            // anything left on the line means the else branch was not an expression (`else: x = 2`)
            self.expect_stmt_end().map_err(|e| ParseError {
                message: IF_BRANCH.to_string(),
                span: e.span,
            })?;
            return Ok(StmtKind::Expr(expr));
        }
        let mut branches = vec![(cond, body)];
        let mut else_block = None;
        loop {
            // `elif` / `else` follows on the same line, or starts the next one
            if self.check(&Token::Newline) && matches!(self.peek_at(1), Token::Elif | Token::Else) {
                self.advance();
            }
            if self.check(&Token::Elif) {
                // `elif` → another branch (Python-style single keyword; `else if` no longer parses)
                self.expect(&Token::Elif)?;
                let cond = self.parse_expr()?;
                let inline = self.check(&Token::Colon);
                branches.push((cond, self.parse_block()?));
                if inline && matches!(self.peek(), Token::Elif | Token::Else) {
                    return Err(self.err(ELIF_LINE.to_string()));
                }
            } else if self.check(&Token::Else) {
                self.expect(&Token::Else)?;
                else_block = Some(self.parse_block()?);
                break;
            } else {
                break;
            }
        }
        Ok(StmtKind::If {
            branches,
            else_block,
        })
    }

    pub(super) fn parse_for(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::For)?;
        // One binding (`for x in …`), or a comma-separated target (`for k, (a, b) in m:`) that
        // unpacks each element. The checker enforces which iterands yield which shapes.
        let target = self.parse_loop_target()?;
        self.expect(&Token::In)?;
        let iter = self.parse_expr()?;
        let body = self.parse_block()?;
        Ok(StmtKind::For { target, iter, body })
    }

    /// Parse one comprehension `for` clause: `for <target> in <iter> [if <guard>]…`.
    /// Zero or more `if` guards may follow (Python allows an `if` after any clause, even a chain).
    /// The caller loops this while the next token is `for`, then consumes the closing bracket/brace.
    /// Mirrors `parse_for`'s var/`in`/iter parsing.
    fn parse_comp_clause(&mut self) -> PResult<CompClause> {
        self.expect(&Token::For)?;
        let target = self.parse_loop_target()?;
        self.expect(&Token::In)?;
        let iter = Box::new(self.parse_expr()?);
        let mut guards = Vec::new();
        while self.eat(&Token::If) {
            guards.push(self.parse_expr()?);
        }
        Ok(CompClause {
            target,
            iter,
            guards,
        })
    }

    /// Parse one or more comprehension `for` clauses (the caller has already parsed the element and
    /// confirmed the next token is `for`). Returns clauses in source order (first = outermost loop).
    pub(super) fn parse_comp_clauses(&mut self) -> PResult<Vec<CompClause>> {
        let mut clauses = vec![self.parse_comp_clause()?];
        while self.check(&Token::For) {
            clauses.push(self.parse_comp_clause()?);
        }
        Ok(clauses)
    }

    pub(super) fn parse_while(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::While)?;
        let cond = self.parse_expr()?;
        let body = self.parse_block()?;
        Ok(StmtKind::While { cond, body })
    }

    pub(super) fn parse_match(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Match)?;
        let scrutinee = self.parse_expr()?;
        self.open_block()?;
        let mut arms = Vec::new();
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            let arm_span = self.cur_span();
            let pattern = self.parse_pattern()?;
            let guard = if self.eat(&Token::If) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            let body = self.parse_block()?;
            self.expect_stmt_end()?;
            arms.push(MatchArm {
                span: arm_span,
                pattern,
                guard,
                body,
            });
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        Ok(StmtKind::Match { scrutinee, arms })
    }

    /// Expression-position `match` (keyword already consumed): `match scrut { … }` with
    /// `pattern: value-expr` arms. Each arm body is a single expression (not a block).
    pub(super) fn parse_match_expr(&mut self, span: Span) -> PResult<Expr> {
        if !self.block_ok(self.pos - 1) {
            return Err(ParseError {
                message: BLOCK_VALUE.to_string(),
                span,
            });
        }
        let scrutinee = self.parse_expr()?;
        self.open_block()?;
        let mut arms = Vec::new();
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            let arm_span = self.cur_span();
            let pattern = self.parse_pattern()?;
            let guard = if self.eat(&Token::If) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            if self.check(&Token::BlockOpen) {
                return Err(self.err(VALUE_ARM_BLOCK.to_string()));
            }
            self.expect(&Token::Colon)?;
            let body = self.parse_colon_value(ValueSite::MatchArm)?;
            self.expect_stmt_end()?;
            arms.push(MatchExprArm {
                span: arm_span,
                pattern,
                guard,
                body,
            });
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        Ok(Expr {
            id: crate::ast::NodeId::fresh(),
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span,
        })
    }

    /// Expression-position `if` (keyword already consumed): inline `if cond: then else: els`.
    /// `else` is mandatory; the `then`/`els` expressions stop at the `else` keyword / line end.
    pub(super) fn parse_if_expr(&mut self, span: Span) -> PResult<Expr> {
        let cond = self.parse_expr()?;
        if self.check(&Token::BlockOpen) {
            return Err(self.err(IF_VALUE_BLOCK.to_string()));
        }
        self.expect(&Token::Colon)?;
        let then = self.if_branch()?;
        self.parse_if_expr_tail(span, cond, then)
    }

    /// One branch of an if-expression. A branch that does not start an expression (`return`, `break`)
    /// reports [`IF_BRANCH`].
    fn if_branch(&mut self) -> PResult<Expr> {
        let start = self.pos;
        self.parse_expr().map_err(|e| {
            if self.pos <= start + 1 && e.span == self.toks[start].span && e.message != BLOCK_VALUE
            {
                ParseError {
                    message: IF_BRANCH.to_string(),
                    span: e.span,
                }
            } else {
                e
            }
        })
    }

    /// The `elif` / `else:` tail of an if-expression whose condition and first branch are parsed.
    /// The one-line statement form ([`Self::parse_if`]) enters here too.
    fn parse_if_expr_tail(&mut self, span: Span, cond: Expr, then: Expr) -> PResult<Expr> {
        // `elif ...` chains: recurse into another expression-`if` for the else-branch
        // (right-associative nesting), mirroring statement-form `parse_if`. Otherwise the
        // plain `else: <expr>` tail — `else` is mandatory (no optional-else leak).
        let els = if self.check(&Token::Elif) {
            let elif_span = self.cur_span();
            self.expect(&Token::Elif)?;
            self.parse_if_expr(elif_span)?
        } else {
            self.expect(&Token::Else)?;
            self.expect(&Token::Colon)?;
            self.if_branch()?
        };
        Ok(Expr {
            id: crate::ast::NodeId::fresh(),
            kind: ExprKind::IfElse {
                cond: Box::new(cond),
                then: Box::new(then),
                els: Box::new(els),
            },
            span,
        })
    }

    /// An `else` here is THIS statement's guard. After a block expression it may start the next line,
    /// as the `else` of an `if` may.
    pub(super) fn else_is_guard(&self) -> bool {
        self.check(&Token::Else)
            || (self.ended_at_block()
                && self.check(&Token::Newline)
                && self.peek_at(1) == &Token::Else)
    }

    /// `<value> else e: <block>` -- the `else` guard, read only after a let's whole value (an if
    /// expression has already taken its own `else` inside `parse_expr`). Returns `value` unchanged
    /// when no `else` follows.
    pub(super) fn parse_else_guard(&mut self, value: Expr) -> PResult<Expr> {
        if !self.else_is_guard() {
            return Ok(value);
        }
        self.skip_newlines();
        let span = self.cur_span();
        self.advance();
        let err = match self.peek() {
            Token::Ident(_) => {
                let name_span = self.cur_span();
                let name = self.expect_ident()?;
                // `else _:` binds nothing, the same as `else:`.
                (!is_blank_name(&name)).then_some((name, name_span))
            }
            Token::Colon | Token::BlockOpen => None,
            t @ Token::Int(_)
            | t @ Token::IntMinMagnitude
            | t @ Token::Float(_)
            | t @ Token::Str(_)
            | t @ Token::Bytes(_)
            | t @ Token::RawStr(_)
            | t @ Token::Fn
            | t @ Token::Return
            | t @ Token::If
            | t @ Token::Else
            | t @ Token::Elif
            | t @ Token::For
            | t @ Token::While
            | t @ Token::In
            | t @ Token::Break
            | t @ Token::Continue
            | t @ Token::Struct
            | t @ Token::Enum
            | t @ Token::Protocol
            | t @ Token::Type
            | t @ Token::Match
            | t @ Token::Recover
            | t @ Token::Defer
            | t @ Token::Assert
            | t @ Token::Test
            | t @ Token::Spawn
            | t @ Token::Parallel
            | t @ Token::Wait
            | t @ Token::Yield
            | t @ Token::Import
            | t @ Token::Extern
            | t @ Token::Native
            | t @ Token::From
            | t @ Token::As
            | t @ Token::Const
            | t @ Token::And
            | t @ Token::Or
            | t @ Token::Not
            | t @ Token::True
            | t @ Token::False
            | t @ Token::NoneKw
            | t @ Token::SelfKw
            | t @ Token::Where
            | t @ Token::Plus
            | t @ Token::Minus
            | t @ Token::Star
            | t @ Token::Slash
            | t @ Token::Percent
            | t @ Token::Assign
            | t @ Token::Walrus
            | t @ Token::EqEq
            | t @ Token::NotEq
            | t @ Token::Lt
            | t @ Token::LtEq
            | t @ Token::Gt
            | t @ Token::GtEq
            | t @ Token::PlusEq
            | t @ Token::MinusEq
            | t @ Token::StarEq
            | t @ Token::SlashEq
            | t @ Token::PercentEq
            | t @ Token::AmpEq
            | t @ Token::PipeEq
            | t @ Token::CaretEq
            | t @ Token::ShlEq
            | t @ Token::ShrEq
            | t @ Token::Arrow
            | t @ Token::Question
            | t @ Token::QuestionDot
            | t @ Token::QuestionQuestion
            | t @ Token::Bang
            | t @ Token::Amp
            | t @ Token::Caret
            | t @ Token::BitOr
            | t @ Token::Shl
            | t @ Token::Shr
            | t @ Token::LParen
            | t @ Token::RParen
            | t @ Token::LBracket
            | t @ Token::RBracket
            | t @ Token::LBrace
            | t @ Token::RBrace
            | t @ Token::Comma
            | t @ Token::Dot
            | t @ Token::DotDot
            | t @ Token::DotDotEq
            | t @ Token::DotDotDot
            | t @ Token::Newline
            | t @ Token::BlockClose
            | t @ Token::At
            | t @ Token::Dollar
            | t @ Token::Eof => {
                return Err(self
                    .keyword_name_error(t)
                    .unwrap_or_else(|| self.err("expected '{'".to_string())));
            }
        };
        let body = self.parse_block()?;
        let id = crate::ast::NodeId::fresh();
        self.note_expr_from(id, value.id);
        Ok(Expr {
            id,
            kind: ExprKind::ElseGuard {
                value: Box::new(value),
                err,
                body,
            },
            span,
        })
    }

    /// An `else` after the value of an assignment or a `return`: no guard exists there.
    pub(super) fn reject_else_guard(&self) -> PResult<()> {
        if self.else_is_guard() {
            // the `else` may start the next line; the error points at it, not at the line end
            let at = self.pos + usize::from(self.check(&Token::Newline));
            return Err(ParseError {
                message: ELSE_GUARD_PLACE.to_string(),
                span: self.toks[at].span,
            });
        }
        Ok(())
    }

    /// Expression-position `recover` (keyword already consumed). `recover { … }` is the block form (it
    /// has type `!`); `recover: expr` is the inline form (type `T!`), an ordinary expression that
    /// extends to the right like a lambda body.
    pub(super) fn parse_recover_expr(&mut self, span: Span) -> PResult<Expr> {
        let kw = self.pos - 1;
        let (body, form) = if !self.check(&Token::Colon) {
            if !self.block_ok(kw) {
                return Err(ParseError {
                    message: BLOCK_VALUE.to_string(),
                    span,
                });
            }
            (self.parse_block()?, RecoverForm::Block)
        } else {
            // an operand: the block forms stay at a whole value
            self.expect(&Token::Colon)?;
            let (body_span, start) = (self.cur_span(), self.cur_start());
            if self.check(&Token::Newline) {
                return Err(ParseError {
                    message: COLON_BLOCK.to_string(),
                    span: self.toks[self.pos - 1].span,
                });
            }
            let value = self.parse_expr()?;
            self.note_stmt(body_span, start);
            (
                vec![Stmt {
                    kind: StmtKind::Expr(value),
                    span: body_span,
                }],
                RecoverForm::Inline,
            )
        };
        Ok(Expr {
            id: crate::ast::NodeId::fresh(),
            kind: ExprKind::Recover(body, form),
            span,
        })
    }
}
