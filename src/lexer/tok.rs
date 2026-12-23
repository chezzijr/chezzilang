//! The token: a kind paired with where it came from.

use super::{Span, Token};

/// A token paired with where it came from. The lexer emits these; the `Token` payload is the
/// `kind`. (`tokens` CLI output prints only `kind`, so M1 output is unchanged.)
#[derive(Debug, Clone, PartialEq)]
pub struct Tok {
    pub kind: Token,
    pub span: Span,
    /// The index of the token's first char in `source_chars`, and the index after its last. Equal
    /// on a layout token ([`Tok::layout`]).
    pub start: u32,
    pub end: u32,
    /// The count of leading spaces of the physical line, set only on the first token of a line whose
    /// leading whitespace is spaces only. The parser reads it through `open_layout`.
    pub indent: Option<u32>,
    /// The first token of a line the LEXER joined onto the previous logical line as a method-chain
    /// continuation (`Lexer::chain_continues`). The parser refuses a `.` / `?.` that carries it as
    /// a binary operand, so a chain never crosses an operator; a line-opening token inside brackets
    /// carries `false` (the bracket rule spliced the line, not the chain rule) and keeps its
    /// ordinary postfix reading.
    pub chain_continuation: bool,
}

impl Tok {
    /// A `Newline`, `Indent`, `Dedent` or `Eof` at char `at`: it has no text of its own.
    pub fn layout(kind: Token, span: Span, at: u32) -> Tok {
        Tok {
            kind,
            span,
            start: at,
            end: at,
            indent: None,
            chain_continuation: false,
        }
    }

    /// Whether the token is one that [`Tok::layout`] builds.
    pub fn is_layout(&self) -> bool {
        matches!(
            self.kind,
            Token::Newline | Token::Indent | Token::Dedent | Token::Eof
        )
    }
}
