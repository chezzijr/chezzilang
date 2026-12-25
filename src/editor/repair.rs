//! Completion: the code around the cursor with its unfinished statements replaced, so that one of them
//! (`b := 1 +`, a block nobody closed) does not hide the names and members of the rest.
//!
//! First every bracket is closed where the indentation says it ends ([`close_by_indent`]), so that each
//! error stays on its own statement. Then the parser stops at the first error and reports it on the
//! unfinished line or on the next line with code. Of the ways to replace a statement near it that help,
//! the ones that lose least are compared, and the one that lets the parser get furthest is kept.

use super::completion::{open_ends, parses};
use crate::checker::PROBE_BINDER;
use crate::lexer::{Tok, Token};

/// How many texts one request may parse for its repairs: a file full of open brackets must not stall
/// the editor.
const MAX_PARSES: usize = 60;

/// How many lines with a literal nobody closed are given up before the brackets are read.
const MAX_LEX_ERRORS: usize = 8;

/// What stands in for a missing expression or type. Nothing declares it, so what holds it is known and
/// its type is not.
const UNFINISHED: &str = "chezzi_unfinished";

/// A bracket that nothing has closed yet.
struct Open {
    closer: &'static str,
    /// The 0-based line it is on, and the width of the white space that starts that line.
    line: usize,
    indent: usize,
    /// It ends its line: the lines after it are its content.
    ends_line: bool,
}

/// The lines `above` and `below` the cursor's line `probed`, with a closer for each bracket that the
/// indentation ends before its closer comes, and without a `}` that closes nothing. The indentation
/// decides nothing in a file whose brackets match, so this is for a file that does not parse. `None`
/// when no closer is missing.
pub(super) fn close_by_indent(above: &str, probed: &str, below: &str) -> Option<(String, String)> {
    let mut lines: Vec<String> = above.lines().map(str::to_string).collect();
    let cursor = lines.len();
    // The cursor's line is completed later: here it is a statement of its own.
    let own = match open_ends(probed) {
        Some(ends) if !probed.trim_end().ends_with('{') => format!("{probed}{ends}"),
        _ => probed.to_string(),
    };
    lines.push(own);
    lines.extend(below.lines().map(str::to_string));
    let mut changed = false;
    for _ in 0..MAX_LEX_ERRORS {
        let Some(err) = crate::lexer::tokenize_lossy(&lines.join("\n")).1 else {
            break;
        };
        let at = err.line.saturating_sub(1);
        if at == cursor {
            return None;
        }
        lines[at] = bound_name(&lines[at]).unwrap_or_default();
        changed = true;
    }
    let (toks, _) = crate::lexer::tokenize_lossy(&lines.join("\n"));
    let toks: Vec<&Tok> = toks
        .iter()
        .filter(|t| !matches!(t.kind, Token::Newline | Token::Eof))
        .collect();
    let mut open: Vec<Open> = Vec::new();
    let mut after_cursor = String::new();
    // The line of the token before, which is where a block that has ended gets its `}`.
    let mut previous = 0;
    for i in 0..=toks.len() {
        let tok = toks.get(i);
        let line = tok.map_or(lines.len(), |t| t.span.line as usize - 1);
        let lexeme = tok.and_then(|t| t.kind.lexeme()).unwrap_or_default();
        let indent = lines.get(line).map_or(0, |l| indent_of(l).chars().count());
        let first = tok.is_none_or(|t| t.span.col as usize == indent + 1);
        while first && let Some(top) = open.last() {
            let ended = match lexeme {
                _ if tok.is_none() => true,
                "}" if top.ends_line => indent < top.indent,
                ")" | "]" if top.ends_line || lexeme == top.closer => false,
                _ => indent <= top.indent,
            };
            if !ended {
                break;
            }
            changed = true;
            let (closer, opener) = (top.closer, top.line);
            let own_line =
                !top.ends_line && (!(opener..line).contains(&cursor) || has_body(&lines[opener]));
            open.pop();
            if own_line && opener != cursor {
                close_header(&mut lines[opener], closer);
            } else if previous == cursor {
                after_cursor.push_str(closer);
            } else {
                append(&mut lines[previous], &format!(" {closer}"));
            }
        }
        let Some(tok) = tok else { break };
        if first && lexeme == "}" && open.last().is_none_or(|top| top.indent < indent) {
            // It closes nothing: a header above lost its `{`, or the `}` is one too many.
            changed = true;
            let from = open.last().map_or(0, |top| top.line + 1);
            let header = (from..line).rev().find(|l| {
                !lines[*l].trim().is_empty() && indent_of(&lines[*l]).chars().count() == indent
            });
            match header.filter(|l| *l != cursor && !lines[*l].trim().starts_with('}')) {
                Some(header) => append(&mut lines[header], " {"),
                None => lines[line] = lines[line].replacen('}', " ", 1),
            }
            previous = line;
            continue;
        }
        let ends_line = toks
            .get(i + 1)
            .is_none_or(|next| next.span.line > tok.span.line);
        let closer = match lexeme {
            "(" => ")",
            "[" => "]",
            "{" => "}",
            ")" | "]" | "}" => {
                if let Some(at) = open
                    .iter()
                    .rposition(|o| o.closer == lexeme)
                    .filter(|at| at + 1 == open.len() || open[*at].line == line)
                {
                    open.truncate(at);
                }
                previous = line;
                continue;
            }
            _ => {
                previous = line;
                continue;
            }
        };
        open.push(Open {
            closer,
            line,
            indent,
            ends_line: ends_line && closer == "}",
        });
        previous = line;
    }
    if !changed {
        return None;
    }
    let text = |lines: &[String]| lines.iter().map(|l| format!("{l}\n")).collect::<String>();
    if !after_cursor.is_empty() {
        after_cursor.push('\n');
    }
    let below = format!("{after_cursor}{}", text(&lines[cursor + 1..]));
    Some((text(&lines[..cursor]), below))
}

