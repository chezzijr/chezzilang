//! Find references and rename (`textDocument/references`, `textDocument/rename`).
//!
//! Both ride ONE checker pass (`checker::references`): the definition probe identifies the symbol
//! under the cursor, the references probe collects every value path and type-name occurrence in the
//! graph with what it resolves to, and two occurrences match when they resolve to the SAME
//! declaration span. Identity by declaration, never by spelling, so a same-named shadow is excluded.
//!
//! Rename is the same occurrence set turned into `textEdit` ranges per file. It refuses what it
//! cannot edit correctly: a new name that is not a free identifier, a symbol with no source
//! declaration (a builtin), a cursor on an import ALIAS (a name of its own), and a declaration in the
//! embedded stdlib (no writable file). An occurrence that spells an alias keeps its name; the member
//! token of each import (`helper` in `import helper as h`) is an occurrence too.

use std::path::{Path, PathBuf};

/// One file's edits for a rename: 0-based half-open UTF-16 ranges, all to be replaced by the new
/// name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileRename {
    pub path: PathBuf,
    pub edits: Vec<(u32, u32, u32, u32)>,
}

/// Every occurrence of the symbol at a **0-based** LSP position, declaration included, across every
/// module of the graph. Empty when the cursor is off a symbol or the symbol has no source
/// declaration (a builtin).
pub fn references(path: &Path, source: &str, line: u32, character: u32) -> Vec<super::Location> {
    let source = crate::lexer::strip_bom(source);
    let Some(line_str) = super::line_at(source, line) else {
        return Vec::new();
    };
    let char_col = super::utf16_to_char_col(line_str, character);
    let Some((l1, c1)) = super::token_at(source, line as usize, char_col) else {
        return Vec::new();
    };
    let path = path.to_path_buf();
    let source = source.to_string();
    crate::on_frontend_stack(move || references_inner(&path, &source, l1, c1))
}

fn references_inner(path: &Path, source: &str, l1: u32, c1: u32) -> Vec<super::Location> {
    let Some(graph) = super::probe_graph(path, source, (l1 - 1) as usize) else {
        return Vec::new();
    };
    let Some(refs) = crate::checker::references(&graph, l1, c1) else {
        return Vec::new();
    };
    let mut out = Vec::with_capacity(refs.hits.len());
    for hit in refs.hits {
        let Some((owner_path, owner_text)) = super::span_owner(&graph, path, source, hit) else {
            continue;
        };
        let (line, col, end_line, end_col) = super::span_range(&owner_text, hit.line, hit.col);
        out.push(super::Location {
            path: owner_path,
            line,
            col,
            end_line,
            end_col,
        });
    }
    out
}

/// Rename the symbol at a **0-based** LSP position to `new_name`, returning every file's edits.
///
/// An `Err` carries a message fit for the user (the protocol shows it). Nothing is written: the
/// caller applies the edits, so a refusal never touches the buffer.
pub fn rename(
    path: &Path,
    source: &str,
    line: u32,
    character: u32,
    new_name: &str,
) -> Result<Vec<FileRename>, String> {
    let source = crate::lexer::strip_bom(source);
    let Some(line_str) = super::line_at(source, line) else {
        return Err("nothing to rename at the cursor".to_string());
    };
    let char_col = super::utf16_to_char_col(line_str, character);
    let Some((l1, c1)) = super::token_at(source, line as usize, char_col) else {
        return Err("nothing to rename at the cursor".to_string());
    };
    let old_name = word_at(line_str, c1 as usize - 1)
        .ok_or_else(|| "nothing to rename at the cursor".to_string())?;
    validate_new_name(new_name)?;
    let path = path.to_path_buf();
    let source = source.to_string();
    crate::on_frontend_stack(move || rename_inner(&path, &source, l1, c1, &old_name))
}

fn rename_inner(
    path: &Path,
    source: &str,
    l1: u32,
    c1: u32,
    old_name: &str,
) -> Result<Vec<FileRename>, String> {
    let graph = super::probe_graph(path, source, (l1 - 1) as usize)
        .ok_or_else(|| "the buffer does not parse".to_string())?;
    let refs = crate::checker::references(&graph, l1, c1)
        .ok_or_else(|| "nothing to rename at the cursor".to_string())?;
    let (_, decl_text) = super::span_owner(&graph, path, source, refs.decl)
        .ok_or_else(|| "cannot rename a builtin or an embedded stdlib declaration".to_string())?;
    // An alias names a binding of its own, so its new name is not the declaration's.
    let decl_line = super::line_at(&decl_text, refs.decl.line - 1)
        .ok_or_else(|| "nothing to rename at the cursor".to_string())?;
    let decl_name = word_at(decl_line, refs.decl.col as usize - 1)
        .ok_or_else(|| "nothing to rename at the cursor".to_string())?;
    if decl_name != old_name {
        return Err(format!(
            "'{old_name}' is an alias of '{decl_name}'; rename the declaration or the alias itself"
        ));
    }
    let mut files: Vec<FileRename> = Vec::new();
    let mut index: std::collections::HashMap<PathBuf, usize> = std::collections::HashMap::new();
    for hit in refs.hits {
        let (owner_path, owner_text) =
            super::span_owner(&graph, path, source, hit).ok_or_else(|| {
                "cannot rename a builtin or an embedded stdlib declaration".to_string()
            })?;
        // A use of an alias (`h` after `import helper as h`) keeps its name.
        let text = super::line_at(&owner_text, hit.line - 1).unwrap_or_default();
        if word_at(text, hit.col as usize - 1).as_deref() != Some(old_name) {
            continue;
        }
        let (line, col, end_line, end_col) = super::span_range(&owner_text, hit.line, hit.col);
        let slot = *index.entry(owner_path.clone()).or_insert_with(|| {
            files.push(FileRename {
                path: owner_path,
                edits: Vec::new(),
            });
            files.len() - 1
        });
        files[slot].edits.push((line, col, end_line, end_col));
    }
    for f in &mut files {
        f.edits.sort_unstable();
        f.edits.dedup();
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// The identifier containing char index `col` (0-based) on `line`, when the cursor is on one.
fn word_at(line: &str, col: usize) -> Option<String> {
    let chars: Vec<char> = line.chars().collect();
    let is_word = crate::lexer::is_word;
    let col = col.min(chars.len());
    let start = if chars.get(col).is_some_and(|c| is_word(*c)) {
        col
    } else {
        col.checked_sub(1).filter(|i| is_word(chars[*i]))?
    };
    let mut start = start;
    while start > 0 && is_word(chars[start - 1]) {
        start -= 1;
    }
    let mut end = start;
    while end < chars.len() && is_word(chars[end]) {
        end += 1;
    }
    Some(chars[start..end].iter().collect())
}

/// A new name must be one bare identifier that the lexer does not read as a keyword.
fn validate_new_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return Err("the new name is empty".to_string());
    };
    if !(first.is_alphabetic() || first == '_') || !chars.all(crate::lexer::is_word) {
        return Err(format!("'{name}' is not a valid name"));
    }
    if crate::lexer::KEYWORDS.iter().any(|(kw, _)| *kw == name) {
        return Err(format!("'{name}' is a keyword"));
    }
    Ok(())
}
