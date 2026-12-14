//! Signature help (`textDocument/signatureHelp`): the call whose argument list the cursor sits in,
//! its declared signature, and which parameter is active.
//!
//! The signature is the SAME `Ty::Func` a hover of the callee renders (`HoverHit::call`), reached
//! through the hover probe at the callee token — no second way to spell a signature and no second
//! inference path. The argument list is read from the lexer's own token stream, so a half-typed
//! line (`f(1, `) still answers and a comma inside a string or a nested call does not count.

use std::path::Path;

/// One signature-help answer: the whole signature, its parameters split, and the 0-based index of
/// the parameter the cursor is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Signature {
    /// The call's signature, rendered as hover renders it (`fn(a: int, b: str) -> bool`).
    pub signature: String,
    /// One entry per parameter, `name: type` (or `type` when the declaration names no parameter).
    /// Each is a substring of [`Signature::signature`], as the protocol requires.
    pub params: Vec<String>,
    /// 0-based active parameter, clamped to the last parameter.
    pub active: u32,
}

/// Signature help at a **0-based** LSP position. `None` when the cursor is not inside a call's
/// argument list (the innermost unmatched `)`/`]`/`{` is not an open `(`), the token before the `(`
/// is not a name, or the callee has no recorded function type (a builtin with no signature, an
/// unparseable buffer).
///
/// Same repair discipline as [`super::hover`]: a breakage BELOW the cursor line is repaired away, so
/// a half-typed argument does not blank the signature. A call opened on an EARLIER line answers
/// `None` (the token scan is per line, like member completion).
pub fn signature_help(path: &Path, source: &str, line: u32, character: u32) -> Option<Signature> {
    use crate::lexer::{self, Token};
    let source = lexer::strip_bom(source);
    let line_str = super::line_at(source, line)?;
    let char_col = super::utf16_to_char_col(line_str, character);

    // The line's content tokens, in order. Layout tokens carry the position of a content token and
    // would confuse the bracket walk.
    let toks = lexer::tokenize_lossy(source).0;
    let mut line_toks: Vec<&lexer::Tok> = toks
        .iter()
        .filter(|t| {
            t.span.line as usize == line as usize + 1
                && !matches!(
                    t.kind,
                    Token::Newline | Token::Indent | Token::Dedent | Token::Eof
                )
        })
        .collect();
    line_toks.sort_by_key(|t| t.span.col);

    // Bracket walk up to the cursor: the top of the stack is the innermost bracket still open.
    // Punctuation is matched by its lexeme (the one token→text table), so no wildcard arm is needed.
    let mut open: Vec<usize> = Vec::new();
    for (i, t) in line_toks.iter().enumerate() {
        if t.span.col as usize > char_col {
            break;
        }
        match t.kind.lexeme() {
            Some("(" | "[" | "{") => open.push(i),
            Some(")" | "]" | "}") => {
                open.pop();
            }
            _ => {}
        }
    }
    let paren = *open.last()?;
    if line_toks[paren].kind != Token::LParen || paren == 0 {
        return None;
    }
    // The callee is the token right before the `(`; only a name records a hover signature (a call
    // of a call result, `f()(`, has no signature to show).
    let callee = line_toks[paren - 1];
    if !matches!(callee.kind, Token::Ident(_)) {
        return None;
    }

    // Active parameter: top-level commas between the `(` and the cursor.
    let mut depth = 0usize;
    let mut commas = 0u32;
    for t in &line_toks[paren + 1..] {
        if t.span.col as usize > char_col {
            break;
        }
        match t.kind.lexeme() {
            Some("(" | "[" | "{") => depth += 1,
            Some(")" | "]" | "}") => depth = depth.saturating_sub(1),
            Some(",") if depth == 0 => commas += 1,
            _ => {}
        }
    }

    let (pl, pc) = (callee.span.line, callee.span.col);
    let path = path.to_path_buf();
    let source = source.to_string();
    let (signature, params) =
        crate::on_frontend_stack(move || signature_inner(&path, &source, pl, pc))?;
    let active = if params.is_empty() {
        0
    } else {
        commas.min(params.len() as u32 - 1)
    };
    Some(Signature {
        signature,
        params,
        active,
    })
}

/// Run the hover probe at the callee token and take its function type, if it has one.
pub(super) fn signature_inner(
    path: &Path,
    source: &str,
    l1: u32,
    c1: u32,
) -> Option<(String, Vec<String>)> {
    let graph = super::probe_graph(path, source, (l1 - 1) as usize)?;
    let hit = crate::checker::hover_type(&graph, l1, c1)?;
    let call = hit.call?;
    Some((hit.display, call.params))
}
