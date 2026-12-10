//! Parser: the macro surface — attributes (`@macro`, `@generated_by(m)`), `@quote:` bodies,
//! `$(…)` / `$(xs...)` / `$name` holes and `@name(…)` expression calls.
//! M1 parses the shape only: nothing here is resolved, expanded or lowered.
//! `super::*` is the parent module.

use super::*;
use crate::ast::{Attr, ExprKind, Quote};
use crate::lexer::Token;

impl Parser {
    /// The token index just past the `@name` / `@name(args)` attribute at the cursor, when that
    /// attribute ends its line (the next token is a line end). `None` when the cursor is not an
    /// attribute or the `@…` runs on into an expression.
    ///
    /// Line-scoped by design: `@quote:` has a `:` next and `@twice(1 + 2)` continues an expression,
    /// so neither is mistaken for an attribute.
    fn attribute_end_at(&self, start: usize) -> Option<usize> {
        let kind_at = |i: usize| self.toks.get(i).map(|t| &t.kind);
        if kind_at(start) != Some(&Token::At)
            || !matches!(kind_at(start + 1), Some(Token::Ident(_)))
        {
            return None;
        }
        let mut i = start + 2;
        // A protocol-owned name is `@Protocol.attr` (one dot; `parse_attrs` refuses a second). The
        // scan accepts the dot run so the caller's error can name the rule, and so an attribute run
        // before a `struct`/`enum` is recognised at all.
        while kind_at(i) == Some(&Token::Dot) && matches!(kind_at(i + 1), Some(Token::Ident(_))) {
            i += 2;
        }
        if kind_at(i) == Some(&Token::LParen) {
            let mut depth = 0usize;
            loop {
                match kind_at(i) {
                    Some(Token::LParen) => depth += 1,
                    Some(Token::RParen) => {
                        depth -= 1;
                        i += 1;
                        if depth == 0 {
                            break;
                        }
                        continue;
                    }
                    // An attribute's arguments stay on one line.
                    Some(Token::Newline | Token::Indent | Token::Dedent | Token::Eof) | None => {
                        return None;
                    }
                    Some(_) => {}
                }
                i += 1;
            }
        }
        match kind_at(i) {
            Some(Token::Newline | Token::Dedent | Token::Eof) => Some(i),
            _ => None,
        }
    }

    /// Is the cursor on a line-scoped attribute? Used where only attributes can start a line
    /// (struct field, enum variant, protocol member).
    pub(super) fn at_attribute(&self) -> bool {
        self.attribute_end_at(self.pos).is_some()
    }

    /// Is the cursor on a RUN of attributes that decorates a module-level declaration? At module
    /// level an `@name(…)` line can also be a macro-call statement, so the token after the last
    /// attribute line must start a declaration. The declaration set is [`Self::item_keyword`]'s
    /// (the one owner of "top-level declaration"), plus `fn`: a nested `fn` is a statement, but at
    /// module level it is also an item with attributes.
    pub(super) fn at_item_attribute(&self) -> bool {
        let mut i = self.pos;
        while let Some(end) = self.attribute_end_at(i) {
            i = end;
            while matches!(self.toks.get(i).map(|t| &t.kind), Some(Token::Newline)) {
                i += 1;
            }
        }
        if i == self.pos {
            return false;
        }
        self.toks
            .get(i)
            .is_some_and(|t| t.kind == Token::Fn || Self::item_keyword(&t.kind).is_some())
    }

    /// Parse the run of attributes at the cursor. Each is `@name` or `@name(args…)` followed by a
    /// line end. A name may carry ONE dot (`@Schema.rename`): the prefix names the protocol that
    /// owns the attribute, and the expander checks the type lists it. The caller attaches them to
    /// the declaration that follows.
    pub(super) fn parse_attrs(&mut self) -> PResult<Vec<Attr>> {
        let mut attrs = Vec::new();
        while self.at_attribute() {
            let span = self.cur_span();
            self.advance(); // the `@`
            let name_span = self.cur_span();
            let mut name = self.expect_ident()?;
            if self.eat(&Token::Dot) {
                name.push('.');
                let member = self.expect_ident()?;
                name.push_str(&member);
                if self.check(&Token::Dot) {
                    return Err(self.err(
                        "an attribute name takes at most one `.` (`@Protocol.attr`)".to_string(),
                    ));
                }
            }
            let mut args = Vec::new();
            if self.eat(&Token::LParen) {
                if !self.check(&Token::RParen) {
                    loop {
                        args.push(self.parse_expr()?);
                        if !self.eat(&Token::Comma) {
                            break;
                        }
                    }
                }
                self.expect(&Token::RParen)?;
            }
            attrs.push(Attr {
                name,
                name_span,
                args,
                span,
            });
            self.skip_newlines();
        }
        Ok(attrs)
    }

    /// The `@…` at the cursor, already consumed by `parse_primary`. `@quote:` opens a quote;
    /// `@name(args…)` is a macro call.
    pub(super) fn parse_macro_or_quote(&mut self, span: Span) -> PResult<ExprKind> {
        let name_span = self.cur_span();
        let name = self.expect_ident()?;
        if name == crate::lexer::QUOTE_KW {
            if self.quote_depth > 0 {
                return Err(ParseError {
                    message: "nested @quote blocks are not supported".to_string(),
                    span,
                });
            }
            let body = self.parse_quote_body(span)?;
            return Ok(ExprKind::Quote(Box::new(body)));
        }
        self.expect(&Token::LParen)?;
        let mut args = Vec::new();
        if !self.check(&Token::RParen) {
            loop {
                args.push(self.parse_expr()?);
                if !self.eat(&Token::Comma) {
                    break;
                }
            }
        }
        self.expect(&Token::RParen)?;
        Ok(ExprKind::MacroCall {
            name,
            name_span,
            args,
        })
    }

    /// The body of `@quote:`, with the `:` current. Enters quote mode for the duration, so `$(…)`
    /// and `$name` holes are legal and a nested quote is rejected. The body is a statement list: an
    /// inline quote is its one expression statement, an indented quote is the member shorthands the
    /// statement grammar can spell (a nested `fn`; field/item members arrive with M2's grammar).
    fn parse_quote_body(&mut self, span: Span) -> PResult<Quote> {
        self.quote_depth += 1;
        let body = self.parse_block();
        self.quote_depth -= 1;
        Ok(Quote { body: body?, span })
    }

    /// The `$…` at the cursor, already consumed by `parse_primary`: `$(expr)`, `$(xs...)`, or the
    /// `$name` sugar. A `$` outside a quote is an error on the `$`.
    pub(super) fn parse_quote_hole(&mut self, span: Span) -> PResult<ExprKind> {
        if self.quote_depth == 0 {
            return Err(ParseError {
                message: "a `$` hole is only allowed inside an `@quote:` body".to_string(),
                span,
            });
        }
        let (expr, spread) = if self.check(&Token::LParen) {
            self.advance();
            let expr = self.parse_expr()?;
            let spread = self.eat(&Token::DotDotDot);
            self.expect(&Token::RParen)?;
            (expr, spread)
        } else {
            let name_span = self.cur_span();
            let name = self.expect_ident()?;
            (
                Expr {
                    id: crate::ast::NodeId::fresh(),
                    kind: ExprKind::Ident(name),
                    span: name_span,
                },
                false,
            )
        };
        Ok(ExprKind::Hole {
            expr: Box::new(expr),
            spread,
        })
    }
}
