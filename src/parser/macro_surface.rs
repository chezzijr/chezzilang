//! Parser: the macro surface — attributes (`@macro`, `@generated_by(m)`), `@quote` bodies,
//! `$(…)` / `$(xs...)` / `$name` holes and `@name(…)` expression calls.
//! M1 parses the shape only: nothing here is resolved, expanded or lowered.
//! `super::*` is the parent module.

use super::*;
use crate::ast::{Attr, ExprKind, NodeId, Quote, SourceText, TextRange};
use crate::lexer::Token;

/// What the parser read inside the open fragments whose source text it keeps
/// ([`Parser::with_source`]). The ranges index the module's source here.
#[derive(Default)]
pub(super) struct Recorded {
    /// How many fragments are open. Nothing is recorded at 0.
    open: usize,
    holes: Vec<TextRange>,
    nodes: Vec<(NodeId, TextRange)>,
    stmts: Vec<(Span, TextRange)>,
}

impl Parser {
    /// The token index just past the `@name` / `@name(args)` attribute at the cursor, when that
    /// attribute ends its line (the next token is a line end). `None` when the cursor is not an
    /// attribute or the `@…` runs on into an expression.
    ///
    /// Line-scoped by design: `@quote` has a `:` or a `{` next and `@twice(1 + 2)` continues an expression,
    /// so neither is mistaken for an attribute.
    fn attribute_end_at(&self, start: usize) -> Option<usize> {
        let kind_at = |i: usize| self.toks.get(i).map(|t| &t.kind);
        if kind_at(start) != Some(&Token::At)
            || !matches!(kind_at(start + 1), Some(Token::Ident(_)))
        {
            return None;
        }
        let mut i = start + 2;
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
                    Some(Token::Newline | Token::Eof) | None => {
                        return None;
                    }
                    Some(_) => {}
                }
                i += 1;
            }
        }
        match kind_at(i) {
            Some(Token::Newline | Token::Eof) => Some(i),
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
    /// (the one owner of "top-level declaration"), plus `fn` and `test`: a nested one is a statement,
    /// but at module level it is also an item (which takes attributes only as a `fn`).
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
        self.toks.get(i).is_some_and(|t| {
            matches!(t.kind, Token::Fn | Token::Test) || Self::item_keyword(&t.kind).is_some()
        })
    }

    /// Parse the run of attributes at the cursor. Each is `@name` or `@name(args…)` followed by a
    /// line end. The name is one identifier: every `@name` is a macro call, so it carries no
    /// namespace. The caller attaches them to the declaration that follows.
    pub(super) fn parse_attrs(&mut self) -> PResult<Vec<Attr>> {
        let mut attrs = Vec::new();
        while self.at_attribute() {
            let span = self.cur_span();
            self.advance(); // the `@`
            let name_span = self.cur_span();
            let name = self.expect_ident()?;
            let mut args = Vec::new();
            let mut arg_sources = Vec::new();
            if self.eat(&Token::LParen) {
                if !self.check(&Token::RParen) {
                    loop {
                        let (arg, source) = self.with_source(Self::parse_expr)?;
                        args.push(arg);
                        arg_sources.extend(source);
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
                arg_sources,
                span,
            });
            self.skip_newlines();
        }
        Ok(attrs)
    }

    /// The `@…` at the cursor, already consumed by `parse_primary`. `@quote` opens a quote;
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
        let mut arg_sources = Vec::new();
        if !self.check(&Token::RParen) {
            loop {
                let (arg, source) = self.with_source(Self::parse_expr)?;
                args.push(arg);
                arg_sources.extend(source);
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
            arg_sources,
        })
    }

    /// The body of `@quote`, a `{ … }` block or `:` and one expression, with its `{` or `:` current.
    /// Enters quote mode for the duration, so `$(…)` and `$name` holes are legal and a nested quote
    /// is rejected. The body is a statement list: the expression form is its one expression
    /// statement, a block is the member shorthands the statement grammar can spell (a nested `fn`;
    /// field/item members arrive with M2's grammar).
    fn parse_quote_body(&mut self, span: Span) -> PResult<Quote> {
        self.quote_depth += 1;
        let body = if self.eat(&Token::Colon) {
            self.with_source(|p| {
                let (at, start) = (p.cur_span(), p.cur_start());
                let value = p.parse_colon_value(ValueSite::Stmt)?;
                p.note_stmt(at, start);
                Ok(vec![Stmt {
                    kind: StmtKind::Expr(value),
                    span: at,
                }])
            })
        } else {
            self.open_block()?;
            let body = self.with_block_source(Self::parse_block_stmts);
            if body.is_ok() {
                self.expect(&Token::BlockClose)?;
            }
            body
        };
        self.quote_depth -= 1;
        let (body, source) = body?;
        Ok(Quote {
            body,
            span,
            source,
            written: true,
        })
    }

    /// The char index where the current token starts.
    pub(super) fn cur_start(&self) -> u32 {
        self.toks[self.pos].start
    }

    /// The char index after the last token read that has text.
    fn read_end(&self) -> u32 {
        let read = self.toks[..self.pos].iter().rev();
        read.skip_while(|t| t.is_layout())
            .map(|t| t.end)
            .next()
            .unwrap_or(0)
    }

    /// Record that the expression `id` runs from char `start` to the last token read. A second call
    /// with the same id widens it: `(e)` is `e`.
    pub(super) fn note_expr(&mut self, id: NodeId, start: u32) {
        if self.recorded.open == 0 {
            return;
        }
        let range = (start, self.read_end());
        match self.recorded.nodes.last_mut() {
            Some((last, at)) if last.0 == id.0 => *at = range,
            _ => self.recorded.nodes.push((id, range)),
        }
    }

    /// [`Self::note_expr`] for an expression that starts where its first operand `first` does.
    pub(super) fn note_expr_from(&mut self, id: NodeId, first: NodeId) {
        let nodes = self.recorded.nodes.iter().rev();
        if let Some(&(_, (start, _))) = nodes.into_iter().find(|(n, _)| n.0 == first.0) {
            self.note_expr(id, start);
        }
    }

    /// Record that the statement at `span` runs from char `start` to the last token read.
    pub(super) fn note_stmt(&mut self, span: Span, start: u32) {
        if self.recorded.open > 0 {
            let range = (start, self.read_end());
            self.recorded.stmts.push((span, range));
        }
    }

    /// Run `parse` and return its result with the source text it read; no text when the parser has
    /// tokens only.
    pub(super) fn with_source<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> PResult<T>,
    ) -> PResult<(T, Option<SourceText>)> {
        self.with_text(false, parse)
    }

    /// [`Self::with_source`] for the lines of a block: the indentation they share is no part of the
    /// text.
    pub(super) fn with_block_source<T>(
        &mut self,
        parse: impl FnOnce(&mut Self) -> PResult<T>,
    ) -> PResult<(T, Option<SourceText>)> {
        self.with_text(true, parse)
    }

    fn with_text<T>(
        &mut self,
        lines: bool,
        parse: impl FnOnce(&mut Self) -> PResult<T>,
    ) -> PResult<(T, Option<SourceText>)> {
        if self.source.is_none() {
            return Ok((parse(self)?, None));
        }
        let first = self.pos;
        let r = &mut self.recorded;
        r.open += 1;
        let marks = (r.holes.len(), r.nodes.len(), r.stmts.len());
        let result = parse(self);
        self.recorded.open -= 1;
        let source = match &result {
            Ok(_) => self.cut_source(first, lines, marks),
            Err(_) => None,
        };
        if self.recorded.open == 0 {
            self.recorded = Recorded::default();
        }
        Ok((result?, source))
    }

    /// The text of the tokens from `first` to the cursor, with what was recorded since `marks`.
    fn cut_source(
        &self,
        first: usize,
        lines: bool,
        marks: (usize, usize, usize),
    ) -> Option<SourceText> {
        let chars = self.source.as_ref()?;
        let toks = &self.toks[first..self.pos];
        let lead = toks.iter().find(|t| !t.is_layout())?;
        let (start, end) = (lead.start as usize, self.read_end() as usize);
        let width = lead.indent.filter(|_| lines).unwrap_or(0) as usize;
        let mut text = String::with_capacity(end - start);
        // Each cut: the first char kept after it, and how many chars all cuts so far removed.
        let mut cuts: Vec<(usize, usize)> = Vec::new();
        let mut i = start;
        while i < end {
            text.push(chars[i]);
            i += 1;
            if chars[i - 1] != '\n' || width == 0 {
                continue;
            }
            // A line that starts inside a literal is the literal's text, not layout.
            let before = toks.partition_point(|t| (t.start as usize) < i);
            if before > 0 && toks[before - 1].end as usize > i {
                continue;
            }
            let spaces = chars[i..end]
                .iter()
                .take(width)
                .take_while(|c| **c == ' ')
                .count();
            i += spaces;
            cuts.push((i, cuts.last().map_or(0, |c| c.1) + spaces));
        }
        let place = |at: u32| {
            let n = cuts.partition_point(|c| c.0 <= at as usize);
            let removed = if n == 0 { 0 } else { cuts[n - 1].1 };
            at - (start + removed) as u32
        };
        let range = |(a, b): TextRange| (place(a), place(b));
        let r = &self.recorded;
        // A bracket read a second time records its holes a second time.
        let mut holes: Vec<_> = r.holes[marks.0..].iter().map(|h| range(*h)).collect();
        holes.sort_unstable();
        holes.dedup();
        Some(SourceText {
            text,
            holes,
            nodes: r.nodes[marks.1..]
                .iter()
                .map(|n| (n.0, range(n.1)))
                .collect(),
            stmts: r.stmts[marks.2..]
                .iter()
                .map(|s| (s.0, range(s.1)))
                .collect(),
        })
    }

    /// The `$…` at the cursor, already consumed by `parse_primary`: `$(expr)`, `$(xs...)`, or the
    /// `$name` sugar. A `$` outside a quote is an error on the `$`.
    pub(super) fn parse_quote_hole(&mut self, span: Span) -> PResult<ExprKind> {
        if self.quote_depth == 0 {
            return Err(ParseError {
                message: "a `$` hole is only allowed inside an `@quote` body".to_string(),
                span,
            });
        }
        let start = self.toks[self.pos - 1].start;
        let (expr, spread) = if self.check(&Token::LParen) {
            self.advance();
            let expr = self.parse_expr()?;
            let spread = self.eat(&Token::DotDotDot);
            self.expect(&Token::RParen)?;
            (expr, spread)
        } else {
            let name_span = self.cur_span();
            let name_start = self.cur_start();
            let name = self.expect_ident()?;
            let id = NodeId::fresh();
            self.note_expr(id, name_start);
            (
                Expr {
                    id,
                    kind: ExprKind::Ident(name),
                    span: name_span,
                },
                false,
            )
        };
        if self.recorded.open > 0 {
            let range = (start, self.read_end());
            self.recorded.holes.push(range);
        }
        Ok(ExprKind::Hole {
            expr: Box::new(expr),
            spread,
        })
    }
}
