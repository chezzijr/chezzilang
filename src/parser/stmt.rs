//! Parser: the module, item and statement dispatch, simple statements,
//! return/yield/assert/defer/parallel/spawn/wait/recv, imports and dotted paths.
//! Split out of `src/parser/mod.rs`. `super::*` is the parent module.

use super::pattern::bind_leaf;
use super::pattern::is_compound_assign;
use super::*;
use crate::lexer::{Span, Token};

/// D2 — a wait recv arm binds one value, `T!RecvError`; no tuple target can unpack it.
const WAIT_TUPLE_TARGET: &str =
    "a wait arm binds one value (T!RecvError); bind it, then unpack it in the body";

/// A wait arm head that is neither a recv nor a send, the one text for both directions.
pub(super) const WAIT_ARM_FORMS: &str =
    "a wait arm must be a recv (`v := ch.recv()`), a send (`ch.send(v)`), or `else`";

/// A wait arm's head call `<chan>.<method>(args)`, the one shape decider for both directions:
/// `method` called on a receiver with exactly `N` positional arguments and no named ones gives
/// `(chan, args)`. The same method with other arguments, and any other head, is a parse error.
fn wait_arm_call<const N: usize>(head: Expr, method: &str) -> PResult<(Expr, [Expr; N])> {
    let span = head.span;
    if let ExprKind::Call {
        callee,
        args,
        named,
        type_args,
        bracket: None,
    } = head.kind
        && type_args.is_empty()
        && let ExprKind::Field { obj, name, .. } = callee.kind
        && name == method
    {
        let want = if N == 0 {
            "no arguments"
        } else {
            "one argument"
        };
        let err = ParseError {
            message: format!("`{method}` in a wait arm takes {want}"),
            span,
        };
        if !named.is_empty() {
            return Err(err);
        }
        return <[Expr; N]>::try_from(args)
            .map(|args| (*obj, args))
            .map_err(|_| err);
    }
    Err(ParseError {
        message: WAIT_ARM_FORMS.to_string(),
        span,
    })
}

impl Parser {
    pub(super) fn parse_module(&mut self) -> PResult<Module> {
        self.module_items().map_err(|e| self.blame_unclosed(e))
    }

    fn module_items(&mut self) -> PResult<Module> {
        let mut stmts = Vec::new();
        self.skip_newlines();
        while !self.check(&Token::Eof) {
            stmts.push(self.parse_item()?);
            self.expect_stmt_end()?;
            self.skip_newlines();
        }
        Ok(Module { stmts, doc: None })
    }

    /// THE list of top-level-only declarations (`<item>` in `docs/reference/grammar.bnf`): each item keyword,
    /// the name its block-position diagnostic uses, and its parser. [`Self::parse_item`] dispatches
    /// through it at module level; [`Self::parse_stmt`], which parses every block, rejects every
    /// keyword on it. The checker, compiler and resolver harvest declarations from module-level
    /// statements only, so an item in a block would otherwise parse and do nothing (TICKET-178).
    /// `fn` and `test` are not listed: `parse_stmt` owns a nested `fn` (a first-class local function)
    /// and a nested `test`.
    pub(super) fn item_keyword(tok: &Token) -> Option<(&'static str, ItemParser)> {
        let item: (&'static str, ItemParser) = match tok {
            Token::Struct => ("struct", Parser::parse_struct),
            Token::Enum => ("enum", Parser::parse_enum),
            Token::Protocol => ("protocol", Parser::parse_protocol),
            Token::Type => ("type", |p| {
                let k = p.parse_type_alias()?;
                p.expect_stmt_end()?;
                Ok(k)
            }),
            Token::Import => ("import", |p| {
                let k = StmtKind::Import(p.parse_import()?);
                p.expect_stmt_end()?;
                Ok(k)
            }),
            Token::Extern => ("extern block", Parser::parse_extern),
            Token::Native => ("native declaration", Parser::parse_native_decl),
            Token::Int(_)
            | Token::IntMinMagnitude
            | Token::Float(_)
            | Token::Str(_)
            | Token::Bytes(_)
            | Token::RawStr(_)
            | Token::Ident(_)
            | Token::Fn
            | Token::Return
            | Token::If
            | Token::Else
            | Token::Elif
            | Token::For
            | Token::While
            | Token::In
            | Token::Break
            | Token::Continue
            | Token::Match
            | Token::Recover
            | Token::Defer
            | Token::Assert
            | Token::Test
            | Token::Spawn
            | Token::Parallel
            | Token::Wait
            | Token::Yield
            | Token::From
            | Token::As
            | Token::Const
            | Token::And
            | Token::Or
            | Token::Not
            | Token::True
            | Token::False
            | Token::NoneKw
            | Token::SelfKw
            | Token::Where
            | Token::Plus
            | Token::Minus
            | Token::Star
            | Token::Slash
            | Token::Percent
            | Token::Assign
            | Token::Walrus
            | Token::EqEq
            | Token::NotEq
            | Token::Lt
            | Token::LtEq
            | Token::Gt
            | Token::GtEq
            | Token::PlusEq
            | Token::MinusEq
            | Token::StarEq
            | Token::SlashEq
            | Token::PercentEq
            | Token::AmpEq
            | Token::PipeEq
            | Token::CaretEq
            | Token::ShlEq
            | Token::ShrEq
            | Token::Arrow
            | Token::Question
            | Token::QuestionDot
            | Token::QuestionQuestion
            | Token::Bang
            | Token::Amp
            | Token::Caret
            | Token::BitOr
            | Token::Shl
            | Token::Shr
            | Token::LParen
            | Token::RParen
            | Token::LBracket
            | Token::RBracket
            | Token::LBrace
            | Token::RBrace
            | Token::Comma
            | Token::Colon
            | Token::Dot
            | Token::DotDot
            | Token::DotDotEq
            | Token::DotDotDot
            | Token::Newline
            | Token::BlockOpen
            | Token::BlockClose
            | Token::At
            | Token::Dollar
            | Token::Eof => return None,
        };
        Some(item)
    }

