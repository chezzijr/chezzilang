//! Completion outside a member context: import paths, `std.*` modules, and bare names.
//!
//! `completions` is the one entry point the LSP server calls. It picks the context in this order:
//!
//! 1. **Import path** — a line that starts with `import` (or `import … from`). The candidate
//!    module paths are the ONE module index: every embedded `std/**/*.chz`, the native std module
//!    names, and the project/dependency `.chz` files under the package roots. The item carries a
//!    `textEdit` range so a dotted path replaces what was typed, not just its last segment.
//! 2. **Member** — a real `.` token before the typed prefix (the existing checker member
//!    completion, unchanged).
//! 3. **Bare name** — the checker's own visible-name probe. The cursor line is rewritten at the
//!    same indent into `chezzi_completion := 0`, so the enclosing block's scope is preserved, and
//!    the probe records every name visible at that binder: locals, params, module fns, types,
//!    imported modules/values, variants, builtins and keywords. One scope source, no second walk.

use std::path::Path;

use crate::checker::{Member, MemberKind, NameHit, NameKind};

/// What a completion item denotes. The LSP server maps this to a `CompletionItemKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompletionKind {
    Field,
    Method,
    Function,
    Variant,
    Value,
    Const,
    Type,
    Module,
    Keyword,
}

/// One completion item from the editor layer, protocol-agnostic.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub label: String,
    pub kind: CompletionKind,
    pub detail: Option<String>,
    pub doc: Option<String>,
    /// Text to insert when it differs from `label` (a full dotted import path).
    pub insert_text: Option<String>,
    /// 0-based UTF-16 range on the cursor line this item replaces (the typed import path).
    pub replace: Option<(u32, u32)>,
}

impl Completion {
    fn from_member(m: Member) -> Self {
        let kind = match m.kind {
            MemberKind::Field => CompletionKind::Field,
            MemberKind::Method => CompletionKind::Method,
            MemberKind::Static | MemberKind::Fn => CompletionKind::Function,
            MemberKind::Variant => CompletionKind::Variant,
            MemberKind::Value => CompletionKind::Value,
            MemberKind::Const => CompletionKind::Const,
            MemberKind::Type => CompletionKind::Type,
        };
        Self {
            label: m.name,
            kind,
            detail: (!m.display.is_empty()).then_some(m.display),
            doc: m.doc,
            insert_text: None,
            replace: None,
        }
    }

    fn from_name(n: NameHit) -> Self {
        let kind = match n.kind {
            NameKind::Local => CompletionKind::Value,
            NameKind::Fn => CompletionKind::Function,
            NameKind::Type => CompletionKind::Type,
            NameKind::Variant => CompletionKind::Variant,
            NameKind::Module => CompletionKind::Module,
            NameKind::Keyword => CompletionKind::Keyword,
        };
        Self {
            label: n.name,
            kind,
            detail: (!n.display.is_empty()).then_some(n.display),
            doc: None,
            insert_text: None,
            replace: None,
        }
    }
}

/// The completion items for the cursor at a **0-based** LSP position: import path, then a member
/// context, else bare names. Empty when the line cannot be read or the buffer does not parse.
pub fn completions(path: &Path, source: &str, line: u32, character: u32) -> Vec<Completion> {
    let source = crate::lexer::strip_bom(source);
    let Some(line_str) = source.lines().nth(line as usize) else {
        return Vec::new();
    };
    let char_col = super::utf16_to_char_col(line_str, character);
    if let Some(items) = import_completions(path, line_str, char_col) {
        return items;
    }
    if super::completion::in_member_context(source, line as usize, char_col) {
        return super::completion(path, source, line, character)
            .into_iter()
            .map(Completion::from_member)
            .collect();
    }
    name_completions(path, source, line, character)
}

/// Module-path completion when the cursor is in an `import` line's module position. `None` when
/// the cursor is elsewhere (the caller then tries member/bare-name completion).
fn import_completions(entry: &Path, line_str: &str, char_col: usize) -> Option<Vec<Completion>> {
    let chars: Vec<char> = line_str.chars().collect();
    let char_col = char_col.min(chars.len());
    // The first non-whitespace word must be `import`.
    let kw = chars.iter().position(|c| !c.is_whitespace())?;
    if !chars[kw..].starts_with(&['i', 'm', 'p', 'o', 'r', 't']) {
        return None;
    }
    let after_kw = kw + "import".len();
    if chars.get(after_kw).is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    // A `from` after the cursor means the cursor is in the imported-name list, not a module path.
    let mod_start = match find_word(&chars, "from", after_kw) {
        Some(f) => {
            let mut s = f + "from".len();
            while s < chars.len() && chars[s].is_whitespace() {
                s += 1;
            }
            if char_col < s {
                return None;
            }
            s
        }
        None => after_kw,
    };
    let mut start = mod_start;
    while start < char_col && chars[start].is_whitespace() {
        start += 1;
    }
    let prefix: String = chars[start..char_col].iter().collect();
    if !prefix
        .chars()
        .all(|c| c.is_alphanumeric() || c == '_' || c == '.')
    {
        return None;
    }
    let replace = (utf16_at(&chars, start), utf16_at(&chars, char_col));
    let items = module_index(entry)
        .into_iter()
        .filter(|m| m.starts_with(&prefix))
        .map(|m| Completion {
            label: m.clone(),
            kind: CompletionKind::Module,
            detail: None,
            doc: None,
            insert_text: Some(m),
            replace: Some(replace),
        })
        .collect();
    Some(items)
}

