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
use crate::native::std_embed::module_of;
use crate::resolver::ModuleGraph;

use super::completion_names::{
    Completion, Completions, ImportEdit, ModuleEntry, is_content, module_index,
};

/// The fewest letters that offer a name not in scope. Fewer would list most of std.
const MIN_PREFIX: usize = 3;

/// The most project modules read for their names. Past it only the first ones (by path) are offered:
/// a script in a directory with thousands of files must not stall on the first request.
const MAX_PROJECT_MODULES: usize = 300;

/// How long a module that parses and still does not load is left alone. The cause may be a file this
/// index does not know (a dependency of a dependency), so no file time tells when to look again.
const RETRY: Duration = Duration::from_secs(10);

/// How long one request reads project modules. A module with macros can take long, so a count alone
/// does not bound the wait. The next request reads the rest.
const READ_BUDGET: Duration = Duration::from_millis(500);

/// Items for a bare name that is not in scope: the exports that start with `prefix`, fit the place and
/// are bound to nothing here. Accepting one also imports it.
pub(super) fn unimported_names(
    entry: &Path,
    source: &str,
    line0: usize,
    prefix: &str,
    list: &NameList,
) -> Completions {
    let Some(place) = list.place else {
        return Completions::default();
    };
    if prefix.chars().count() < MIN_PREFIX {
        return Completions::default();
    }
    let toks = crate::lexer::tokenize_lossy(source).0;
    let (exports, partial) = matching(entry, module_index(entry), prefix);
    let items = exports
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
        .collect();
    Completions { items, partial }
}

/// Items for `import sq|` with no `from` yet: each completes the whole statement.
pub(super) fn import_statements(
    entry: &Path,
    modules: Vec<ModuleEntry>,
    prefix: &str,
    replace: (u32, u32),
) -> Completions {
    if prefix.is_empty() {
        return Completions::default();
    }
    let (exports, partial) = matching(entry, modules, prefix);
    let items = exports
        .into_iter()
        .map(|e| Completion {
            insert_text: Some(format!("{} from {}", e.member.name, e.module)),
            replace: Some(replace),
            module: Some(e.module),
            ..Completion::from_member(e.member)
        })
        .collect();
    Completions { items, partial }
}

/// Every export of `modules` whose name starts with `prefix`, sorted by name, then by module, and
/// whether some modules are still unread.
fn matching(entry: &Path, modules: Vec<ModuleEntry>, prefix: &str) -> (Vec<Export>, bool) {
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
        for (path, names) in project.exports(&entry, &modules, READ_BUDGET) {
            // Another project may reach the same file by another path.
            out.extend(names.iter().filter(named).map(|e| Export {
                module: path.clone(),
                ..e.clone()
            }));
        }
        out.sort_by(|a, b| (&a.member.name, &a.module).cmp(&(&b.member.name, &b.module)));
        (out, project.unread)
    })
}

