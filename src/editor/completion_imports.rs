//! Completion of names that are not imported yet: every name an importable module exports, with the
//! edit that imports it.
//!
//! The names come from the checker's export record ([`crate::checker::exports_at`]) on a synthetic
//! module that imports each candidate. The std modules never change, so they are read once, on the
//! first request. A project module is read again when its file, or one it imports, changes.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use crate::ast::{Import, StmtKind};
use crate::checker::{Export, MemberKind, NameList, NamePlace};
use crate::lexer::{Tok, Token};
use crate::resolver::ModuleGraph;

use super::completion_names::{Completion, ImportEdit, ModuleEntry, is_content, module_index};

/// The fewest letters that offer a name not in scope. Fewer would list most of std.
const MIN_PREFIX: usize = 3;

/// The most project modules read for their names. Past it only the first ones (by path) are offered:
/// a script in a directory with thousands of files must not stall on the first request.
const MAX_PROJECT_MODULES: usize = 300;

/// How long a module that parses and still does not load is left alone. The cause may be a file this
/// index does not know (a dependency of a dependency), so no file time tells when to look again.
const RETRY: Duration = Duration::from_secs(10);

/// Items for a bare name that is not in scope: the exports that start with `prefix`, fit the place and
/// are bound to nothing here. Accepting one also imports it.
pub(super) fn unimported_names(
    entry: &Path,
    source: &str,
    line0: usize,
    prefix: &str,
    list: &NameList,
) -> Vec<Completion> {
    let Some(place) = list.place else {
        return Vec::new();
    };
    if prefix.chars().count() < MIN_PREFIX {
        return Vec::new();
    }
    let toks = crate::lexer::tokenize_lossy(source).0;
    matching(entry, module_index(entry), prefix)
        .into_iter()
        .filter(|e| match place {
            // A protocol is not a value.
            NamePlace::Value => !e.protocol,
            NamePlace::Type | NamePlace::Pattern => e.member.kind == MemberKind::Type,
            NamePlace::Protocol => e.protocol,
        })
        .filter(|e| !list.bound.contains(&e.member.name))
        .map(|e| {
            let edit = import_edit(source, &toks, line0, &e.module, &e.member.name);
            Completion {
                module: Some(e.module),
                import: Some(edit),
                ..Completion::from_member(e.member)
            }
        })
        .collect()
}

/// Items for `import sq|` with no `from` yet: each completes the whole statement.
pub(super) fn import_statements(
    entry: &Path,
    modules: Vec<ModuleEntry>,
    prefix: &str,
    replace: (u32, u32),
) -> Vec<Completion> {
    if prefix.is_empty() {
        return Vec::new();
    }
    matching(entry, modules, prefix)
        .into_iter()
        .map(|e| Completion {
            insert_text: Some(format!("{} from {}", e.member.name, e.module)),
            replace: Some(replace),
            module: Some(e.module),
            ..Completion::from_member(e.member)
        })
        .collect()
}

/// Every export of `modules` whose name starts with `prefix`, sorted by name, then by module.
fn matching(entry: &Path, modules: Vec<ModuleEntry>, prefix: &str) -> Vec<Export> {
    let entry = entry.to_path_buf();
    let prefix = prefix.to_string();
    crate::on_frontend_stack(move || {
        // The names a std module gives depend on the module alone, so one index serves every buffer.
        static STD: OnceLock<Vec<Export>> = OnceLock::new();
        let std = STD.get_or_init(|| {
            let std = modules.iter().filter(|m| m.file.is_none());
            // The names of the prelude are global.
            let std = std.filter(|m| m.path != "std.prelude");
            let paths: Vec<&str> = std.map(|m| &*m.path).collect();
            read_exports(&entry, &paths).unwrap_or_default()
        });
        let named = |e: &&Export| e.member.name.starts_with(&prefix);
        let mut out: Vec<Export> = std.iter().filter(named).cloned().collect();
        static PROJECT: Mutex<Option<Project>> = Mutex::new(None);
        let mut project = PROJECT.lock().unwrap_or_else(PoisonError::into_inner);
        let project = project.get_or_insert_default();
        for (path, names) in project.exports(&entry, &modules) {
            // Another project may reach the same file by another path.
            out.extend(names.iter().filter(named).map(|e| Export {
                module: path.clone(),
                ..e.clone()
            }));
        }
        out.sort_by(|a, b| (&a.member.name, &a.module).cmp(&(&b.member.name, &b.module)));
        out
    })
}