/// Bare-name completion: rewrite the cursor line into a valid binder at the same indent, ask the
/// checker for the names visible there, and filter by the typed prefix.
fn name_completions(entry: &Path, source: &str, line: u32, character: u32) -> Vec<Completion> {
    let Some(line_str) = source.lines().nth(line as usize) else {
        return Vec::new();
    };
    let char_col = super::utf16_to_char_col(line_str, character);
    let chars: Vec<char> = line_str.chars().collect();
    let (prefix, _) = name_prefix(&chars, char_col);
    let indent: String = chars.iter().take_while(|c| c.is_whitespace()).collect();
    let repaired_line = format!("{indent}chezzi_completion := 0");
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
    let probe_col = indent.chars().count() as u32 + 1;
    let entry = entry.to_path_buf();
    let hits =
        crate::on_frontend_stack(move || names_inner(&entry, &repaired, line + 1, probe_col));
    hits.into_iter()
        .filter(|h| h.name.starts_with(&prefix))
        .map(Completion::from_name)
        .collect()
}

fn names_inner(path: &Path, source: &str, l1: u32, c1: u32) -> Vec<NameHit> {
    let Some(graph) = super::probe_graph(path, source, (l1 - 1) as usize) else {
        return Vec::new();
    };
    crate::checker::names_at(&graph, l1, c1)
}

/// The identifier characters immediately before the cursor and the index where they start.
fn name_prefix(chars: &[char], char_col: usize) -> (String, usize) {
    let is_ident = crate::lexer::is_word;
    let mut start = char_col.min(chars.len());
    while start > 0 && is_ident(chars[start - 1]) {
        start -= 1;
    }
    (
        chars[start..char_col.min(chars.len())].iter().collect(),
        start,
    )
}

/// The char index of the whole word `word` in `chars`, starting at `from`.
fn find_word(chars: &[char], word: &str, from: usize) -> Option<usize> {
    let needle: Vec<char> = word.chars().collect();
    if needle.is_empty() || from > chars.len() {
        return None;
    }
    let is_ident = crate::lexer::is_word;
    (from..=chars.len().saturating_sub(needle.len())).find(|&i| {
        chars[i..].starts_with(&needle)
            && (i == 0 || !is_ident(chars[i - 1]))
            && chars.get(i + needle.len()).is_none_or(|c| !is_ident(*c))
    })
}

fn utf16_at(chars: &[char], idx: usize) -> u32 {
    chars.iter().take(idx).map(|c| c.len_utf16() as u32).sum()
}

/// Every importable module path: embedded `std.*`, native std names, project `.chz` files, and
/// each dependency's modules under its alias. Sorted.
fn module_index(entry: &Path) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    for (rel, _) in crate::native::std_embed::STD_FILES {
        if let Some(stem) = rel.strip_suffix(".chz") {
            out.insert(format!("std.{}", stem.replace('/', ".")));
        }
    }
    for (name, _) in crate::native::MODULES {
        out.insert((*name).to_string());
    }
    let root = crate::resolver::find_root(entry);
    match crate::packages::load_project(&root).ok().flatten() {
        Some(set) => {
            for pkg in &set.packages {
                collect_modules(&pkg.root, "", &mut out);
                for (alias, dep_root) in &pkg.deps {
                    collect_modules(dep_root, alias, &mut out);
                }
            }
        }
        None => collect_modules(&root, "", &mut out),
    }
    out.into_iter().collect()
}

/// Add every `.chz` file under `dir` to `out`, dotted and prefixed. Skips hidden and generated
/// directories (`target`, `.worktrees`, `vendor`, `node_modules`).
fn collect_modules(dir: &Path, prefix: &str, out: &mut std::collections::BTreeSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if path.is_dir() {
            if name.starts_with('.')
                || matches!(name.as_ref(), "target" | "vendor" | "node_modules")
            {
                continue;
            }
            let next = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}.{name}")
            };
            collect_modules(&path, &next, out);
        } else if let Some(stem) = name.strip_suffix(".chz") {
            let dotted = if prefix.is_empty() {
                stem.to_string()
            } else {
                format!("{prefix}.{stem}")
            };
            out.insert(dotted);
        }
    }
}
