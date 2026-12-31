//! Resolver: which file a dotted path names. The other direction, a file to its dotted path, is
//! [`std_embed::module_of`].

use super::bundle::is_file;
use super::{PackageSet, ResolvedImport, canonical_or_abs, std_override_root};
use crate::ast::{Import, written_path};
use crate::lexer::is_name;
use crate::native::std_embed;
use std::path::{Path, PathBuf};

/// The two files that module `segs` can be, relative to its root: `a/b.chz`, or the front file
/// `a/b/mod.chz` of the directory `a/b`.
fn files_of(segs: &[String]) -> [String; 2] {
    let path = segs.join("/");
    [format!("{path}.chz"), format!("{path}/mod.chz")]
}

/// The one of `files` that exists, or the first when neither does, for the "looked for" text of the
/// caller. Two files for one module are an error: neither may hide the other.
fn pick(
    files: [String; 2],
    shown: impl Fn(&str) -> String,
    exists: impl Fn(&str) -> bool,
) -> Result<String, String> {
    let [file, front] = files;
    match (exists(&file), exists(&front)) {
        (true, true) => Err(format!(
            "both {} and {} exist; keep one of them",
            shown(&file),
            shown(&front)
        )),
        (false, true) => Ok(front),
        (_, false) => Ok(file),
    }
}

fn pick_on_disk(root: &Path, files: [String; 2]) -> Result<String, String> {
    let shown = |rel: &str| root.join(rel).display().to_string();
    pick(files, shown, |rel| is_file(&root.join(rel)))
}

/// The file of module `segs` under `root`.
pub(super) fn locate(root: &Path, segs: &[String]) -> Result<PathBuf, String> {
    pick_on_disk(root, files_of(segs)).map(|rel| root.join(rel))
}

/// The file of `import <alias>`: the front file of the dependency at `root`, or `<alias>.chz`, the
/// name that the package itself imports that module by.
pub(super) fn locate_dependency(root: &Path, alias: &str) -> Result<PathBuf, String> {
    let files = [format!("{alias}.chz"), "mod.chz".to_string()];
    pick_on_disk(root, files).map(|rel| root.join(rel))
}

/// Is there a module `segs` under `root`? Two files for it count too.
pub(super) fn is_module(root: &Path, segs: &[String]) -> bool {
    locate(root, segs).map_or(true, |file| is_file(&file))
}

/// The file of `std.<segs>`, relative to the std directory. It is looked up where the text comes
/// from: in the tree of `$CHEZZI_STD`, else in the binary. An installed `chezzi` has no std on disk.
pub(super) fn locate_std(segs: &[String]) -> Result<String, String> {
    let files = files_of(segs);
    match std_override_root() {
        Some(root) => pick_on_disk(&root, files),
        None => pick(
            files,
            |rel| format!("std/{rel}"),
            |rel| std_embed::lookup(rel).is_some(),
        ),
    }
}

/// Map a dotted import path to a filesystem path. `std.*` resolves under `std_root`; everything
/// else under `project_root`. The file is **not** required to exist.
pub fn module_file(
    path: &[String],
    project_root: &Path,
    std_root: &Path,
) -> Result<PathBuf, String> {
    match path.split_first() {
        Some((head, segs)) if head == "std" => Ok(std_root.join(locate_std(segs)?)),
        _ => locate(project_root, path),
    }
}

/// The directory of the file `importer`, as segments from the package root `root`: what stands in
/// front of a relative import path. `None` when the file is not under the root.
pub(super) fn relative_prefix(importer: &Path, root: &Path) -> Option<Vec<String>> {
    // A root may be reached through a link, and an importer that is not saved yet has no canonical
    // path of its own, but its directory has one.
    let dir = canonical_or_abs(importer.parent()?);
    let dir = dir.strip_prefix(canonical_or_abs(root)).ok()?;
    let segs = dir.iter().map(|seg| seg.to_string_lossy().into_owned());
    Some(segs.collect())
}

/// Why an import cannot name `path`: a front file is imported by its directory, so that each module
/// has one path. `None` when the last segment is not `mod`.
pub(super) fn front_file_error(path: &[String], relative: Option<usize>) -> Option<String> {
    let (last, dir) = path.split_last()?;
    if last != "mod" || dir == ["std"] {
        return None;
    }
    // The path of the directory that the user can write, when there is one: the directory of the
    // importing file itself has only its path from the root, and `my-dir` is no path segment.
    let fix = match relative {
        Some(added) if added < dir.len() => Some(written_path(dir, relative)),
        Some(_) | None => {
            (!dir.is_empty() && dir.iter().all(|seg| is_name(seg))).then(|| dir.join("."))
        }
    };
    let path = written_path(path, relative);
    Some(match fix {
        Some(fix) => format!(
            "cannot import '{path}': mod.chz is the front file of its directory; write `import {fix}`"
        ),
        None => format!(
            "cannot import '{path}': mod.chz is the front file of a directory; rename it to import it by name"
        ),
    })
}

