//! Completion (`textDocument/completion`): what may follow a `.` on the expression before the
//! cursor. Rides the hover probe — repair the half-typed line into a valid one, ask the checker for
//! the receiver's type, and return the members it recorded. No second inference path, no second
//! member table (`Checker::members_of_ty` is the one enumerator).
//!
//! The buffer is incomplete by definition (`xs.` does not parse), so the cursor's line is rewritten
//! at the same indent: a valid statement in the same block, keeping locals in scope. A separate
//! breakage BELOW the cursor line (an unterminated literal or an unclosed bracket) is dropped by the
//! hover probe's own `repair_through`, so the two repairs compose without a second copy.
//!
//! Two probes, because the checker anchors a hover on a NAME token:
//! - A receiver that is a name chain (`xs`, `self.cfg`, `m`) is probed as `print(<receiver>)` and the
//!   hover lands on the chain's LAST SEGMENT token. This is the only probe that works for a module
//!   alias (`math.`), which is not a value.
//! - Any other receiver (a call `f()`, an index `xs[0]`, a literal) is probed as
//!   `chezzi_completion := (<receiver>)` and the hover lands on the BINDER, whose recorded type is
//!   the expression's result type. A method-name token carries the method's signature, not the call
//!   result, so the binder is the only token that answers `xs.map(f).`.
//!
//! Scope: only a `.`/member context completes, and the `.` must be the lexer's own `Dot` token (not
//! prose inside a string or comment). The receiver must start on the cursor's line.

use std::path::Path;

use crate::checker::Member;

/// The binder the call/index probe hovers (see [`PROBE_BINDER`](crate::checker::PROBE_BINDER)): any
/// valid local name works; it is inserted only into the repaired copy of the buffer and never
/// reaches the user's text. The checker hides this exact name from its own visible-name list.
use crate::checker::PROBE_BINDER;