/// What is known about the project's files, kept between requests.
#[derive(Default)]
struct Project {
    /// The paths each file imports, and the file time they were read at. `None`: it does not parse.
    imports: HashMap<PathBuf, (SystemTime, Option<Vec<String>>)>,
    names: HashMap<PathBuf, Names>,
}

/// What one project file exports.
struct Names {
    /// The [`stamp`] of the files it was read from.
    stamp: u64,
    exports: Vec<Export>,
    /// When it last failed to load.
    failed: Option<Instant>,
}

/// The canonical path and the time of each file looked at in one request; `None` when it is gone.
type OnDisk<'f> = HashMap<&'f PathBuf, Option<(PathBuf, SystemTime)>>;

impl Project {
    /// The exports of each project module in `modules` that the entry can import, by module path. Only
    /// what changed is read again, all of it in one check.
    fn exports<'a>(
        &'a mut self,
        entry: &Path,
        modules: &'a [ModuleEntry],
    ) -> impl Iterator<Item = (&'a String, &'a Vec<Export>)> {
        let own = crate::resolver::canonical_or_abs(entry);
        let files: HashMap<&str, &PathBuf> = modules
            .iter()
            .filter_map(|m| Some((&*m.path, m.file.as_ref()?)))
            .collect();
        let mut found = Vec::new();
        let mut stale = Vec::new();
        let mut on_disk = HashMap::new();
        let project = modules.iter().filter(|m| m.file.is_some());
        for m in project.take(MAX_PROJECT_MODULES) {
            let Some(stamp) = self.stamp(m, &files, &own, &mut on_disk) else {
                continue;
            };
            let file = files[&*m.path];
            let known = self.names.get(file).is_some_and(|n| {
                n.stamp == stamp && n.failed.is_none_or(|at| at.elapsed() < RETRY)
            });
            if !known {
                stale.push((&*m.path, file, stamp));
            }
            found.push((&m.path, file));
        }
        let wanted: Vec<&str> = stale.iter().map(|(path, ..)| *path).collect();
        let loaded = loadable(entry, &wanted);
        let mut exports: HashMap<String, Vec<Export>> = HashMap::new();
        for e in read_exports(entry, &loaded).unwrap_or_default() {
            exports.entry(e.module.clone()).or_default().push(e);
        }
        for (path, file, stamp) in stale {
            let names = Names {
                stamp,
                exports: exports.remove(path).unwrap_or_default(),
                failed: (!loaded.contains(&path)).then(Instant::now),
            };
            self.names.insert(file.clone(), names);
        }
        let names = &self.names;
        found
            .into_iter()
            .filter_map(|(path, file)| Some((path, &names.get(file)?.exports)))
    }

    /// A value that changes when `module` or a project file it reaches does. `None` when the entry
    /// cannot import it: one of the files does not parse, or is the entry itself.
    fn stamp<'f>(
        &mut self,
        module: &ModuleEntry,
        files: &HashMap<&str, &'f PathBuf>,
        own: &Path,
        on_disk: &mut OnDisk<'f>,
    ) -> Option<u64> {
        let mut reached = HashSet::new();
        let mut times = Vec::new();
        let mut todo = vec![module.path.clone()];
        while let Some(path) = todo.pop() {
            let file = files[&*path];
            let found = on_disk.entry(file).or_insert_with(|| {
                let time = std::fs::metadata(file).and_then(|m| m.modified()).ok()?;
                Some((crate::resolver::canonical_or_abs(file), time))
            });
            let (canonical, time) = found.as_ref()?;
            let time = *time;
            if canonical == own {
                return None;
            }
            if !reached.insert(canonical.clone()) {
                continue;
            }
            if self.imports.get(file).is_none_or(|(read, _)| *read != time) {
                self.imports
                    .insert(file.clone(), (time, read_imports(file)));
            }
            times.push((file, time));
            for import in self.imports[file].1.as_ref()? {
                // A dependency's module names its own package's modules without the alias.
                let alias = path.split('.').next().unwrap_or_default();
                for target in [import.clone(), format!("{alias}.{import}")] {
                    if files.contains_key(&*target) {
                        todo.push(target);
                    }
                }
            }
        }
        times.sort();
        let mut stamp = std::hash::DefaultHasher::new();
        times.hash(&mut stamp);
        Some(stamp.finish())
    }
}