/// The code of `line` before the `{` or the `{}` that ends it, and that body.
fn split_body(line: &str) -> Option<(&str, &str)> {
    let line = line.trim_end();
    let code = line.strip_suffix('}').map_or(line, str::trim_end);
    let header = code.strip_suffix('{')?;
    Some((header.trim_end(), &line[header.len()..]))
}

fn has_body(line: &str) -> bool {
    split_body(line).is_some()
}

/// Close a bracket of `line` with `closer`: before the body when the line has one.
fn close_header(line: &mut String, closer: &str) {
    cut_comment(line);
    *line = match split_body(line) {
        Some((header, body)) => format!("{header}{closer} {body}"),
        None => format!("{}{closer}", line.trim_end()),
    };
}

/// Add `text` after the code of `line`.
fn append(line: &mut String, text: &str) {
    cut_comment(line);
    line.push_str(text);
}

/// Drop the comment that ends `line`: the first `#` with whole code before it.
fn cut_comment(line: &mut String) {
    let whole = |at: &usize| crate::lexer::tokenize_lossy(&line[..*at]).1.is_none();
    if let Some(at) = line.match_indices('#').map(|(at, _)| at).find(whole) {
        line.truncate(at);
    }
}

/// The statement of `line` with only the name it binds, `None` when it is no `name := value`.
fn bound_name(line: &str) -> Option<String> {
    let (name, _) = line.split_once(":=")?;
    crate::lexer::is_name(name.trim()).then(|| format!("{name}:= {UNFINISHED}"))
}

/// `above`, the lines over a cursor at `indent`, with every statement replaced that does not parse.
/// `up_to_cursor` also replaces one whose error only shows on the cursor's line: a header there with
/// no body, or a bracket nobody closed. `None` when a line above still does not parse.
pub(super) fn repair_above(above: &str, indent: &str, up_to_cursor: bool) -> Option<String> {
    let mut lines: Vec<String> = above.lines().map(str::to_string).collect();
    let cursor = lines.len();
    lines.push(format!("{indent}{PROBE_BINDER}"));
    let mut parses_left = MAX_PARSES;
    let last = cursor + usize::from(up_to_cursor);
    while let Some(at) = first_error(&lines).filter(|at| *at < last) {
        match repair_one(&lines, at, cursor, &mut parses_left) {
            Some(fixed) => lines = fixed,
            None if at < cursor => return None,
            None => break,
        }
    }
    Some(lines[..cursor].iter().map(|l| format!("{l}\n")).collect())
}