/// The members of the expression before the `.` under the cursor, filtered by the identifier prefix
/// already typed and sorted by name (the checker's list is already sorted). Empty when the cursor is
/// not in a member context, the receiver cannot be probed, or the receiver's type has no members.
pub fn completion(path: &Path, source: &str, line: u32, character: u32) -> Vec<Member> {
    let source = crate::lexer::strip_bom(source);
    let Some(line_str) = super::line_at(source, line) else {
        return Vec::new();
    };
    let char_col = super::utf16_to_char_col(line_str, character);
    let chars: Vec<char> = line_str.chars().collect();
    let Some((prefix, dot_col)) = cursor_prefix(&chars, char_col) else {
        return Vec::new();
    };
    // The dot must be the lexer's own `Dot` token at exactly that position: a `.` inside a string
    // literal or a comment is not a member access. `token_at` snaps a cursor to its covering token,
    // so a dot covered by a `Str`/`Bytes` token returns that token's start (not the dot), and a
    // comment has no token at all. An unterminated literal fails the lex and answers `None`.
    // (`1.` is a real Int-then-Dot — `measure_number` only eats a dot followed by a digit — and
    // `1.to_float()` is valid, so that context still completes.)
    if super::token_at(source, line as usize, dot_col) != Some((line + 1, dot_col as u32 + 1)) {
        return Vec::new();
    }

    // A name chain is the `print` probe (it keeps `math.` working). Anything else — a call, an
    // index, a literal — goes through the binder probe.
    let (receiver, binder_probe) = match member_context(&chars, char_col) {
        Some((receiver, _, _)) => (receiver, false),
        None => match tokens_before_dot(source, line as usize, dot_col) {
            Some(receiver) => (receiver, true),
            None => return Vec::new(),
        },
    };

    let indent: String = chars.iter().take_while(|c| c.is_whitespace()).collect();
    let (repaired_line, probe_char_col) = if binder_probe {
        (
            format!("{indent}{PROBE_BINDER} := ({receiver})"),
            indent.chars().count(),
        )
    } else {
        let repaired = format!("{indent}print({receiver})");
        // `hover_inner` wants a 1-based column, so the 0-based UTF-16 offset of the receiver's last
        // segment's first char becomes `+ 1`. The probe anchors on the token start the checker
        // records — the LAST SEGMENT (`cfg` in `self.cfg`), never the chain start.
        let seg_start = receiver
            .rfind('.')
            .map_or(0, |b| receiver[..b].chars().count() + 1);
        let seg_char_col = indent.chars().count() + "print(".chars().count() + seg_start;
        (repaired, seg_char_col)
    };
    let probe_utf16: u32 = repaired_line
        .chars()
        .take(probe_char_col)
        .map(char::len_utf16)
        .sum::<usize>() as u32;

    let repaired: String = source
        .lines()
        .enumerate()
        .map(|(i, l)| {
            if i == line as usize {
                repaired_line.as_str()
            } else {
                l
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    // `hover_inner` takes 1-based `(line, col)` — the lexer's own span keys (`token_at` returns
    // those). The 0-based line and column above become `+ 1`.
    let path = path.to_path_buf();
    let hit = crate::on_frontend_stack(move || {
        super::hover_inner(&path, &repaired, line + 1, probe_utf16 + 1)
    });
    let Some(hit) = hit else {
        return Vec::new();
    };
    hit.members
        .into_iter()
        .filter(|m| m.name.starts_with(&prefix))
        .collect()
}

/// Whether the cursor sits in a `.`/member context (the dot is a real lexer token at exactly the
/// prefix start). Used by the unified `completions` entry point to choose the member path even when
/// the receiver's type has no members.
pub(super) fn in_member_context(source: &str, line0: usize, char_col: usize) -> bool {
    let Some(line_str) = source.lines().nth(line0) else {
        return false;
    };
    let chars: Vec<char> = line_str.chars().collect();
    let Some((_, dot_col)) = cursor_prefix(&chars, char_col) else {
        return false;
    };
    super::token_at(source, line0, dot_col) == Some(((line0 + 1) as u32, dot_col as u32 + 1))
}

/// The identifier prefix typed before the cursor, and the `.` that opens the member context.
/// `char_col` is a 0-based char index into `chars`. `None` outside a member context (including a
/// range `..`).
fn cursor_prefix(chars: &[char], char_col: usize) -> Option<(String, usize)> {
    let is_ident = crate::lexer::is_word;
    // The prefix: the identifier characters immediately before the cursor.
    let mut start = char_col.min(chars.len());
    while start > 0 && is_ident(chars[start - 1]) {
        start -= 1;
    }
    let prefix: String = chars[start..char_col.min(chars.len())].iter().collect();
    // The dot that makes this a member context, and not a range (`..`).
    if start == 0 || chars[start - 1] != '.' || (start >= 2 && chars[start - 2] == '.') {
        return None;
    }
    Some((prefix, start - 1))
}

/// Detect a member context whose receiver is a chain of names and dots: the receiver chain before
/// the dot, the prefix, and the dot column. `None` when the receiver is not a plain name chain
/// (a call, an index, a literal) — see [`tokens_before_dot`] for that case.
fn member_context(chars: &[char], char_col: usize) -> Option<(String, String, usize)> {
    let (prefix, dot_col) = cursor_prefix(chars, char_col)?;
    let is_ident = crate::lexer::is_word;
    // The receiver: a chain of names and dots ending just before that dot.
    let mut recv_start = dot_col;
    while recv_start > 0 {
        let c = chars[recv_start - 1];
        if is_ident(c) || c == '.' {
            recv_start -= 1;
        } else {
            break;
        }
    }
    let receiver: String = chars[recv_start..dot_col].iter().collect();
    // An empty chain, or one whose last segment is empty (`a..b` parts), cannot be probed.
    if receiver.is_empty() || receiver.ends_with('.') || receiver.starts_with('.') {
        return None;
    }
    Some((receiver, prefix, dot_col))
}

/// The receiver text when it ends in a call or an index (`f()`, `xs[0]`, `xs.map(f)`), read from
/// the lexer's token stream so a `)` inside a string literal is never mistaken for a closer. Walks
/// left from the dot over postfix links and returns the source text of the whole expression.
/// `None` when the expression starts on another line (a documented one-line limit).
fn tokens_before_dot(source: &str, line0: usize, dot_col: usize) -> Option<String> {
    use crate::lexer::{self, Token};
    // Lossy: the dot is above any half-typed line below it, so the tokens before the error suffice.
    let (toks, _) = lexer::tokenize_lossy(source);
    let target_line = line0 as u32 + 1;
    let dot_idx = toks.iter().position(|t| {
        t.span.line == target_line && t.span.col as usize == dot_col + 1 && t.kind == Token::Dot
    })?;
    let mut i = dot_idx;
    let mut depth = 0usize;
    while i > 0 {
        let t = &toks[i - 1];
        if depth > 0 {
            if matches!(&t.kind, Token::RParen | Token::RBracket) {
                depth += 1;
            } else if matches!(&t.kind, Token::LParen | Token::LBracket) {
                depth -= 1;
            }
            i -= 1;
            continue;
        }
        if matches!(&t.kind, Token::RParen | Token::RBracket) {
            depth += 1;
            i -= 1;
            continue;
        }
        if matches!(&t.kind, Token::LParen | Token::LBracket) {
            i -= 1;
            continue;
        }
        if matches!(
            &t.kind,
            Token::Ident(_)
                | Token::SelfKw
                | Token::True
                | Token::False
                | Token::NoneKw
                | Token::Int(_)
                | Token::IntMinMagnitude
                | Token::Float(_)
                | Token::Str(_)
                | Token::RawStr(_)
                | Token::Bytes(_)
                | Token::Dot
                | Token::Question
        ) {
            i -= 1;
            continue;
        }
        break;
    }
    let first = &toks[i];
    if first.span.line != target_line || first.span.col as usize > dot_col + 1 {
        return None;
    }
    let start = first.span.col as usize - 1;
    let source_line = source.lines().nth(line0)?;
    let chars: Vec<char> = source_line.chars().collect();
    let receiver: String = chars.get(start..dot_col)?.iter().collect();
    if receiver.is_empty() {
        return None;
    }
    Some(receiver)
}

#[cfg(test)]
mod tests {
    use super::member_context;

    fn ctx(line: &str) -> Option<(String, String)> {
        let chars: Vec<char> = line.chars().collect();
        // The `|` marks the cursor.
        let col = line.chars().position(|c| c == '|').unwrap();
        let no_cursor: Vec<char> = chars.iter().copied().filter(|&c| c != '|').collect();
        member_context(&no_cursor, col).map(|(receiver, prefix, _)| (receiver, prefix))
    }

    #[test]
    fn reports_the_dot_that_opens_the_member_context() {
        let chars: Vec<char> = "    self.cfg.".chars().collect();
        assert_eq!(member_context(&chars, 13).map(|(_, _, dot)| dot), Some(12));
    }

    #[test]
    fn recognizes_a_plain_member_context() {
        assert_eq!(ctx("xs.|"), Some(("xs".into(), "".into())));
        assert_eq!(ctx("xs.pu|"), Some(("xs".into(), "pu".into())));
        assert_eq!(ctx("Xs.pu|sh"), Some(("Xs".into(), "pu".into())));
        assert_eq!(ctx("    self.cfg.|"), Some(("self.cfg".into(), "".into())));
        assert_eq!(ctx("    m.|"), Some(("m".into(), "".into())));
        // Mid-word cursor: the prefix is what is already typed before it.
        assert_eq!(ctx("a.bc|d.e"), Some(("a".into(), "bc".into())));
    }

    #[test]
    fn rejects_non_member_contexts() {
        assert_eq!(ctx("print(|"), None);
        assert_eq!(ctx("x := |"), None);
        assert_eq!(ctx("|"), None);
        // A range is not a member access.
        assert_eq!(ctx("0..|"), None);
        assert_eq!(ctx("a ..b|"), None);
        // A call or index receiver is not a NAME chain; the token probe handles it.
        assert_eq!(ctx("f().|"), None);
        assert_eq!(ctx("xs[0].|"), None);
        assert_eq!(ctx("f(a, b.|"), Some(("b".into(), "".into())));
    }
}
