//! Completion (`textDocument/completion`): what may follow a `.` on the expression before the
//! cursor. Rides the hover probe — repair the half-typed line into a valid one, ask the checker for
//! the receiver's type, and return the members it recorded. No second inference path, no second
//! member table (`Checker::members_of_ty` is the one enumerator).
//!
//! The buffer is incomplete by definition (`xs.` does not parse), so the cursor's line is rewritten
//! as `print(<receiver>)` at the same indent: a valid statement in the same block, keeping locals in
//! scope, with `print` a prelude builtin that is always bound. The checker's own `print` argument
//! then types the receiver exactly as a normal check would.
//!
//! Scope: only a `.`/member context completes, and only when the receiver is a chain of names and
//! dots (`xs`, `self.cfg`, `m`), and the `.` is the lexer's own `Dot` token (not prose inside a
//! string or comment). A receiver ending in `)` or `]` (`f().`, `xs[0].`) is not a token the probe
//! can anchor on, so it returns nothing — a documented limit, not a silent failure.

use std::path::Path;

use crate::checker::Member;

/// The members of the expression before the `.` under the cursor, filtered by the identifier prefix
/// already typed and sorted by name (the checker's list is already sorted). Empty when the cursor is
/// not in a member context, the receiver cannot be probed, or the receiver's type has no members.
pub fn completion(path: &Path, source: &str, line: u32, character: u32) -> Vec<Member> {
    let source = crate::lexer::strip_bom(source);
    let Some(line_str) = source.lines().nth(line as usize) else {
        return Vec::new();
    };
    let char_col = super::utf16_to_char_col(line_str, character);
    let chars: Vec<char> = line_str.chars().collect();
    let Some((receiver, prefix, dot_col)) = member_context(&chars, char_col) else {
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

    // } The probe: the same line, as `print(<receiver>)`, at the same indent.
    let indent: String = chars.iter().take_while(|c| c.is_whitespace()).collect();
    let repaired_line = format!("{indent}print({receiver})");
    // The probe anchors on the TOKEN START the checker records — the receiver's LAST SEGMENT
    // (`cfg` in `self.cfg`), not the chain start. `hover_inner` wants a 1-based column, so the
    // 0-based UTF-16 offset of that segment's first char becomes `+ 1`.
    let seg_start = receiver
        .rfind('.')
        .map_or(0, |b| receiver[..b].chars().count() + 1);
    let seg_char_col = indent.chars().count() + "print(".chars().count() + seg_start;
    let probe_utf16: u32 = repaired_line
        .chars()
        .take(seg_char_col)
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

/// Detect a member context: the identifier prefix typed before the cursor, the `.` before it, and
/// the receiver chain before that dot. `None` outside a member context.
///
/// `char_col` is a 0-based char index into `chars` (the cursor sits between `char_col - 1` and
/// `char_col`). Only names and dots form a receiver; a call, index or any other character ends it
/// (and an empty receiver is not a context).
fn member_context(chars: &[char], char_col: usize) -> Option<(String, String, usize)> {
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
    // The receiver: a chain of names and dots ending just before that dot.
    let mut recv_start = start - 1;
    while recv_start > 0 {
        let c = chars[recv_start - 1];
        if is_ident(c) || c == '.' {
            recv_start -= 1;
        } else {
            break;
        }
    }
    let receiver: String = chars[recv_start..start - 1].iter().collect();
    // An empty chain, or one whose last segment is empty (`a..b` parts), cannot be probed.
    if receiver.is_empty() || receiver.ends_with('.') || receiver.starts_with('.') {
        return None;
    }
    Some((receiver, prefix, start - 1))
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
        // A call or index receiver cannot be probed.
        assert_eq!(ctx("f().|"), None);
        assert_eq!(ctx("xs[0].|"), None);
        assert_eq!(ctx("f(a, b.|"), Some(("b".into(), "".into())));
    }
}
