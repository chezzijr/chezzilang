//! Parameter-name inlay hints (`textDocument/inlayHint`): for each call argument in the buffer, the
//! declared parameter name to show before it (`add(1, "s")` → `add(a: 1, b: "s")`).
//!
//! The pairs come from the checker's own argument check (`Checker::record_param_hint`), which already
//! holds the bound argument and its declaration's labels — there is no second resolution of callees.
//! The editor only maps the recorded 1-based positions to 0-based UTF-16 and drops an argument the
//! user already labelled (`f(name=1)`), which `desugar` has already made positional.

use std::path::Path;

/// One inlay hint, ready for the protocol: 0-based line and UTF-16 column, and the text to insert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InlayHint {
    pub line: u32,
    pub col: u32,
    pub label: String,
}

/// Every parameter-name hint for `source` as the entry buffer. Empty when the buffer does not
/// resolve far enough to reach the calls, or when it has no labelled call arguments.
pub fn inlay_hints(path: &Path, source: &str) -> Vec<InlayHint> {
    let source = crate::lexer::strip_bom(source);
    // The whole buffer is wanted: "repair through" its last line so a half-typed tail still yields
    // the hints above it, exactly as hover does for its cursor line.
    let probe_line0 = source.lines().count();
    let path = path.to_path_buf();
    let source = source.to_string();
    crate::on_frontend_stack(move || inlay_inner(&path, &source, probe_line0))
}

fn inlay_inner(path: &Path, source: &str, probe_line0: usize) -> Vec<InlayHint> {
    let Some(graph) = super::probe_graph(path, source, probe_line0) else {
        return Vec::new();
    };
    crate::checker::inlay_hints(&graph)
        .into_iter()
        .filter(|h| !written_as_a_keyword_argument(source, h.line, h.col))
        .map(|h| {
            let (line, col, _, _) = super::span_range(source, h.line, h.col);
            InlayHint {
                line,
                col,
                label: h.label,
            }
        })
        .collect()
}

/// Whether the argument at the 1-based `(line, col)` was written as `name=value`. `desugar` resolves
/// the keyword into the positional slot the checker sees, so the text before the value is the only
/// record that the user already wrote the name; showing a hint there would duplicate it.
fn written_as_a_keyword_argument(source: &str, line: u32, col: u32) -> bool {
    let Some(text) = super::line_at(source, line.saturating_sub(1)) else {
        return false;
    };
    let chars: Vec<char> = text.chars().collect();
    let mut i = (col as usize).saturating_sub(1).min(chars.len());
    while i > 0 && chars[i - 1].is_whitespace() {
        i -= 1;
    }
    i > 0 && chars[i - 1] == '=' && chars.get(i.wrapping_sub(2)) != Some(&'=')
}