/// `lines` with one statement replaced so that the first error, on line `at`, is gone.
fn repair_one(
    lines: &[String],
    at: usize,
    cursor: usize,
    parses_left: &mut usize,
) -> Option<Vec<String>> {
    let previous = (0..at).rev().find(|i| !lines[*i].trim().is_empty());
    // An open bracket swallows the lines after it, so the line that opens it comes first.
    let toks = crate::lexer::tokenize_lossy(&lines[..at].join("\n")).0;
    let open = super::open_brackets(&toks).unwrap_or_default();
    let ends = open.first().into_iter().chain(open.last());
    let mut starts: Vec<usize> = ends.map(|t| t.span.line as usize - 1).collect();
    starts.push(at);
    starts.extend(previous);
    starts.retain(|s| *s < cursor);
    let mut edits = Vec::new();
    // The statement alone, and all lines from it to the error.
    for end in [None, Some(at.min(cursor - 1))] {
        for start in &starts {
            replacements(lines, *start, end.unwrap_or(*start), cursor, &mut edits);
        }
    }
    edits.sort_by_key(|e| e.loss);
    let mut below = at + 1..cursor;
    let next_code = below
        .find(|i| !lines[*i].trim().is_empty())
        .unwrap_or(cursor);
    // An error that only moves to the next line can be the same one: then the other ways of the same
    // loss are compared.
    let mut best: Option<(Loss, Vec<String>)> = None;
    let mut furthest = at;
    for edit in edits {
        if let Some((loss, _)) = &best
            && (furthest > next_code || furthest >= cursor || *loss != edit.loss)
        {
            break;
        }
        *parses_left = parses_left.checked_sub(1)?;
        let mut fixed = lines.to_vec();
        let end = edit.start + edit.lines.len();
        fixed[edit.start..end].clone_from_slice(&edit.lines);
        let next = first_error(&fixed).unwrap_or(usize::MAX);
        if next > furthest {
            furthest = next;
            best = Some((edit.loss, fixed));
        }
    }
    best.map(|(_, fixed)| fixed)
}

/// New text for the lines from `start` on.
struct Edit {
    loss: Loss,
    start: usize,
    lines: Vec<String>,
}

/// What a replacement gives up, the least first.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Loss {
    /// Only what was missing.
    Nothing,
    Statement,
    /// The statement, with nothing in its place.
    Blank,
    Block,
}

/// The ways to replace the lines `start..=end`, each added to `out`.
fn replacements(lines: &[String], start: usize, end: usize, cursor: usize, out: &mut Vec<Edit>) {
    let line = lines[start].trim_end();
    // `} else {` also closes the block before it.
    let lead = match line.trim_start().strip_prefix('}') {
        Some(rest) => &line[..line.len() - rest.trim_start().len()],
        None => indent_of(line),
    };
    let indent = indent_of(line).len();
    let deeper = |l: &&String| l.trim().is_empty() || indent_of(l).len() > indent;
    let block = lines[end + 1..cursor].iter().take_while(deeper).count();
    let has_block = lines[end + 1..=cursor]
        .iter()
        .find(|l| !l.trim().is_empty())
        .is_some_and(|l| deeper(&l));
    let split = split_body(line);
    let opens = split.is_some_and(|(_, body)| body == "{");
    let mut push = |loss, text: String, end: usize| {
        let mut lines = vec![String::new(); end + 1 - start];
        lines[0] = text;
        // More than one line also drops lines that may be right.
        let loss = if end > start { Loss::Block } else { loss };
        out.push(Edit { loss, start, lines });
    };
    // A finished import or macro call would name something that is not there, and no graph loads then.
    let word = line.split_whitespace().next().unwrap_or_default();
    if word != "import" && !word.starts_with('@') {
        let closers =
            super::open_closers(split.map_or(line, |(header, _)| header)).unwrap_or_default();
        let header = split.map_or(line, |(header, _)| header);
        // Lines that stand deeper than a header with no `{` are its body.
        let body = if opens || has_block { " {" } else { " {}" };
        if !opens {
            // Inside the closers that end the line (`List[]`), and after them.
            let stem = line.trim_end_matches([')', ']', '}']);
            push(
                Loss::Nothing,
                format!("{stem} {UNFINISHED}{}{closers}", &line[stem.len()..]),
                end,
            );
            push(Loss::Nothing, format!("{line} {UNFINISHED}{closers}"), end);
        }
        for text in [
            // First, because the `{` of `for x in {` starts a map and takes the lines after it.
            format!("{header} {UNFINISHED}{closers}{body}"),
            format!("{header}{closers}{body}"),
        ] {
            push(Loss::Nothing, text, end);
        }
    }
    if let Some(bound) = bound_name(line) {
        push(Loss::Statement, bound, end);
    }
    if opens {
        let head = if lead.ends_with(['}', ' ']) && lead.contains('}') {
            "else {"
        } else {
            "if true {"
        };
        push(Loss::Statement, format!("{lead}{head}"), end);
    }
    push(Loss::Blank, String::new(), end);
    // The whole block, with the `}` that ends it.
    let after = end + 1 + block;
    let closed = opens && after < cursor && lines[after].trim() == "}";
    push(
        Loss::Block,
        String::new(),
        end + block + usize::from(closed),
    );
}

/// The white space that starts `line`.
fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// The 0-based line of the first lex or parse error of `lines`, whose last blocks are still open, or
/// `None` when they parse.
fn first_error(lines: &[String]) -> Option<usize> {
    parses(&super::close_brackets(lines.join("\n"))).err()
}
