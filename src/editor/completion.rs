//! Completion (`textDocument/completion`): what may stand at the cursor, by a placeholder.
//!
//! The buffer is incomplete by definition (`xs.` does not parse), so the probe writes a placeholder
//! name at the cursor (`xs.<placeholder>`) and runs the checker, which records what may stand there:
//! the members of whatever is before a dot ([`crate::checker::members_at`]), or the names visible at
//! that place ([`crate::checker::names_at`]). The rest of the line stays, so a closure parameter, a
//! loop variable or a match binder on it is in scope, and an expression may span lines. The parser
//! finds the place, never a scan of the text. In a comment or a string the placeholder never reaches
//! the checker, so nothing is offered there.

use std::path::Path;

use crate::checker::{Member, PROBE_BINDER};
use crate::resolver::ModuleGraph;

/// What completes a line that is cut off at the cursor. The first one that parses is the answer.
const LINE_ENDS: [&str; 10] = [
    "",
    // A block header with its body below, one with an empty body, a `match` with one arm.
    " {",
    " {}",
    " {\n_: 0\n}",
    // The arm of a `match` whose `{` is on the line, when the lines below are dropped.
    "\n_: 0",
    // A typed binding, and `spawn`/`defer`, which take a call.
    " = 0",
    "()",
    // An `if` value cut off in its condition or in its first branch.
    ": 0 else: 0",
    " else: 0",
    // A generic function cut off in its type parameters.
    "() {}",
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
    members(path, source, line, start, &prefix)
}

/// The members that start with `prefix` and may replace the name at char `start` of `line`.
pub(super) fn members(
    path: &Path,
    source: &str,
    line: u32,
    start: usize,
    prefix: &str,
) -> Vec<Member> {
    probe(path, source, line, start, crate::checker::members_at)
        .unwrap_or_default()
        .into_iter()
        .filter(|m| m.name.starts_with(prefix))
        .collect()
}

/// What `read` finds at the placeholder that replaces the whole name at char `start` of the 0-based
/// `line` (`p.ma|g()` probes `p.<placeholder>()`). `None` when the checker never reaches
/// the placeholder, or the line cannot be completed.
pub(super) fn probe<T: Send + 'static>(
    path: &Path,
    source: &str,
    line: u32,
    start: usize,
    read: fn(&ModuleGraph) -> Option<T>,
) -> Option<T> {
    let path = path.to_path_buf();
    let source = source.to_string();
    crate::on_frontend_stack(move || probe_inner(&path, &source, line as usize, start, read))
}

/// [`probe`] on the front-end stack. When no end of the cursor's line helps, the unfinished
/// statements above it are replaced ([`super::repair`]).
fn probe_inner<T>(
    path: &Path,
    source: &str,
    line0: usize,
    start: usize,
    read: fn(&ModuleGraph) -> Option<T>,
) -> Option<T> {
    let lines: Vec<&str> = source.lines().collect();
    // `lines()` has no entry for the empty line after a trailing newline.
    let chars: Vec<char> = lines.get(line0).unwrap_or(&"").chars().collect();
    let name_len = chars[start..]
        .iter()
        .take_while(|c| crate::lexer::is_word(**c))
        .count();
    let head: String = chars[..start].iter().collect();
    // `@twi|`: a macro name is a function name, and an unknown macro has no graph to check.
    let head = head.strip_suffix('@').unwrap_or(&head);
    let tail: String = chars[start + name_len..].iter().collect();
    let above: String = lines[..line0].iter().map(|l| format!("{l}\n")).collect();
    let below = lines.get(line0 + 1..).unwrap_or_default().join("\n");
    let in_text = |above: &str| is_text(&format!("{above}{head}{PROBE_BINDER}"));
    if in_text(&above) {
        return None;
    }
    let indent: String = head.chars().take_while(|c| c.is_whitespace()).collect();
    // With everything closed, an error above the line is one that no end of the line helps.
    let broken_above = |above: &str| {
        let upto = format!("{above}{head}{PROBE_BINDER}");
        let closers = open_ends(&upto).unwrap_or_default();
        parses(&format!("{upto}{closers}")).is_err_and(|at| at < line0)
    };
    let graph = |text: String| read(&super::editor_graph(path, &text).ok()?);
    if !broken_above(&above)
        && let Some(text) = complete_line(&above, head, &tail, Some(&below), &indent)
    {
        return graph(text);
    }
    let probed = format!("{head}{PROBE_BINDER}{tail}");
    let closed = super::repair::close_by_indent(&above, &probed, &below);
    let (mut fixed, below) = closed.unwrap_or((above, below));
    // Most errors show above the cursor's line. One that shows on it is told from the unfinished line
    // under the cursor only when no end of that line helps.
    for repair in [None, Some(false), Some(true)] {
        match repair {
            None if broken_above(&fixed) => continue,
            None => {}
            Some(up_to_cursor) => {
                let repaired = super::repair::repair_above(&fixed, &indent, up_to_cursor)?;
                if repaired == fixed {
                    continue;
                }
                fixed = repaired;
            }
        }
        if in_text(&fixed) {
            return None;
        }
        let text = complete_line(&fixed, head, &tail, Some(&below), &indent)
            .or_else(|| complete_line(&fixed, head, &tail, None, &indent));
        if let Some(text) = text {
            return graph(text);
        }
    }
    None
}

