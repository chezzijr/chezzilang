//! Completion outside a member context: import paths, `std.*` modules, and bare names.
//!
//! `completions` is the one entry point the LSP server calls. It picks the context in this order:
//!
//! 1. **Import** — a line that starts with `import`. A module path lists the ONE module index: every
//!    embedded `std/**/*.chz`, the native std module names, and the project/dependency `.chz` files
//!    under the package roots; the item carries a `textEdit` range so a dotted path replaces what was
//!    typed, not just its last segment. A name before `from` lists what that module exports, and one
//!    with no `from` yet lists every export ([`super::completion_imports`]).
//! 2. **Member** — a `.` or `?.` before the typed prefix ([`super::completion`]).
//! 3. **Bare name** — what [`crate::checker::names_at`] records at the placeholder: every visible name
//!    in an expression, types in a type, protocols in a bound, and the labels of a call's parameters.
//!    From three letters on, the names that need an import follow.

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
    /// The module a name that is not in scope comes from.
    pub module: Option<String>,
    /// The edit above the cursor's line that imports the name.
    pub import: Option<ImportEdit>,
}

/// Text to insert at a 0-based line and UTF-16 column.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImportEdit {
    pub line: u32,
    pub col: u32,
    pub text: String,
}

impl Completion {
    pub(super) fn from_member(m: Member) -> Self {
        let kind = match m.kind {
            MemberKind::Field => CompletionKind::Field,
            MemberKind::Method => CompletionKind::Method,
            MemberKind::Static | MemberKind::Fn => CompletionKind::Function,
            MemberKind::Variant => CompletionKind::Variant,
            MemberKind::Value => CompletionKind::Value,
            MemberKind::Const => CompletionKind::Const,
            MemberKind::Type => CompletionKind::Type,
            MemberKind::Module => CompletionKind::Module,
        };
        Self {
            label: m.name,
            kind,
            detail: (!m.display.is_empty()).then_some(m.display),
            doc: m.doc,
            insert_text: None,
            replace: None,
            module: None,
            import: None,
        }
    }

    fn keyword(word: &str) -> Self {
        Self::from_name(NameHit {
            name: word.to_string(),
            kind: NameKind::Keyword,
            display: String::new(),
        })
    }

    fn from_name(n: NameHit) -> Self {
        let kind = match n.kind {
            NameKind::Local | NameKind::Label => CompletionKind::Value,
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
            module: None,
            import: None,
        }
    }
}

/// The items of one completion request.
#[derive(Debug, Default)]
pub struct Completions {
    pub items: Vec<Completion>,
    /// Some project modules are not read yet: the client must ask again as the word grows.
    pub partial: bool,
}

impl From<Vec<Completion>> for Completions {
    fn from(items: Vec<Completion>) -> Self {
        Self {
            items,
            partial: false,
        }
    }
}

/// The completion items for the cursor at a **0-based** LSP position: import path, then a member
/// context, else bare names. Empty when the line cannot be read or completed.
pub fn completions(path: &Path, source: &str, line: u32, character: u32) -> Completions {
    let source = crate::lexer::strip_bom(source);
    let Some(line_str) = super::line_at(source, line) else {
        return Completions::default();
    };
    let char_col = super::utf16_to_char_col(line_str, character);
    if let Some(items) = import_completions(path, source, line as usize, line_str, char_col) {
        return items;
    }
    let chars: Vec<char> = line_str.chars().collect();
    if super::completion::member_start(&chars, char_col).is_some() {
        return super::completion(path, source, line, character)
            .into_iter()
            .map(Completion::from_member)
            .collect::<Vec<_>>()
            .into();
    }
    name_completions(path, source, line, line_str, char_col)
}

