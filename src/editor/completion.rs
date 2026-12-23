//! Completion (`textDocument/completion`): what may follow a `.` or `?.` before the cursor.
//!
//! The buffer is incomplete by definition (`xs.` does not parse), so the probe writes a placeholder
//! member name at the cursor (`xs.<placeholder>`) and runs the checker, which records the members of
//! whatever stands before that dot ([`crate::checker::members_at`]). The rest of the line stays, so a
//! closure parameter, a loop variable or a match binder on it is in scope, and the receiver may span
//! lines. The parser finds the receiver, never a scan of the text. In a comment or a string the
//! placeholder never reaches the checker, so nothing is offered there.

use std::path::Path;

use crate::checker::{Member, PROBE_BINDER};

/// What completes a line that is cut off at the cursor. The first one that parses is the answer.
const LINE_ENDS: [&str; 10] = [
    "",
    // A block header with its body below, one with no body, a `match` with no arms.
    ":",
    ": pass",
    ":\n_: 0",
    // The same two bodies for a header that has its `:`, when the lines below are dropped.
    " pass",
    "\n_: 0",
    // A typed binding, and `spawn`/`defer`, which take a call.
    " = 0",
    "()",
    // An `if` value cut off in its condition or in its first branch.
    ": 0 else: 0",
    " else: 0",
];

/// The members of the expression before the `.` under the cursor, filtered by the identifier prefix
/// already typed and sorted by name (the checker's list is already sorted). Empty when the cursor is
/// not in a member context, the code up to the cursor does not parse, or the receiver has no members.
pub fn completion(path: &Path, source: &str, line: u32, character: u32) -> Vec<Member> {
    let source = crate::lexer::strip_bom(source);
    let Some(line_str) = super::line_at(source, line) else {
        return Vec::new();
    };
    let chars: Vec<char> = line_str.chars().collect();
    let char_col = super::utf16_to_char_col(line_str, character).min(chars.len());
    let Some(start) = member_start(&chars, char_col) else {
        return Vec::new();
    };
    let prefix: String = chars[start..char_col].iter().collect();
    // The whole name under the cursor is replaced, so `p.ma|g()` probes `p.<placeholder>()`.
    let is_word = |c: &char| crate::lexer::is_word(*c);
    let end = char_col + chars[char_col..].iter().take_while(|c| is_word(c)).count();
    let head: String = chars[..start].iter().collect();
    let tail: String = chars[end..].iter().collect();
    let probed = format!("{head}{PROBE_BINDER}{tail}");

    let path = path.to_path_buf();
    let source = source.to_string();
    let members =
        crate::on_frontend_stack(move || probe_members(&path, &source, line as usize, &probed));
    members
        .into_iter()
        .filter(|m| m.name.starts_with(&prefix))
        .collect()
}

/// The members at the placeholder in `probed`, which stands for line `line0` of `source`. When the
/// buffer does not parse, the line is completed each way of [`LINE_ENDS`]: first with the lines below
/// it, whose declarations the receiver may name, then without them, when they are broken too.
fn probe_members(path: &Path, source: &str, line0: usize, probed: &str) -> Vec<Member> {
    let mut lines: Vec<&str> = source.lines().collect();
    lines[line0] = probed;
    if in_comment(&lines[..=line0].join(
        "
",
    )) {
        return Vec::new();
    }
    if let Ok(graph) = super::editor_graph(path, &lines.join("\n")) {
        return crate::checker::members_at(&graph).unwrap_or_default();
    }
    let indent: String = probed.chars().take_while(|c| c.is_whitespace()).collect();
    let closers = super::open_closers(probed).unwrap_or_default();
    let ends = LINE_ENDS.map(|end| {
        let end = end.replace('\n', &format!("\n{indent}    "));
        format!("{probed}{closers}{end}")
    });
    for keep_below in [true, false] {
        for end in &ends {
            lines[line0] = end;
            let text = if keep_below {
                lines.join("\n")
            } else {
                super::close_brackets(lines[..=line0].join("\n"))
            };
            if let Ok(graph) = super::editor_graph(path, &text)
                && let Some(members) = crate::checker::members_at(&graph)
            {
                return members;
            }
        }
    }
    Vec::new()
}

/// Is the placeholder in `text` part of a comment? Cut right after it, the text then lexes and holds no
/// such name; in a string, the string is unterminated.
fn in_comment(text: &str) -> bool {
    let end = text
        .rfind(PROBE_BINDER)
        .map_or(text.len(), |at| at + PROBE_BINDER.len());
    let (toks, err) = crate::lexer::tokenize_lossy(&text[..end]);
    let is_probe =
        |t: &crate::lexer::Token| matches!(t, crate::lexer::Token::Ident(n) if n == PROBE_BINDER);
    err.is_none() && !toks.iter().any(|t| is_probe(&t.kind))
}

/// Where the member name under the cursor starts, or `None` when no `.` stands before it (a range
/// `..` is not one).
pub(super) fn member_start(chars: &[char], char_col: usize) -> Option<usize> {
    let mut start = char_col.min(chars.len());
    while start > 0 && crate::lexer::is_word(chars[start - 1]) {
        start -= 1;
    }
    let dot = start > 0 && chars[start - 1] == '.';
    let range = start > 1 && chars[start - 2] == '.';
    (dot && !range).then_some(start)
}

#[cfg(test)]
mod tests {
    use super::member_start;

    fn start(line: &str) -> Option<usize> {
        let col = line.find('|').expect("a cursor");
        member_start(&line.replace('|', "").chars().collect::<Vec<_>>(), col)
    }

    #[test]
    fn a_name_after_a_dot_is_a_member() {
        assert_eq!(start("xs.|"), Some(3));
        assert_eq!(start("xs.pu|"), Some(3));
        assert_eq!(start("f()?.x|"), Some(5));
        assert_eq!(start("  .|"), Some(3));
    }

    #[test]
    fn a_name_after_anything_else_is_not() {
        assert_eq!(start("xs|"), None);
        assert_eq!(start("0..n|"), None);
        assert_eq!(start("xs.f(|"), None);
        assert_eq!(start("|"), None);
    }
}
