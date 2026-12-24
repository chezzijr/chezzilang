//! Completion: the code above the cursor with its unfinished statements replaced, so that one of them
//! (`b := 1 +`) does not hide the names and members below it.
//!
//! The parser stops at the first error and reports it on the unfinished line or on the next line with
//! code. Of the ways to replace a statement near it that help, the ones that lose least are compared, and
//! the one that lets the parser get furthest is kept. Line numbers never change.

use super::completion::parses;
use crate::checker::PROBE_BINDER;

/// How many texts one request may parse for its repairs: a file full of open brackets must not stall
/// the editor.
const MAX_PARSES: usize = 60;

/// What stands in for a missing expression or type. Nothing declares it, so what holds it is known and
/// its type is not.
const UNFINISHED: &str = "chezzi_unfinished";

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
    if let Some(previous) = previous.filter(|_| at < cursor) {
        edits.push(outdent(lines, at, previous, cursor));
    }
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
    let indent = indent_of(line);
    let deeper = |l: &&String| l.trim().is_empty() || indent_of(l).len() > indent.len();
    let block = lines[end + 1..cursor].iter().take_while(deeper).count();
    let has_block = lines[end + 1..=cursor]
        .iter()
        .find(|l| !l.trim().is_empty())
        .is_some_and(|l| deeper(&l));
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
        let closers = super::open_closers(line).unwrap_or_default();
        let header = line.trim_end_matches(':');
        let body = if has_block { ":" } else { ": pass" };
        for text in [
            format!("{line} {UNFINISHED}{closers}"),
            format!("{header}{closers}{body}"),
            format!("{header} {UNFINISHED}{closers}{body}"),
        ] {
            push(Loss::Nothing, text, end);
        }
    }
    if let Some((name, _)) = line.split_once(":=")
        && crate::lexer::is_name(name.trim())
    {
        push(Loss::Statement, format!("{name}:= {UNFINISHED}"), end);
    }
    let head = if has_block { "if true {" } else { "pass" };
    push(Loss::Statement, format!("{indent}{head}"), end);
    push(Loss::Blank, String::new(), end);
    push(Loss::Block, format!("{indent}pass"), end + block);
    push(Loss::Block, String::new(), end + block);
}

/// The too deep block at `at`, moved to the indent of the line `previous`.
fn outdent(lines: &[String], at: usize, previous: usize, cursor: usize) -> Edit {
    let from = indent_of(&lines[at]);
    let to = indent_of(&lines[previous]);
    let block = lines[at..cursor].iter().map_while(|line| {
        let rest = line.strip_prefix(from).map(|rest| format!("{to}{rest}"));
        rest.or_else(|| line.trim().is_empty().then(String::new))
    });
    Edit {
        loss: Loss::Nothing,
        start: at,
        lines: block.collect(),
    }
}

/// The white space that starts `line`.
fn indent_of(line: &str) -> &str {
    &line[..line.len() - line.trim_start().len()]
}

/// The 0-based line of the first lex or parse error, or `None` when `lines` parse.
fn first_error(lines: &[String]) -> Option<usize> {
    parses(&lines.join("\n")).err()
}