/// What is known about the project's files, kept between requests.
#[derive(Default)]
struct Project {
    /// The paths each file imports, as it writes them, and the file time they were read at. `None`: it
    /// does not parse.
    imports: HashMap<PathBuf, (SystemTime, Option<Vec<String>>)>,
    names: HashMap<PathBuf, Names>,
    /// The last request left modules out, because its time was up.
    unread: bool,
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
    /// what changed is read again, until `budget` is spent: at least one module, so a later request
    /// always finds more read.
    fn exports<'a>(
        &'a mut self,
        entry: &Path,
        modules: &'a [ModuleEntry],
        budget: Duration,
    ) -> impl Iterator<Item = (&'a String, &'a Vec<Export>)> {
        let own = crate::resolver::canonical_or_abs(entry);
        let files: HashMap<&str, &PathBuf> = modules
            .iter()
            .filter_map(|m| Some((&*m.path, m.file.as_ref()?)))
            .collect();
        self.unread = false;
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
            found.push((&m.path, file, stamp));
        }
        // A module that failed before is tried after the others.
        stale.sort_by_key(|(_, file, _)| self.names.get(*file).is_some_and(|n| n.failed.is_some()));
        let wanted: Vec<&str> = stale.iter().map(|(path, ..)| *path).collect();
        let mut read = read_within(entry, &wanted, budget);
        for (path, file, stamp) in stale {
            let Some(exports) = read.remove(path) else {
                self.unread = true;
                continue;
            };
            let names = Names {
                stamp,
                failed: exports.is_none().then(Instant::now),
                exports: exports.unwrap_or_default(),
            };
            self.names.insert(file.clone(), names);
        }
        let names = &self.names;
        found.into_iter().filter_map(move |(path, file, stamp)| {
            // Not read since it changed: its old names may be gone.
            let names = names.get(file).filter(|n| n.stamp == stamp)?;
            Some((path, &names.exports))
        })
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
            // The index path of the directory of `file`: a front file is its directory.
            let front = file.file_name().and_then(|name| name.to_str());
            let front = front.is_some_and(|name| module_of(name).is_empty());
            let dir = if front {
                &*path
            } else {
                path.rsplit_once('.').map_or("", |(dir, _)| dir)
            };
            for import in self.imports[file].1.as_ref()? {
                // A dependency's module names its own package's modules without the alias.
                let alias = path.split('.').next().unwrap_or_default();
                let targets = if import.starts_with('.') {
                    vec![format!("{dir}{import}").trim_start_matches('.').to_string()]
                } else {
                    vec![import.clone(), format!("{alias}.{import}")]
                };
                for target in targets {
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

/// The module paths that `file` imports, as it writes them, or `None` when it does not parse.
fn read_imports(file: &Path) -> Option<Vec<String>> {
    let source = std::fs::read_to_string(file).ok()?;
    let toks = crate::lexer::tokenize(crate::lexer::strip_bom(&source)).ok()?;
    let module = crate::parser::parse(toks).ok()?;
    let paths = module.stmts.iter().filter_map(|s| {
        if let StmtKind::Import(
            Import::Module { path, relative, .. } | Import::From { path, relative, .. },
        ) = &s.kind
        {
            Some(crate::ast::written_path(path, *relative))
        } else {
            None
        }
    });
    Some(paths.collect())
}

/// What each of `modules` exports, `None` for one that does not load. A module not reached within
/// `budget` is left out. They are read in groups that grow, so modules that share imports are not
/// checked one by one. One that does not load fails its group, and the error does not always name it, so
/// that group is split until the bad ones are alone.
fn read_within<'m>(
    entry: &Path,
    modules: &[&'m str],
    budget: Duration,
) -> HashMap<&'m str, Option<Vec<Export>>> {
    let start = Instant::now();
    let mut read = HashMap::new();
    let (mut rest, mut size) = (modules, 1);
    while !rest.is_empty() {
        let (group, later) = rest.split_at(size.min(rest.len()));
        rest = later;
        let before = start.elapsed();
        let mut groups = vec![group];
        while let Some(group) = groups.pop() {
            if !read.is_empty() && start.elapsed() >= budget {
                return read;
            }
            if let Some(exports) = read_exports(entry, group) {
                read.extend(group.iter().map(|m| (*m, Some(Vec::new()))));
                for e in exports {
                    if let Some(Some(of)) = read.get_mut(&*e.module) {
                        of.push(e);
                    }
                }
            } else if let [one] = group {
                read.insert(*one, None);
            } else {
                let (left, right) = group.split_at(group.len() / 2);
                groups.extend([right, left]);
            }
        }
        // A larger group only while there is time for it: one group cannot be stopped.
        if (start.elapsed() - before) * 4 <= budget.saturating_sub(start.elapsed()) {
            size *= 2;
        }
    }
    read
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

#[cfg(test)]
mod tests {
    use super::*;

    /// With no time at all each request still reads one module more, a broken one does not stop the
    /// rest, and at the end every name is there.
    #[test]
    fn a_spent_budget_leaves_the_rest_to_the_next_request() {
        let dir = crate::test_support::TmpDir::new();
        let entry = dir.write("main.chz", "");
        for i in 0..6 {
            let import = if i % 3 == 1 {
                "import x from nowhere\n"
            } else {
                ""
            };
            dir.write(
                &format!("m{i}.chz"),
                &format!("{import}fn name{i}() {{}}\n"),
            );
        }
        let modules = module_index(&entry);
        let mut project = Project::default();
        let mut request = |budget| -> Vec<String> {
            let found = project.exports(&entry, &modules, budget);
            found
                .flat_map(|(_, names)| names.iter().map(|e| e.member.name.clone()))
                .collect()
        };
        let mut offered = Vec::new();
        for _ in 0..6 {
            offered.push(request(Duration::ZERO).len());
        }
        assert_eq!(offered, [1, 1, 2, 3, 3, 4]);
        assert_eq!(
            request(Duration::ZERO),
            ["name0", "name2", "name3", "name5"]
        );
    }
}
