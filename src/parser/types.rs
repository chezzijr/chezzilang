//! Parser: blocks and layout, types and type postfixes.
//! Split out of `src/parser/mod.rs`. `super::*` is the parent module.

use super::expr::infix_op;
use super::pattern::is_compound_assign;
use super::*;
use crate::lexer::{Span, Token, ends_operand};

impl Parser {
    /// A body: a `{ … }` block of statements, or `:` and one expression.
    pub(super) fn parse_block(&mut self) -> PResult<Block> {
        if self.check(&Token::Colon) {
            return Ok(vec![self.parse_colon_body(ValueSite::Stmt)?]);
        }
        self.open_block()?;
        self.parse_block_rest()
    }

    /// The statements of a block whose `{` has just been consumed, and its `}`.
    pub(super) fn parse_block_rest(&mut self) -> PResult<Block> {
        let stmts = self.parse_block_stmts()?;
        self.expect(&Token::BlockClose)?;
        Ok(stmts)
    }

    /// The statements up to a block's `}`, each ended by its line.
    pub(super) fn parse_block_stmts(&mut self) -> PResult<Block> {
        let mut stmts = Vec::new();
        while !self.check(&Token::BlockClose) && !self.check(&Token::Eof) {
            stmts.push(self.parse_stmt()?);
            self.expect_stmt_end()?;
            self.skip_newlines();
        }
        Ok(stmts)
    }