    /// `<topLevelStmt>`: an `<item>` at an item keyword, else a `<stmt>`. Charges `depth` like
    /// `parse_stmt`, so a method body nests exactly as deep as it did before the split.
    fn parse_item(&mut self) -> PResult<Stmt> {
        if self.at_item_attribute() {
            let span = self.cur_span();
            let attrs = self.parse_attrs()?;
            self.depth += 1;
            if self.depth > MAX_DEPTH {
                return Err(self.err("statement nested too deeply".to_string()));
            }
            // Only `fn`, `struct` and `enum` take attributes at module level (the other item
            // keywords stay refused; a bare `@name(…)` line before them is a macro-call statement
            // or a mistake, never an attribute).
            let kind = if self.check(&Token::Fn) {
                let mut decl = self.parse_fn(true, false, true)?;
                decl.attrs = attrs;
                StmtKind::Fn(decl)
            } else if self.check(&Token::Struct) {
                let mut kind = self.parse_struct()?;
                if let StmtKind::Struct { attrs: on_decl, .. } = &mut kind {
                    *on_decl = attrs;
                }
                kind
            } else if self.check(&Token::Enum) {
                let mut kind = self.parse_enum()?;
                if let StmtKind::Enum { attrs: on_decl, .. } = &mut kind {
                    *on_decl = attrs;
                }
                kind
            } else {
                self.depth -= 1;
                return Err(self.err(
                    "attributes are supported on `fn`, `struct` and `enum` declarations"
                        .to_string(),
                ));
            };
            self.depth -= 1;
            return Ok(Stmt { kind, span });
        }
        let parse = if self.check(&Token::Test) {
            Parser::parse_test
        } else if let Some((_, parse)) = Self::item_keyword(self.peek()) {
            parse
        } else {
            return self.parse_stmt();
        };
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("statement nested too deeply".to_string()));
        }
        let span = self.cur_span();
        let kind = parse(self)?;
        self.depth -= 1;
        Ok(Stmt { kind, span })
    }

    // ----- statements -----

    /// THE list of `<compoundStmt>` starts (`docs/reference/grammar.bnf`): the parser of each statement that
    /// owns a block. [`Self::parse_stmt`] dispatches through it, and
    /// [`Self::starts_statement`] refuses every start on it after a `:`. `next` is the token after `tok`: `fn (` opens a
    /// closure literal (an expression) and `spawn <call>` is a simple statement, so neither is here.
    /// Both `defer` forms are: `defer` is block-scoped, so an inline body would be its whole block.
    fn compound_keyword(tok: &Token, next: &Token) -> Option<ItemParser> {
        let parse: ItemParser = match tok {
            Token::Fn if next != &Token::LParen => {
                |p| Ok(StmtKind::Fn(p.parse_fn(true, false, false)?))
            }
            Token::If => Parser::parse_if,
            Token::For => Parser::parse_for,
            Token::While => Parser::parse_while,
            Token::Match => Parser::parse_match,
            Token::Parallel => Parser::parse_parallel,
            Token::Wait => Parser::parse_wait,
            Token::Defer => Parser::parse_defer,
            Token::Spawn if matches!(next, Token::Colon | Token::BlockOpen) => Parser::parse_spawn,
            Token::Test => Parser::parse_nested_test,
            Token::Int(_)
            | Token::IntMinMagnitude
            | Token::Float(_)
            | Token::Str(_)
            | Token::Bytes(_)
            | Token::RawStr(_)
            | Token::Ident(_)
            | Token::Fn
            | Token::Return
            | Token::Else
            | Token::Elif
            | Token::In
            | Token::Break
            | Token::Continue
            | Token::Struct
            | Token::Enum
            | Token::Protocol
            | Token::Type
            | Token::Recover
            | Token::Assert
            | Token::Spawn
            | Token::Yield
            | Token::Import
            | Token::Extern
            | Token::Native
            | Token::From
            | Token::As
            | Token::Const
            | Token::And
            | Token::Or
            | Token::Not
            | Token::True
            | Token::False
            | Token::NoneKw
            | Token::SelfKw
            | Token::Where
            | Token::Plus
            | Token::Minus
            | Token::Star
            | Token::Slash
            | Token::Percent
            | Token::Assign
            | Token::Walrus
            | Token::EqEq
            | Token::NotEq
            | Token::Lt
            | Token::LtEq
            | Token::Gt
            | Token::GtEq
            | Token::PlusEq
            | Token::MinusEq
            | Token::StarEq
            | Token::SlashEq
            | Token::PercentEq
            | Token::AmpEq
            | Token::PipeEq
            | Token::CaretEq
            | Token::ShlEq
            | Token::ShrEq
            | Token::Arrow
            | Token::Question
            | Token::QuestionDot
            | Token::QuestionQuestion
            | Token::Bang
            | Token::Amp
            | Token::Caret
            | Token::BitOr
            | Token::Shl
            | Token::Shr
            | Token::LParen
            | Token::RParen
            | Token::LBracket
            | Token::RBracket
            | Token::LBrace
            | Token::RBrace
            | Token::Comma
            | Token::Colon
            | Token::Dot
            | Token::DotDot
            | Token::DotDotEq
            | Token::DotDotDot
            | Token::Newline
            | Token::BlockOpen
            | Token::BlockClose
            | Token::At
            | Token::Dollar
            | Token::Eof => return None,
        };
        Some(parse)
    }

    /// Does the token `tok`, followed by `next`, start a statement that is no expression? `if` and
    /// `match` start an expression too, so they are not here.
    pub(super) fn starts_statement(tok: &Token, next: &Token) -> bool {
        if matches!(tok, Token::If | Token::Match) {
            return false;
        }
        matches!(
            tok,
            Token::Return
                | Token::Break
                | Token::Continue
                | Token::Assert
                | Token::Yield
                | Token::Spawn
        ) || Self::compound_keyword(tok, next).is_some()
    }

    /// At an assignment operator, or at the `,` or `:` of an assignment's target: what a statement
    /// has after its first expression and an expression body does not. After a lambda a `,` or a `:`
    /// belongs to the call or the map around it.
    pub(super) fn at_assignment(&self, site: ValueSite) -> bool {
        matches!(self.peek(), Token::Assign | Token::Walrus)
            || is_compound_assign(self.peek())
            || (site != ValueSite::Lambda && self.check(&Token::Colon))
            || (site != ValueSite::Lambda
                && self.check(&Token::Comma)
                && (self.rest_of_line_has(&Token::Assign) || self.rest_of_line_has(&Token::Walrus)))
    }

    /// A body never holds an item: `<stmts>` does not reach `<item>` (`docs/reference/grammar.bnf`).
    pub(super) fn reject_item(&self) -> PResult<()> {
        match Self::item_keyword(self.peek()) {
            Some((kind, _)) => Err(self.err(format!("{kind} must be a top-level declaration"))),
            None => Ok(()),
        }
    }

    /// `<stmt>`: one statement of a block. The caller requires the line end after it.
    pub(super) fn parse_stmt(&mut self) -> PResult<Stmt> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("statement nested too deeply".to_string()));
        }
        self.reject_item()?;
        let span = self.cur_span();
        let start = self.cur_start();
        let kind = match Self::compound_keyword(self.peek(), self.peek_at(1)) {
            Some(parse) => parse(self)?,
            None => self.parse_line_stmt()?,
        };
        self.note_stmt(span, start);
        self.depth -= 1;
        Ok(Stmt { kind, span })
    }

    /// `<simpleStmt>`: a line-oriented statement, followed by a line terminator.
    fn parse_line_stmt(&mut self) -> PResult<StmtKind> {
        let kind = match self.peek() {
            Token::Spawn => self.parse_spawn_call()?,
            Token::Return => {
                let k = self.parse_return()?;
                self.expect_stmt_end()?;
                k
            }
            Token::Yield => {
                let k = self.parse_yield()?;
                self.expect_stmt_end()?;
                k
            }
            Token::Assert => {
                let k = self.parse_assert()?;
                self.expect_stmt_end()?;
                k
            }
            Token::Break => {
                self.advance();
                self.expect_stmt_end()?;
                StmtKind::Break
            }
            Token::Continue => {
                self.advance();
                self.expect_stmt_end()?;
                StmtKind::Continue
            }
            Token::Int(_)
            | Token::IntMinMagnitude
            | Token::Float(_)
            | Token::Str(_)
            | Token::Bytes(_)
            | Token::RawStr(_)
            | Token::Ident(_)
            | Token::Fn
            | Token::If
            | Token::Else
            | Token::Elif
            | Token::For
            | Token::While
            | Token::In
            | Token::Struct
            | Token::Enum
            | Token::Protocol
            | Token::Type
            | Token::Match
            | Token::Recover
            | Token::Defer
            | Token::Test
            | Token::Parallel
            | Token::Wait
            | Token::Import
            | Token::Extern
            | Token::Native
            | Token::From
            | Token::As
            | Token::Const
            | Token::And
            | Token::Or
            | Token::Not
            | Token::True
            | Token::False
            | Token::NoneKw
            | Token::SelfKw
            | Token::Where
            | Token::Plus
            | Token::Minus
            | Token::Star
            | Token::Slash
            | Token::Percent
            | Token::Assign
            | Token::Walrus
            | Token::EqEq
            | Token::NotEq
            | Token::Lt
            | Token::LtEq
            | Token::Gt
            | Token::GtEq
            | Token::PlusEq
            | Token::MinusEq
            | Token::StarEq
            | Token::SlashEq
            | Token::PercentEq
            | Token::AmpEq
            | Token::PipeEq
            | Token::CaretEq
            | Token::ShlEq
            | Token::ShrEq
            | Token::Arrow
            | Token::Question
            | Token::QuestionDot
            | Token::QuestionQuestion
            | Token::Bang
            | Token::Amp
            | Token::Caret
            | Token::BitOr
            | Token::Shl
            | Token::Shr
            | Token::LParen
            | Token::RParen
            | Token::LBracket
            | Token::RBracket
            | Token::LBrace
            | Token::RBrace
            | Token::Comma
            | Token::Colon
            | Token::Dot
            | Token::DotDot
            | Token::DotDotEq
            | Token::DotDotDot
            | Token::Newline
            | Token::BlockOpen
            | Token::BlockClose
            | Token::At
            | Token::Dollar
            | Token::Eof => {
                let k = self.parse_simple_stmt()?;
                self.expect_stmt_end()?;
                k
            }
        };
        Ok(kind)
    }

    /// `let` (`:=` or typed `name: T = …`), assignment (`= += -=`), or a bare expression statement.
    fn parse_simple_stmt(&mut self) -> PResult<StmtKind> {
        // Doc-comment for a `let`: the contiguous comment run above this statement's first line.
        // (Computed for every simple-stmt; only consumed by the `Let` arms below.)
        let stmt_doc = self.doc_above(self.cur_span().line);
        // typed let: `name: Type = value`
        if (matches!(self.peek(), Token::Ident(_)) || crate::lexer::is_operand_keyword(self.peek()))
            && self.peek_at(1) == &Token::Colon
        {
            // Capture the binding-name token span (parallel to `names`) for decl-site hover.
            let name_span = self.cur_span();
            let name = self.expect_ident()?;
            self.expect(&Token::Colon)?;
            // `PI: const T = …` — the immutable-binding modifier in the type slot. `const` is
            // consumed only here; `parse_type` never eats it, so it is a parse error in any other
            // type position.
            let is_const = self.eat(&Token::Const);
            let ty = self.parse_type()?;
            if !self.eat_type_assign() {
                self.expect(&Token::Assign)?;
            }
            let (value, listed) = self.parse_value_list(ValueSite::Let)?;
            let value = if listed {
                value
            } else {
                self.parse_else_guard(value)?
            };
            return Ok(StmtKind::Let {
                target: bind_leaf(name, name_span),
                ty: Some(ty),
                value,
                is_const,
                doc: stmt_doc,
            });
        }

        // `a := v`, `_ := v`, `a, (b, c) := v`: the one binding-target parse. The right side of a
        // single name is one value (`ValueSite::Let`); a target list takes `DestructLet`. A comma
        // list is a tuple written without parentheses and takes no `else` guard (DEC-241).
        if let Some(target) = self.try_parse_walrus_target()? {
            let site = if matches!(target, Pattern::Tuple(_)) {
                ValueSite::DestructLet
            } else {
                ValueSite::Let
            };
            let (value, listed) = self.parse_value_list(site)?;
            let value = if listed {
                value
            } else {
                self.parse_else_guard(value)?
            };
            return Ok(StmtKind::Let {
                target,
                ty: None,
                value,
                is_const: false,
                doc: stmt_doc,
            });
        }

        let expr = self.parse_value(ValueSite::Stmt)?;

        // `f() else e { … }` -- the guard in statement form: the success value is discarded.
        if self.else_is_guard() {
            let value = self.parse_else_guard(expr)?;
            return Ok(StmtKind::Let {
                target: Pattern::Wildcard,
                ty: None,
                value,
                is_const: false,
                doc: None,
            });
        }

        // A comma after the first lvalue introduces a *multi-target* form. `a, (b, c) := expr`
        // never reaches here (`try_parse_walrus_target` took it); a `:=` here has a target that is
        // not a name list, and `bind_target_error` reports it. The other shape is tuple assignment
        // `a, b = b, a` / `data[0], (data[1], x.f) = …` (lvalues, `=`; op==Eq only).
        // `for k, v in m` never reaches here (parse_for handles it); a parenthesized `(a, b)` is a
        // single expr (no top-level comma). A trailing comma before `=` or `:=` ends the list
        // (`a, = t` assigns a 1-tuple's element).
        if self.ended_at_block() {
            return Ok(StmtKind::Expr(expr));
        }
        if self.peek() == &Token::Comma {
            let (mut targets, _) =
                self.comma_tail(expr, &[Token::Assign, Token::Walrus], Self::parse_expr)?;
            if self.eat_in_line(&Token::Walrus) {
                let _ = self.parse_value_list(ValueSite::DestructLet)?;
                let msg = "expected an identifier on the left of ':=' (destructuring binds names)";
                // The first target that is no name; `try_parse_walrus_target` took an all-name list.
                let at = targets
                    .iter()
                    .position(|t| !matches!(t.kind, ExprKind::Ident(_)))
                    .unwrap_or(0);
                return Err(self.bind_target_error(targets.swap_remove(at), msg));
            }
            // `a, b = b, a` — tuple assignment. Only `=` is allowed (compound `+=`, … with multiple
            // targets is rejected). The checker owns the arity of the right side.
            if self.ended_at_block() || self.peek() != &Token::Assign {
                let msg = if is_compound_assign(self.peek()) {
                    "compound assignment is not allowed with multiple targets; assign each separately"
                } else {
                    "expected '=' after a multi-target assignment list"
                };
                return Err(ParseError {
                    message: msg.to_string(),
                    span: self.cur_span(),
                });
            }
            let target_span = targets[0].span;
            let id = crate::ast::NodeId::fresh();
            self.note_expr_from(id, targets[0].id);
            let target = Expr {
                id,
                kind: ExprKind::Tuple(targets),
                span: target_span,
            };
            if !target.kind.is_place(true) {
                return Err(ParseError {
                    message: "invalid assignment target".to_string(),
                    span: target_span,
                });
            }
            self.advance(); // '='
            let (value, _) = self.parse_value_list(ValueSite::TupleAssign)?;
            self.reject_else_guard()?;
            return Ok(StmtKind::Assign {
                target,
                op: AssignOp::Eq,
                value,
            });
        }

        let op = match self.peek() {
            // `try_parse_walrus_target` took every valid `:=` target, so this arm only reports.
            Token::Walrus => {
                return Err(self.bind_target_error(expr, "left side of ':=' must be a name"));
            }
            Token::Assign => AssignOp::Eq,
            Token::PlusEq => AssignOp::PlusEq,
            Token::MinusEq => AssignOp::MinusEq,
            Token::StarEq => AssignOp::StarEq,
            Token::SlashEq => AssignOp::SlashEq,
            Token::PercentEq => AssignOp::PercentEq,
            Token::AmpEq => AssignOp::AmpEq,
            Token::PipeEq => AssignOp::PipeEq,
            Token::CaretEq => AssignOp::CaretEq,
            Token::ShlEq => AssignOp::ShlEq,
            Token::ShrEq => AssignOp::ShrEq,
            Token::Int(_)
            | Token::IntMinMagnitude
            | Token::Float(_)
            | Token::Str(_)
            | Token::Bytes(_)
            | Token::RawStr(_)
            | Token::Ident(_)
            | Token::Fn
            | Token::Return
            | Token::If
            | Token::Else
            | Token::Elif
            | Token::For
            | Token::While
            | Token::In
            | Token::Break
            | Token::Continue
            | Token::Struct
            | Token::Enum
            | Token::Protocol
            | Token::Type
            | Token::Match
            | Token::Recover
            | Token::Defer
            | Token::Assert
            | Token::Test
            | Token::Spawn
            | Token::Parallel
            | Token::Wait
            | Token::Yield
            | Token::Import
            | Token::Extern
            | Token::Native
            | Token::From
            | Token::As
            | Token::Const
            | Token::And
            | Token::Or
            | Token::Not
            | Token::True
            | Token::False
            | Token::NoneKw
            | Token::SelfKw
            | Token::Where
            | Token::Plus
            | Token::Minus
            | Token::Star
            | Token::Slash
            | Token::Percent
            | Token::EqEq
            | Token::NotEq
            | Token::Lt
            | Token::LtEq
            | Token::Gt
            | Token::GtEq
            | Token::Arrow
            | Token::Question
            | Token::QuestionDot
            | Token::QuestionQuestion
            | Token::Bang
            | Token::Amp
            | Token::Caret
            | Token::BitOr
            | Token::Shl
            | Token::Shr
            | Token::LParen
            | Token::RParen
            | Token::LBracket
            | Token::RBracket
            | Token::LBrace
            | Token::RBrace
            | Token::Comma
            | Token::Colon
            | Token::Dot
            | Token::DotDot
            | Token::DotDotEq
            | Token::DotDotDot
            | Token::Newline
            | Token::BlockOpen
            | Token::BlockClose
            | Token::At
            | Token::Dollar
            | Token::Eof => return Ok(StmtKind::Expr(expr)),
        };
        // only an assignable place — a name, field, or index — can be on the left of `= += -=`
        if !expr.kind.is_place(false) {
            return Err(ParseError {
                message: "invalid assignment target".to_string(),
                span: expr.span,
            });
        }
        self.advance(); // the assignment operator
        let value = if matches!(op, AssignOp::Eq) {
            self.parse_value_list(ValueSite::Assign)?.0
        } else {
            self.parse_expr()?
        };
        self.reject_else_guard()?;
        Ok(StmtKind::Assign {
            target: expr,
            op,
            value,
        })
    }

    fn parse_return(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Return)?;
        // a bare `return` ends the line — no value
        if self.at_line_end() {
            Ok(StmtKind::Return(None))
        } else {
            let (value, _) = self.parse_value_list(ValueSite::Return)?;
            self.reject_else_guard()?;
            Ok(StmtKind::Return(Some(value)))
        }
    }

    /// `yield <expr>` — always carries a value (unlike `return`). Generator syntax (VM-only; shipped).
    fn parse_yield(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Yield)?;
        let (value, _) = self.parse_value_list(ValueSite::Yield)?;
        Ok(StmtKind::Yield(value))
    }

    /// `assert <cond>` or `assert <cond>, <msg>` — line-oriented (the caller requires a stmt end).
    fn parse_assert(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Assert)?;
        let (cond, source) = self.with_source(Self::parse_expr)?;
        let msg = if self.eat(&Token::Comma) {
            Some(self.parse_expr()?)
        } else {
            None
        };
        Ok(StmtKind::Assert {
            cond,
            msg,
            source: source.map(Box::new),
        })
    }

    /// `defer` block (form 2) or `defer <call>` (form 1), the two forms of `spawn`: form 1 is
    /// line-oriented (terminated here); form 2 is compound (it ends at its block).
    fn parse_defer(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Defer)?;
        if matches!(self.peek(), Token::Colon | Token::BlockOpen) {
            let body = self.parse_block()?;
            return Ok(StmtKind::Defer(DeferTarget::Block(body)));
        }
        Ok(StmtKind::Defer(DeferTarget::Call(
            self.parse_task_call("defer")?,
        )))
    }

    /// The call of a `spawn <call>` / `defer <call>` statement, terminated here. Any other
    /// expression is the one not-a-call error, the same for both keywords.
    fn parse_task_call(&mut self, kw: &str) -> PResult<Expr> {
        let expr = self.parse_expr()?;
        if !matches!(expr.kind, ExprKind::Call { .. }) {
            return Err(ParseError {
                message: format!(
                    "{kw} requires a function or method call (`{kw} f(x)`) or a block (`{kw} {{ … }}`)"
                ),
                span: expr.span,
            });
        }
        self.expect_stmt_end()?;
        Ok(expr)
    }

    /// `parallel` — a nursery whose body is a block, or `:` and one expression.
    fn parse_parallel(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Parallel)?;
        let body = self.parse_block()?;
        Ok(StmtKind::Parallel { body })
    }

    /// `spawn { … }`.
    fn parse_spawn(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Spawn)?;
        let body = self.parse_block()?;
        Ok(StmtKind::Spawn(SpawnTarget::Block(body)))
    }

    /// `spawn <call>`. A simple statement, terminated here.
    fn parse_spawn_call(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Spawn)?;
        Ok(StmtKind::Spawn(SpawnTarget::Call(
            self.parse_task_call("spawn")?,
        )))
    }

    /// `wait` — Chezzi's `select` (see [`StmtKind::Wait`]). Arms `<target> (:=|=)
    /// <chan>.recv(): <body>` and `<chan>.send(v): <body>`, with an optional non-blocking `else`
    /// that must be the last arm. Any other arm head is a parse error (`wait_arm_call`).
    /// The body may be a block. A recv or send arm takes an optional guard `if <expr>` before it; `else` takes none.
    fn parse_wait(&mut self) -> PResult<StmtKind> {
        self.expect(&Token::Wait)?;
        self.open_block()?;
        let mut arms = Vec::new();
        let mut else_block = None;
        self.skip_newlines();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            if self.check(&Token::Else) {
                self.advance();
                else_block = Some(self.parse_block()?);
                self.expect_stmt_end()?;
                self.skip_newlines();
                if !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
                    return Err(self.err("`else` must be the last arm of a `wait`".to_string()));
                }
                break;
            }
            let arm_span = self.cur_span();
            let mut assign_first: Option<Stmt> = None;
            // `a := ch.recv()`, `_ := …`: the one binding-target parse. A tuple target is
            // rejected: the arm binds one `T!RecvError`, which no tuple pattern unpacks (D2).
            let kind = if let Some(target) = self.try_parse_walrus_target()? {
                if matches!(target, Pattern::Tuple(_)) {
                    return Err(ParseError {
                        message: WAIT_TUPLE_TARGET.to_string(),
                        span: arm_span,
                    });
                }
                WaitArmKind::Recv {
                    target,
                    chan: self.parse_recv_chan()?,
                }
            } else {
                self.parse_wait_arm_head(arm_span, &mut assign_first)?
            };
            let guard = if self.eat(&Token::If) {
                Some(self.parse_expr()?)
            } else {
                None
            };
            let mut body = self.parse_block()?;
            self.expect_stmt_end()?;
            if let Some(stmt) = assign_first {
                body.insert(0, stmt);
            }
            arms.push(WaitArm {
                kind,
                guard,
                body,
                span: arm_span,
            });
            self.skip_newlines();
        }
        self.expect(&Token::BlockClose)?;
        if arms.is_empty() {
            return Err(self.err("`wait` needs at least one `recv` or `send` arm".to_string()));
        }
        Ok(StmtKind::Wait { arms, else_block })
    }

    /// A wait arm whose head is an expression: a `:=` with a target that is not a name list (the
    /// error path, `bind_target_error` reports it), a `=` recv arm (`y = ch.recv():`; a tuple of
    /// places is rejected, D2), or a bare send arm (`ch.send(v)`).
    /// A `=` arm binds a fresh `$waitN` and sets `assign_first` to the assignment `lhs = $waitN`
    /// for the arm body's first statement (TICKET-227), so the assigned value has a node (it can
    /// wrap into a carrier target like any assignment).
    fn parse_wait_arm_head(
        &mut self,
        arm_span: Span,
        assign_first: &mut Option<Stmt>,
    ) -> PResult<WaitArmKind> {
        let mut lhs = self.parse_expr()?;
        let mut listed = false;
        if self.peek() == &Token::Comma {
            let list_span = lhs.span;
            let (places, _) =
                self.comma_tail(lhs, &[Token::Assign, Token::Walrus], Self::parse_expr)?;
            lhs = Expr {
                id: crate::ast::NodeId::fresh(),
                kind: ExprKind::Tuple(places),
                span: list_span,
            };
            listed = true;
        }
        let lhs_span = lhs.span;
        if self.eat_in_line(&Token::Walrus) {
            // `try_parse_walrus_target` took every valid `:=` target, so this branch only reports.
            return Err(
                self.bind_target_error(lhs, "left side of ':=' in a wait arm must be a name")
            );
        }
        if !self.eat_in_line(&Token::Assign) {
            // Bare expr, no `:=`/`=` — a send arm.
            let (chan, [value]) = wait_arm_call(lhs, "send")?;
            return Ok(WaitArmKind::Send { chan, value });
        }
        let target = if lhs.is_blank() {
            Pattern::Wildcard
        } else if listed && lhs.kind.is_place(listed) {
            return Err(ParseError {
                message: WAIT_TUPLE_TARGET.to_string(),
                span: lhs_span,
            });
        } else if lhs.kind.is_place(listed) {
            let id = crate::ast::NodeId::fresh();
            let tmp = format!("$wait{}", id.0);
            let value = Expr {
                id: crate::ast::NodeId::fresh(),
                kind: ExprKind::Ident(tmp.clone()),
                span: lhs_span,
            };
            *assign_first = Some(Stmt {
                kind: StmtKind::Assign {
                    target: lhs,
                    op: AssignOp::Eq,
                    value,
                },
                span: arm_span,
            });
            Pattern::Ident(tmp, lhs_span, crate::ast::NodeId::fresh())
        } else {
            return Err(ParseError {
                message: "invalid assignment target".to_string(),
                span: lhs_span,
            });
        };
        Ok(WaitArmKind::Recv {
            target,
            chan: self.parse_recv_chan()?,
        })
    }

    /// The RHS of a recv `wait` arm: a bare `<chan>.recv()` (no args). Returns the channel expr.
    fn parse_recv_chan(&mut self) -> PResult<Expr> {
        let rhs = self.parse_expr()?;
        let (chan, []) = wait_arm_call(rhs, "recv")?;
        Ok(chan)
    }

    fn parse_import(&mut self) -> PResult<Import> {
        self.expect(&Token::Import)?;
        if self.rest_of_line_has(&Token::From) {
            // `import n1[, n2 as a], … from [.]a.b.c`
            let mut names = Vec::new();
            // BOUND-NAME spans, parallel to `names`: the `as` alias token when present, else the
            // member token. Diagnostic-only (decl-site hover); equality-neutral on `Import`.
            let mut name_spans = Vec::new();
            let mut member_spans = Vec::new();
            loop {
                let member_span = self.cur_span();
                let name = if self.native_enums.is_empty() {
                    self.expect_ident()?
                } else {
                    self.expect_ident_or_none()?
                };
                let (alias, bound_span) = if self.eat(&Token::As) {
                    let alias_span = self.cur_span();
                    (Some(self.expect_ident()?), alias_span)
                } else {
                    (None, member_span)
                };
                names.push((name, alias));
                name_spans.push(bound_span);
                member_spans.push(member_span);
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
            self.expect(&Token::From)?;
            let (path, relative, _) = self.parse_import_path()?;
            Ok(Import::From {
                path,
                relative,
                names,
                name_spans,
                member_spans,
            })
        } else {
            // `import [.]a.b.c [as alias]`
            let (path, relative, last_seg_span) = self.parse_import_path()?;
            let (alias, name_span) = if self.eat(&Token::As) {
                let alias_span = self.cur_span();
                (Some(self.expect_ident()?), alias_span)
            } else {
                (None, last_seg_span)
            };
            Ok(Import::Module {
                path,
                relative,
                alias,
                name_span,
            })
        }
    }

    /// The module path of an import, its [`Import::Module::relative`], and the span of its last
    /// segment (see [`Self::parse_dotted_path`]).
    fn parse_import_path(&mut self) -> PResult<(Vec<String>, Option<usize>, Span)> {
        if self.check(&Token::DotDot) || self.check(&Token::DotDotDot) {
            return Err(ParseError {
                message: "an import cannot start from a parent directory; write the path from the \
                          project root"
                    .to_string(),
                span: self.cur_span(),
            });
        }
        let relative = self.eat(&Token::Dot).then_some(0);
        let (path, last_span) = self.parse_dotted_path()?;
        Ok((path, relative, last_span))
    }

    /// The path, and the source span of its LAST segment token: the bound name of a whole-module
    /// import when there is no `as` alias (`math` in `import std.math`). Diagnostic-only (the LSP
    /// records a decl-site hover there); the span is equality-neutral.
    fn parse_dotted_path(&mut self) -> PResult<(Vec<String>, Span)> {
        let mut last_span = self.cur_span();
        let mut path = vec![self.expect_path_segment()?];
        while self.eat(&Token::Dot) {
            last_span = self.cur_span();
            path.push(self.expect_path_segment()?);
        }
        Ok((path, last_span))
    }

    /// A module-path segment: an identifier.
    fn expect_path_segment(&mut self) -> PResult<String> {
        self.expect_ident()
    }

    // ----- blocks -----
}

/// Does this function body contain a `yield` that belongs to *this* function? Recurses through
/// compound statements' sub-blocks but deliberately does NOT descend into a nested `fn`
/// definition (its yields are its own) nor into closure expressions (a closure is an expression,
/// so it is never reached by this statement-only walk — a `yield` inside one stays invisible here
/// and is later flagged by the checker as "yield outside a generator").
pub fn body_contains_yield(block: &Block) -> bool {
    block.iter().any(stmt_contains_yield)
}

fn stmt_contains_yield(s: &Stmt) -> bool {
    if matches!(s.kind, StmtKind::Yield(_)) {
        return true;
    }
    let mut blocks = Vec::new();
    stmt_blocks(s, &mut blocks);
    blocks.iter().any(|b| body_contains_yield(b))
}