/// The module paths that `file` imports, or `None` when it does not parse.
fn read_imports(file: &Path) -> Option<Vec<String>> {
    let source = std::fs::read_to_string(file).ok()?;
    let toks = crate::lexer::tokenize(crate::lexer::strip_bom(&source)).ok()?;
    let module = crate::parser::parse(toks).ok()?;
    let paths = module.stmts.iter().filter_map(|s| {
        if let StmtKind::Import(Import::Module { path, .. } | Import::From { path, .. }) = &s.kind {
            Some(path.join("."))
        } else {
            None
        }
    });
    Some(paths.collect())
}

/// The ones of `modules` that load. One that does not fails the graph of every group it is in, and the
/// error does not always name it, so a failing group is split until the bad ones are alone.
fn loadable<'m>(entry: &Path, modules: &[&'m str]) -> Vec<&'m str> {
    if modules.is_empty() || import_all(entry, modules).is_some() {
        return modules.to_vec();
    }
    if modules.len() == 1 {
        return Vec::new();
    }
    let (left, right) = modules.split_at(modules.len() / 2);
    let mut out = loadable(entry, left);
    out.extend(loadable(entry, right));
    out
}

/// What `modules` export. `None` when one of them does not load.
fn read_exports(entry: &Path, modules: &[&str]) -> Option<Vec<Export>> {
    if modules.is_empty() {
        return Some(Vec::new());
    }
    Some(crate::checker::exports_at(&import_all(entry, modules)?))
}

/// The graph of a module beside `entry` that imports each of `modules`. It is not a file: the entry
/// itself is excluded, and the name cannot be one that a module imports.
fn import_all(entry: &Path, modules: &[&str]) -> Option<ModuleGraph> {
    let source: String = modules
        .iter()
        .enumerate()
        .map(|(i, m)| format!("import {m} as m{i}\n"))
        .collect();
    let beside = entry.with_file_name("chezzi completion index.chz");
    super::editor_graph(&beside, &source).ok()
}

/// The edit that imports `name` from `module` for a use on `line0`: it extends an import of that
/// module above the line, else adds a line after the last import above it, else before the first
/// statement and the comment that belongs to it.
fn import_edit(source: &str, toks: &[Tok], line0: usize, module: &str, name: &str) -> ImportEdit {
    let mut last_import = None;
    for (i, tok) in toks.iter().enumerate() {
        let line = tok.span.line as usize;
        if line > line0 {
            break;
        }
        if tok.kind != Token::Import || tok.span.col != 1 {
            continue;
        }
        last_import = Some(line);
        let stmt: Vec<&Tok> = toks[i + 1..]
            .iter()
            .take_while(|t| t.span.line as usize == line)
            .filter(|t| is_content(t))
            .collect();
        let Some(from) = stmt.iter().position(|t| t.kind == Token::From) else {
            continue;
        };
        let path: String = stmt[from + 1..]
            .iter()
            .filter_map(|t| ident(t).or_else(|| t.kind.lexeme()))
            .collect();
        if path == module
            && let Some(last) = from.checked_sub(1).map(|at| stmt[at])
            && let Some(word) = ident(last)
        {
            let text = super::line_at(source, line as u32 - 1).unwrap_or_default();
            let chars: Vec<char> = text.chars().collect();
            let end = last.span.col as usize - 1 + word.chars().count();
            return ImportEdit {
                line: line as u32 - 1,
                col: super::completion_names::utf16_at(&chars, end),
                text: format!(", {name}"),
            };
        }
    }
    let line = last_import.unwrap_or_else(|| {
        let first = toks.iter().find(|t| is_content(t));
        let first = first.map_or(line0, |t| (t.span.line as usize - 1).min(line0));
        let lines: Vec<&str> = source.lines().collect();
        let comment = |l: &&&str| l.starts_with('#') && !l.starts_with("#!");
        first - lines[..first].iter().rev().take_while(comment).count()
    });
    ImportEdit {
        line: line as u32,
        col: 0,
        text: format!("import {name} from {module}\n"),
    }
}

/// The text of an identifier token.
fn ident(tok: &Tok) -> Option<&str> {
    if let Token::Ident(word) = &tok.kind {
        Some(word)
    } else {
        None
    }
}