    /// `:` and the one expression after it, as the body's expression statement. A statement there
    /// needs a block, and a line end there is the block form of older Chezzi: each has its message.
    pub(super) fn parse_colon_body(&mut self, site: ValueSite) -> PResult<Stmt> {
        self.expect(&Token::Colon)?;
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("statement nested too deeply".to_string()));
        }
        let (span, start) = (self.cur_span(), self.cur_start());
        let value = self.parse_colon_value(site)?;
        self.note_stmt(span, start);
        self.depth -= 1;
        Ok(Stmt {
            kind: StmtKind::Expr(value),
            span,
        })
    }

    /// The expression after a body's `:`, whose `:` has just been consumed.
    pub(super) fn parse_colon_value(&mut self, site: ValueSite) -> PResult<Expr> {
        self.reject_block_after_colon(site)?;
        let first = &self.toks[self.pos];
        let needs_block = |span| ParseError {
            message: COLON_STATEMENT.to_string(),
            span,
        };
        let span = first.span;
        if Self::starts_statement(&first.kind, self.peek_at(1)) {
            return Err(needs_block(span));
        }
        self.reject_item()?;
        let value = self.parse_value(site)?;
        // `x = 1`, `x := 1`, `x: int = 1`, `x += 1`, `a, b = b, a`
        if self.at_assignment(site) {
            return Err(needs_block(span));
        }
        Ok(value)
    }

    /// A block where the `:` just consumed takes one expression: the indented body of older Chezzi, or
    /// a `{ … }` of statements. The error is at the `:`.
    pub(super) fn reject_block_after_colon(&self, site: ValueSite) -> PResult<()> {
        let first = &self.toks[self.pos];
        let message = if first.kind == Token::Newline
            || (first.indent.is_some() && Self::starts_statement(&first.kind, self.peek_at(1)))
        {
            COLON_BLOCK
        } else if self.braces_hold_statements() {
            // a value arm takes no block, so there it does not help to remove the `:`
            if site == ValueSite::MatchArm {
                VALUE_ARM_BLOCK
            } else {
                COLON_AND_BRACE
            }
        } else {
            return Ok(());
        };
        Err(ParseError {
            message: message.to_string(),
            span: self.toks[self.pos - 1].span,
        })
    }

    /// Does the literal `{` at the cursor, right after a body's `:`, hold statements? It does when its
    /// first entry starts or assigns as a statement does, and also when that entry stands below the `{`
    /// and is no `key: value`: so a set after a `:` starts on the line of its `{`.
    fn braces_hold_statements(&self) -> bool {
        let first = self.peek_at(1);
        if !self.check(&Token::LBrace) || matches!(first, Token::RBrace | Token::Eof) {
            return false;
        }
        let body = &self.toks[self.pos + 1..];
        let below = body[0].span.line > self.cur_span().line;
        if Self::starts_statement(first, self.peek_at(2))
            || (below && matches!(first, Token::If | Token::Match | Token::Recover))
        {
            return true;
        }
        let mut depth = 0usize;
        let mut pair = false;
        for (i, tok) in body.iter().enumerate() {
            if depth == 0
                && i > 0
                && tok.indent.is_some()
                && ends_operand(&body[i - 1].kind, true)
                && !Self::continues_operand(&tok.kind)
            {
                break;
            }
            match tok.kind.lexeme() {
                Some("(" | "[" | "{") => depth += 1,
                Some(")" | "]" | "}") if depth == 0 => break,
                Some(")" | "]" | "}") => depth -= 1,
                Some(":") if depth == 0 => pair = true,
                Some(":=" | "=") if depth == 0 => return true,
                Some(_) if depth == 0 && is_compound_assign(&tok.kind) => return true,
                Some(_) | None => {}
            }
        }
        below && !pair
    }

    /// Can `tok`, at the start of a line in a literal, belong to the operand that ends the line above?
    fn continues_operand(tok: &Token) -> bool {
        infix_op(tok).is_some()
            || matches!(
                tok,
                Token::Dot
                    | Token::QuestionDot
                    | Token::Question
                    | Token::Bang
                    | Token::LParen
                    | Token::LBracket
                    | Token::Colon
            )
    }

    /// Consume the `{` of a block.
    pub(super) fn open_block(&mut self) -> PResult<()> {
        if self.check(&Token::Colon) {
            return Err(self.err(COLON_BLOCK.to_string()));
        }
        self.expect(&Token::BlockOpen)?;
        Ok(())
    }

    // ----- types -----

    /// One parameter slot of a `fn(...)` TYPE, with an OPTIONAL Swift-style label: `name: T` yields
    /// `(Some("name"), Some(T), No)`; a bare `T` yields `(None, Some(T), No)`. A label is an `IDENT`
    /// IMMEDIATELY followed by `:` — disambiguated by lookahead so a bare qualified/generic type head
    /// (`m.Type` = `IDENT Dot`, `List[int]` = `IDENT LBracket`) is never mistaken for a label.
    /// A variadic slot is `...T` or `...name: T` (`Pack`); a bare `...` (a C vararg, no type) yields
    /// `(None, None, C)`.
    fn parse_fn_type_param(&mut self) -> PResult<(Option<String>, Option<Type>, Variadic)> {
        if self.eat(&Token::DotDotDot) {
            if self.check(&Token::Comma) || self.check(&Token::RParen) {
                return Ok((None, None, Variadic::C));
            }
            let (label, ty) = self.parse_labeled_type()?;
            return Ok((label, Some(ty), Variadic::Pack));
        }
        let (label, ty) = self.parse_labeled_type()?;
        Ok((label, Some(ty), Variadic::No))
    }

    /// `name: T` or a bare `T`.
    fn parse_labeled_type(&mut self) -> PResult<(Option<String>, Type)> {
        if matches!(self.peek(), Token::Ident(_)) && *self.peek_at(1) == Token::Colon {
            let label = self.expect_ident()?;
            self.expect(&Token::Colon)?;
            let ty = self.parse_type()?;
            Ok((Some(label), ty))
        } else {
            Ok((None, self.parse_type()?))
        }
    }

    /// One type, with its own **fold scope**: `parse_type_postfix` is the parser's THIRD iterative
    /// fold loop (`T?!?…` wraps a `Type::Generic` around the tree it already built), and like the two
    /// expression loops it must be charged against [`MAX_AST_DEPTH`] — a recursion counter never sees
    /// it. Reset before the children so sibling type arguments cost the depth of the DEEPEST one
    /// rather than their sum, `max`-combined into the caller on the way out, so a postfix chain
    /// stacked on an already-deep type pays for both. Measured before this: `fn f(x: int` + `?!` ×
    /// 350 000 + `)` reached `chezzi check` and SIGABRTed with `fatal runtime error: stack overflow`
    /// (both `b1307258` and `dfdc7a1b`); it is now a clean `type nested too deeply`.
    pub(super) fn parse_type(&mut self) -> PResult<Type> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("type nested too deeply".to_string()));
        }
        let outer_fold = self.fold_depth;
        self.fold_depth = 0;
        let ty = self.parse_type_body()?;
        self.fold_depth = outer_fold.max(self.fold_depth);
        self.depth -= 1;
        Ok(ty)
    }

    /// [`Self::parse_type`]'s body — everything but the depth/fold bookkeeping.
    fn parse_type_body(&mut self) -> PResult<Type> {
        // `fn(T1, …) -> R` — a function type in type position; with no `->` it returns `()`.
        if self.eat(&Token::Fn) {
            self.expect(&Token::LParen)?;
            let mut params = Vec::new();
            let mut labels: Vec<Option<String>> = Vec::new();
            let mut variadic = Variadic::No;
            if !self.check(&Token::RParen) {
                loop {
                    if variadic != Variadic::No {
                        return Err(self.err(
                            "a variadic parameter must be the last parameter of a function type"
                                .to_string(),
                        ));
                    }
                    let (l, t, v) = self.parse_fn_type_param()?;
                    variadic = v;
                    if let Some(t) = t {
                        labels.push(l);
                        params.push(t);
                    }
                    if !self.eat(&Token::Comma) {
                        break;
                    }
                }
            }
            self.expect(&Token::RParen)?;
            if self.eat(&Token::Arrow) {
                let ret = self.parse_type()?;
                let ty = Type::Func {
                    params,
                    ret: Box::new(ret),
                    labels,
                    variadic,
                };
                return self.parse_type_postfix(ty);
            }
            let ty = Type::Func {
                params,
                ret: Box::new(Type::Nil(Span::default())),
                labels,
                variadic,
            };
            // With no `->`, a `?` or `!` here could mark the result or the fn: ask for the one that
            // `->` does not spell.
            let postfix = if self.check(&Token::Question) {
                "?"
            } else if matches!(self.peek(), Token::Bang | Token::NotEq) {
                "!"
            } else {
                return Ok(ty);
            };
            return Err(self.err(format!(
                "a fn type before `{postfix}` needs parentheses: write `({}){postfix}`",
                crate::ast::type_source(&ty)
            )));
        }
        // `()` is the unit type; `(T)` unwraps to `T`; `(T,)` and `(T1, T2, …)` are tuple types. The
        // `?`/`!` postfix still applies.
        let open = self.cur_span();
        if self.eat(&Token::LParen) {
            if self.eat(&Token::RParen) {
                return self.parse_type_postfix(Type::Nil(open));
            }
            let first = self.parse_type()?;
            let (mut types, comma) = self.comma_tail(first, &[Token::RParen], Self::parse_type)?;
            self.expect(&Token::RParen)?;
            let mut ty = if comma {
                Type::Tuple(types)
            } else {
                types.pop().expect("one element")
            };
            ty = self.parse_type_postfix(ty)?;
            return Ok(ty);
        }
        // Prefix `!E` (and a bare `!`): `()!E`, the type of a fallible call with no value. The
        // `!` is left for `parse_type_postfix`, so both spellings are one production.
        if self.check(&Token::Bang) {
            let ty = Type::Nil(self.cur_span());
            return self.parse_type_postfix(ty);
        }
        if self.check(&Token::NoneKw) {
            let ty = self.none_type()?;
            return self.parse_type_postfix(ty);
        }
        let name_span = self.cur_span();
        let name = if self.eat(&Token::SelfKw) {
            crate::lexer::SELF_KW.to_string()
        } else {
            self.expect_ident()?
        };
        // A module-qualified type `module.Type` (mirrors how `module.func()` is reached): after the
        // first ident, a `.` introduces the type's name in the bound module. A longer path
        // (`pkg.deep.Point`) is the full path of an imported module (TICKET-175): the LAST segment is
        // the type and the rest, dot-joined, is the module. Any trailing `[args]` then belongs to the
        // qualified type (`geo.Box[int]`).
        if self.eat(&Token::Dot) {
            let mut segments = vec![name, self.expect_ident()?];
            while self.eat(&Token::Dot) {
                segments.push(self.expect_ident()?);
            }
            let member = segments.pop().unwrap_or_default();
            let name = segments.join(".");
            let args = if self.eat(&Token::LBracket) {
                let mut args = vec![self.parse_type()?];
                while self.eat(&Token::Comma) {
                    args.push(self.parse_type()?);
                }
                self.expect(&Token::RBracket)?;
                args
            } else {
                Vec::new()
            };
            let ty = Type::Qualified {
                module: name,
                name: member,
                args,
            };
            let ty = self.parse_type_postfix(ty)?;
            return Ok(ty);
        }
        let ty = if self.eat(&Token::LBracket) {
            let mut args = vec![self.parse_type()?];
            while self.eat(&Token::Comma) {
                args.push(self.parse_type()?);
            }
            self.expect(&Token::RBracket)?;
            // The head-name token's OWN span (captured before `expect_ident`) rides along for the
            // editor hover overlay; equality-neutral, never read by the engines.
            Type::Generic(name, args, name_span)
        } else {
            Type::Named {
                name,
                span: name_span,
            }
        };
        self.parse_type_postfix(ty)
    }

    /// `None` where a type stands is an error that says what to write. In a bracket that may be an
    /// index (`bracket_none`) the error waits, and the type keeps the name, which no type has.
    fn none_type(&mut self) -> PResult<Type> {
        let span = self.cur_span();
        let result = self.pos > 0 && self.toks[self.pos - 1].kind == Token::Arrow;
        self.advance();
        let mut ty = Type::Named {
            name: crate::lexer::NONE.to_string(),
            span,
        };
        let message = if self.check(&Token::Bang) {
            ty = self.parse_type()?;
            format!("leave out `None`: write `{}`", crate::ast::type_source(&ty))
        } else if self.check(&Token::NotEq) {
            "leave out `None`: write `!`".to_string()
        } else if result && !self.check(&Token::Question) {
            "leave out `-> None`: a fn with no `->` returns `()`".to_string()
        } else {
            NONE_TYPE.to_string()
        };
        let error = ParseError { message, span };
        match &mut self.bracket_none {
            Some(errors) => {
                errors.push(error);
                Ok(ty)
            }
            None => Err(error),
        }
    }

    /// The comma-separated types of a bracket after an expression, and the first error of a `None`
    /// among them. `None` when one of them is no type.
    pub(super) fn bracket_types(&mut self) -> Option<(Vec<Type>, Option<ParseError>)> {
        self.bracket_none = Some(Vec::new());
        let mut types = Vec::new();
        let read = loop {
            match self.parse_type() {
                Ok(t) => types.push(t),
                Err(_) => break false,
            }
            if !self.eat(&Token::Comma) {
                break true;
            }
        };
        let none = self.bracket_none.take().and_then(|e| e.into_iter().next());
        read.then_some((types, none))
    }

    /// Postfix shorthand on a fully-parsed base type: `T?` = Option[T], `T!` = Result[T, Error],
    /// `T!E` = Result[T, E]. Stacks left-to-right (`T?!` = Result[Option[T], Error]).
    ///
    /// Same accounting as the two expression fold loops: each iteration adds one level to a type
    /// tree the front-end walkers descend recursively, and this loop bumps neither `self.depth` nor
    /// anything else. The base type's own fold-depth is already in `self.fold_depth` (the caller
    /// [`Self::parse_type`] opened the scope), so the chain SUMS on top of it.
    /// `T?` and `T!E` name the carriers by their private spelling (`ast::private_name`): they mean
    /// the prelude's carrier whatever this module declares, and `Option`/`Result` are no names a
    /// user module sees.
    fn parse_type_postfix(&mut self, mut ty: Type) -> PResult<Type> {
        let mut chain = 0usize;
        loop {
            if self.depth + self.fold_depth + chain > MAX_AST_DEPTH {
                return Err(self.err("type nested too deeply".to_string()));
            }
            if self.eat(&Token::Question) {
                chain += 1;
                ty = Type::Generic(private_name("Option"), vec![ty], Span::default());
            } else if self.eat(&Token::Bang) {
                chain += 1;
                // An explicit error type follows only if the next token can start one; otherwise
                // `T!` defaults the error type to `Error` (resolved later by the checker).
                if matches!(
                    self.peek(),
                    Token::Ident(_) | Token::LParen | Token::Fn | Token::NoneKw | Token::SelfKw
                ) {
                    let err = self.parse_type()?;
                    ty = Type::Generic(private_name("Result"), vec![ty, err], Span::default());
                } else {
                    ty = Type::Generic(private_name("Result"), vec![ty], Span::default());
                }
            } else if self.check(&Token::NotEq) && self.bang_eq != Some(self.pos) {
                // Adjacent `!=` lexes as ONE token: `int!= 6` is `int! = 6`. The token stays; the
                // position test stops an outer postfix loop wrapping a second time.
                chain += 1;
                self.bang_eq = Some(self.pos);
                ty = Type::Generic(private_name("Result"), vec![ty], Span::default());
                break;
            } else {
                break;
            }
        }
        self.fold_depth += chain;
        Ok(ty)
    }

    // ----- expressions (Pratt) -----
}