/// Completion in an `import` statement: a module path, a name the module exports, or `from`/`as`
/// after a name. `None` on any other line (the caller then tries member/bare-name completion).
///
/// The line must START with the lexer's own `Import` token: a char scan would also treat a line
/// inside a raw string as an import (and the item would rewrite the string's text), and would read
/// a `from` in a trailing comment as the import's `from`.
fn import_completions(
    entry: &Path,
    source: &str,
    line0: usize,
    line_str: &str,
    char_col: usize,
) -> Option<Completions> {
    use crate::lexer::{self, Token};
    let toks = lexer::tokenize_lossy(source).0;
    let mut line_toks = toks
        .iter()
        .filter(|t| t.span.line as usize == line0 + 1 && is_content(t));
    let kw_tok = line_toks.next()?;
    if kw_tok.kind != Token::Import {
        return None;
    }
    let chars: Vec<char> = line_str.chars().collect();
    let char_col = char_col.min(chars.len());
    let toks: Vec<_> = line_toks.collect();
    let col = |t: &lexer::Tok| t.span.col as usize - 1;
    let import_end = col(kw_tok) + "import".len();
    if char_col < import_end {
        return None;
    }
    let from = toks.iter().find(|t| t.kind == Token::From);
    let mod_start = match from {
        Some(f) if char_col >= col(f) + "from".len() => col(f) + "from".len(),
        Some(_) | None => {
            // The token before the name under the cursor says what may stand there.
            let (prefix, start) = name_prefix(&chars, char_col);
            let last = toks.iter().take_while(|t| col(t) < start).last();
            match last.map(|t| &t.kind) {
                // A name of the list, whose module is known.
                None | Some(Token::Comma) if from.is_some() => {
                    let members =
                        super::completion::members(entry, source, line0 as u32, start, &prefix);
                    return Some(
                        members
                            .into_iter()
                            .map(Completion::from_member)
                            .collect::<Vec<_>>()
                            .into(),
                    );
                }
                None | Some(Token::Dot) => import_end,
                Some(Token::Ident(_)) => {
                    let dotted = toks.iter().any(|t| t.kind == Token::Dot);
                    let words: &[&str] = if dotted { &["as"] } else { &["as", "from"] };
                    let words = words.iter().filter(|w| w.starts_with(&prefix));
                    return Some(
                        words
                            .map(|w| Completion::keyword(w))
                            .collect::<Vec<_>>()
                            .into(),
                    );
                }
                // A new name after `as`, or a list whose module is not written yet.
                Some(_) => return Some(Completions::default()),
            }
        }
    };
    // The typed dotted path AROUND the cursor. Replacing exactly this run keeps `std.` from
    // becoming `std.std.math` and stops `std.math|` from becoming `std.mathstd.math`: the range
    // ends at the run's end, not at the cursor.
    let is_path = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
    let mut start = char_col;
    while start > mod_start && is_path(chars[start - 1]) {
        start -= 1;
    }
    let mut end = char_col;
    while end < chars.len() && is_path(chars[end]) {
        end += 1;
    }
    let prefix: String = chars[start..char_col].iter().collect();
    let replace = (utf16_at(&chars, start), utf16_at(&chars, end));
    let modules = if prefix.starts_with('.') {
        relative_modules(entry)
    } else {
        module_index(entry)
    };
    let mut items: Vec<Completion> = modules
        .iter()
        .map(|m| &m.path)
        .filter(|m| m.starts_with(&prefix))
        .map(|m| Completion {
            label: m.clone(),
            kind: CompletionKind::Module,
            detail: None,
            doc: None,
            insert_text: Some(m.clone()),
            replace: Some(replace),
            module: None,
            import: None,
        })
        .collect();
    // A whole statement fits only where nothing follows the name (`import sq| as s`).
    let alone = toks.iter().all(|t| col(t) < end);
    if from.is_none() && alone && !prefix.contains('.') {
        let whole = super::completion_imports::import_statements(entry, modules, &prefix, replace);
        items.extend(whole.items);
        let partial = whole.partial;
        return Some(Completions { items, partial });
    }
    Some(items.into())
}

/// Bare-name completion: the names the checker finds at the cursor, filtered by the typed prefix.
fn name_completions(
    entry: &Path,
    source: &str,
    line: u32,
    line_str: &str,
    char_col: usize,
) -> Completions {
    let chars: Vec<char> = line_str.chars().collect();
    let (prefix, start) = name_prefix(&chars, char_col);
    let Some(list) = super::completion::probe(entry, source, line, start, crate::checker::names_at)
    else {
        return Completions::default();
    };
    let unimported =
        super::completion_imports::unimported_names(entry, source, line as usize, &prefix, &list);
    let partial = unimported.partial;
    let items = list
        .names
        .into_iter()
        .filter(|h| h.name.starts_with(&prefix))
        .map(Completion::from_name)
        .chain(unimported.items)
        .collect();
    Completions { items, partial }
}