/// The buffer with the placeholder between `head` and `tail`, and that line completed so that it all
/// parses. The lines `below` stay, whose declarations the line may name; with `None` they are dropped,
/// because they are broken too, and every open bracket is closed after the line.
///
/// The first text that parses is final, also when the checker then finds nothing: a name being
/// declared (`fn g(al|`) is never reached, and each try would check the whole buffer.
fn complete_line(
    above: &str,
    head: &str,
    tail: &str,
    below: Option<&str>,
    indent: &str,
) -> Option<String> {
    // `f(a=1, <placeholder>)`: only a named argument may follow one. The rest of the line goes last:
    // an editor closes a quote (`"got {xs.|"`) before the hole is closed.
    let names = [PROBE_BINDER.to_string(), format!("{PROBE_BINDER}=0")];
    let tails: &[&str] = if tail.trim().is_empty() {
        &[""]
    } else {
        &[tail, ""]
    };
    let ends = LINE_ENDS.map(|end| end.replace('\n', &format!("\n{indent}")));
    for tail in tails {
        for name in &names {
            let probed = format!("{head}{name}{tail}");
            let closers = open_ends(&probed).unwrap_or_default();
            let text = match below {
                None => ends
                    .iter()
                    .map(|end| {
                        let kept = format!("{above}{probed}{closers}{end}");
                        let rest = open_ends(&kept).unwrap_or_default();
                        format!("{kept}\n{rest}")
                    })
                    .find(|t| parses(t).is_ok()),
                Some(below) => {
                    // The brackets and strings opened on the lines above, too, but not the blocks: the
                    // lines below close them.
                    let all_ends = open_ends(&format!("{above}{probed}")).unwrap_or_default();
                    let all_closers = all_ends.trim_end_matches('}');
                    let more = (all_closers.len() > closers.len()).then_some(all_closers);
                    let completed = |closers: &str| {
                        ends.iter()
                            .map(|end| format!("{above}{probed}{closers}{end}\n{below}"))
                            .find(|t| parses(t).is_ok())
                    };
                    let whole = format!("{above}{probed}\n{below}");
                    (parses(&whole).is_ok().then_some(whole))
                        .or_else(|| completed(&closers))
                        .or_else(|| more.and_then(completed))
                }
            };
            if text.is_some() {
                return text;
            }
        }
    }
    None
}

/// Is the placeholder that ends `text` part of a comment or of a string? `false` when the text is
/// broken before it.
fn is_text(text: &str) -> bool {
    let Some(ends) = open_ends(text) else {
        return false;
    };
    let mut found = false;
    let (toks, _) = crate::lexer::tokenize_lossy(&format!("{text}{ends}"));
    crate::lexer::ident_words(&toks, &mut |_, word| found |= word == PROBE_BINDER);
    !found
}

/// Does `text` parse as a module? The error is its 0-based line. Much cheaper than the graph, which
/// expands the macros.
pub(super) fn parses(text: &str) -> Result<(), usize> {
    let toks = crate::lexer::tokenize(text).map_err(|e| e.line.saturating_sub(1))?;
    let parsed = crate::parser::parse(toks);
    parsed.map_err(|e| (e.span.line as usize).saturating_sub(1))?;
    Ok(())
}

/// What closes the brackets, string holes and strings still open at the end of `text`, innermost
/// first. `None` when `text` cannot be closed.
pub(super) fn open_ends(text: &str) -> Option<String> {
    let (_, Some(err)) = crate::lexer::tokenize_lossy(text) else {
        return super::open_closers(text);
    };
    // An unterminated literal or hole is reported at its opener.
    let at: usize = text
        .split_inclusive('\n')
        .take(err.line - 1)
        .map(str::len)
        .sum();
    let col = text[at..]
        .char_indices()
        .nth(err.col - 1)
        .map_or(text.len(), |(i, _)| at + i);
    let opener = &text[col..];
    let end = match opener.strip_prefix('{') {
        Some(hole) => format!("{}}}", open_ends(hole)?),
        None => {
            let quoted = opener.trim_start_matches(|c: char| c.is_ascii_alphabetic());
            let quote = quoted.chars().next().filter(|c| matches!(c, '"' | '\''))?;
            let triple = quote.to_string().repeat(3);
            if quoted.starts_with(&triple) {
                triple
            } else {
                quote.to_string()
            }
        }
    };
    let closed = format!("{text}{end}");
    // The next error has to be further out, or the text is broken in some other way.
    match crate::lexer::tokenize_lossy(&closed).1 {
        Some(next) if (next.line, next.col) >= (err.line, err.col) => None,
        _ => Some(format!("{end}{}", open_ends(&closed)?)),
    }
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