/// The directory whose modules the file `file` passes on: `Some` only for a front file.
fn front_dir(file: &Path) -> Option<&Path> {
    file.parent().filter(|_| file.ends_with("mod.chz"))
}

/// The name under which `import`, written in `importer`, is passed on to the importers of `importer`.
/// A front file passes on a module of its own directory that it imports whole under its own name, so
/// `shapes.circle` is always `shapes/circle.chz` or the directory `shapes/circle/`.
pub fn passed_on<'a>(importer: &Path, import: &'a ResolvedImport) -> Option<&'a str> {
    let dir = front_dir(importer)?;
    let Import::Module { path, alias, .. } = &import.import else {
        return None;
    };
    let name = path.last()?;
    let own_name = alias.as_ref().is_none_or(|a| a == name) && !name.starts_with('_');
    let child = || {
        files_of(std::slice::from_ref(name))
            .iter()
            .any(|file| canonical_or_abs(&dir.join(file)) == import.target.0)
    };
    (own_name && child()).then_some(name)
}

/// Does `importer` hold `import` for its importers? True for a module it passes on, and for the names
/// that a front file takes from its own directory. Such an import is used, although nothing names it.
pub fn is_for_importers(importer: &Path, import: &ResolvedImport) -> bool {
    match &import.import {
        Import::Module { .. } => passed_on(importer, import).is_some(),
        Import::From { .. } => {
            front_dir(importer).is_some_and(|dir| import.target.0.starts_with(dir))
        }
        Import::Variants { .. } => false,
    }
}

/// The path that the file `reader` writes to import the module that the file `importer` imports as
/// `path`. `None` when it can't: a dependency of a dependency, or a directory whose name is no
/// identifier.
pub fn path_for(
    packages: &PackageSet,
    reader: &Path,
    importer: &Path,
    path: &[String],
    target: &Path,
) -> Option<String> {
    if path[0] == "std" {
        return Some(path.join("."));
    }
    let writable = |segs: &[String]| !segs.is_empty() && segs.iter().all(|seg| is_name(seg));
    let (here, there) = (packages.of(reader), packages.of(importer));
    if here.root != there.root {
        let (alias, _) = here.deps.iter().find(|(_, root)| *root == there.root)?;
        let own = packages.of(target).root == there.root && writable(path);
        return own.then(|| format!("{alias}.{}", path.join(".")));
    }
    // A path that starts with the name of a dependency does not name the directory of that name.
    if writable(path) && here.dep(&path[0]).is_none() {
        return Some(path.join("."));
    }
    let below = path.strip_prefix(relative_prefix(reader, &here.root)?.as_slice())?;
    writable(below).then(|| format!(".{}", below.join(".")))
}

/// The path from the directory of the file `importer` to the module `path`, `.a.b`, when that is a
/// module that `importer` can import so.
pub(super) fn beside(importer: &Path, root: &Path, path: &[String]) -> Option<String> {
    relative_prefix(importer, root)?;
    let file = locate(importer.parent()?, path).ok()?;
    (is_file(&file) && canonical_or_abs(&file) != importer).then(|| written_path(path, Some(0)))
}

/// The path that the file `reader` writes to import the module `name` in the directory of the module
/// `home`: `shapes/circle.chz` for `shapes/mod.chz`, or for a plain `shapes.chz`. `None` when there is
/// no such module, or `reader` can't import it. The front file of the directory is `home` itself.
pub fn module_below(
    packages: &PackageSet,
    reader: &Path,
    home: &Path,
    name: &str,
) -> Option<String> {
    let dir = front_dir(home).map_or_else(|| home.with_extension(""), Path::to_path_buf);
    let file = locate(&dir, &[name.to_string()]).ok()?;
    let target = canonical_or_abs(&file);
    if name.starts_with('_') || name == "mod" || !is_file(&file) || target == reader {
        return None;
    }
    let mut path = relative_prefix(&file, &packages.of(home).root)?;
    // The front file of `name` is in the directory `name` already.
    if front_dir(&file).is_none() {
        path.push(name.to_string());
    }
    path_for(packages, reader, home, &path, &target)
}