/// Is `tok` written in the source? A layout token carries the position of a content token.
pub(super) fn is_content(tok: &crate::lexer::Tok) -> bool {
    use crate::lexer::Token;
    !matches!(
        tok.kind,
        Token::Newline | Token::BlockOpen | Token::BlockClose | Token::Eof
    )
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

/// The UTF-16 code-unit offset of char index `idx` on this line.
pub(super) fn utf16_at(chars: &[char], idx: usize) -> u32 {
    chars.iter().take(idx).map(|c| c.len_utf16() as u32).sum()
}

/// The most directory entries one completion request may visit. A buffer opened inside a huge
/// tree (a scratch script in `$HOME`, no manifest) would otherwise walk every directory there and
/// stall the server for seconds; past the cap the list is partial but the request stays bounded.
const MAX_INDEX_ENTRIES: usize = 20_000;

/// One importable module.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct ModuleEntry {
    /// The dotted path an import writes.
    pub path: String,
    /// The file of a project or dependency module; `None` for std.
    pub file: Option<std::path::PathBuf>,
}

/// Every importable module path: embedded `std.*`, native std names, the ENTRY package's `.chz`
/// files, and each of its DIRECT dependencies' modules under the dependency's alias. A dependency's
/// own modules and a transitive dependency are not importable by this package, so listing them
/// (as walking every package did) offered paths `chezzi check` rejects.
pub(super) fn module_index(entry: &Path) -> Vec<ModuleEntry> {
    let mut out = std::collections::BTreeSet::new();
    let mut budget = MAX_INDEX_ENTRIES;
    let std_module = |path| ModuleEntry { path, file: None };
    for (rel, _) in crate::native::std_embed::STD_FILES {
        let module = crate::native::std_embed::module_of(rel);
        out.insert(std_module(format!("std.{module}")));
    }
    for (name, _) in crate::native::MODULES {
        out.insert(std_module((*name).to_string()));
    }
    out.retain(|m| !crate::native::std_embed::is_internal(&m.path));
    let root = crate::resolver::find_root(entry);
    match crate::packages::load_project(&root) {
        Ok(Some(set)) => {
            let pkg = set.of(&root);
            collect_modules(&pkg.root, "", &mut out, &mut budget);
            for (alias, dep_root) in &pkg.deps {
                collect_modules(dep_root, alias, &mut out, &mut budget);
            }
        }
        // A manifest-less script: its directory is the root the resolver uses.
        _ => collect_modules(&root, "", &mut out, &mut budget),
    }
    out.into_iter().collect()
}

/// The modules in the directory of `entry` and below it, by their relative path (`.util`).
fn relative_modules(entry: &Path) -> Vec<ModuleEntry> {
    let mut out = std::collections::BTreeSet::new();
    let mut budget = MAX_INDEX_ENTRIES;
    // The resolver reads the directory of the file itself, not of a link to it.
    if let Some(dir) = crate::resolver::canonical_or_abs(entry).parent() {
        collect_modules(dir, "", &mut out, &mut budget);
    }
    out.into_iter()
        .map(|m| ModuleEntry {
            path: format!(".{}", m.path),
            ..m
        })
        .collect()
}

/// Add every `.chz` file under `dir` to `out`, dotted and prefixed, until `budget` runs out. Skips
/// hidden and generated directories (`target`, `.worktrees`, `vendor`, `node_modules`).
fn collect_modules(
    dir: &Path,
    prefix: &str,
    out: &mut std::collections::BTreeSet<ModuleEntry>,
    budget: &mut usize,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let stem = name.strip_suffix(".chz").unwrap_or(&name);
        // `import my-tool` is no import, and `std` names the standard library, never a project file.
        if !crate::lexer::is_name(stem) || (prefix.is_empty() && stem == "std") {
            continue;
        }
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
            collect_modules(&path, &next, out, budget);
        } else if name.ends_with(".chz") {
            let module = crate::native::std_embed::module_of(&name);
            let module = match (prefix, module.as_str()) {
                // The front file of the package root has no import path.
                ("", "") => continue,
                ("", _) => module,
                (_, "") => prefix.to_string(),
                (_, _) => format!("{prefix}.{module}"),
            };
            out.insert(ModuleEntry {
                path: module,
                file: Some(path),
            });
        }
    }
}
