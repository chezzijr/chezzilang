//! Resolver: the files of a program, on the disk or packed in a built binary (`chezzi build`).
//!
//! The resolver asks for a file only through [`is_file`] and [`read`], and for the path of a module
//! only through `canonical_or_abs`. Once a [`Bundle`] is installed, all of them answer from it, and
//! the disk of the machine that runs the program is never read.
//!
//! The paths in a bundle are made up: a file of the project has its path from the project root
//! (`src/main.chz`, which is also what a trace prints), and one of a dependency starts with
//! `<alias>@<number>`, so two packages never mix.

use super::{ModuleGraph, Package, PackageSet};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// All that a program needs besides std, which is in the binary already.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bundle {
    files: BTreeMap<PathBuf, String>,
    pub packages: PackageSet,
    /// The entry module, one of `files`.
    pub entry: PathBuf,
    /// The function to call after the top level of the entry module.
    pub entry_fn: Option<String>,
}

static INSTALLED: OnceLock<Bundle> = OnceLock::new();

/// The program of this process, when it comes from a bundle.
pub(super) fn installed() -> Option<&'static Bundle> {
    INSTALLED.get()
}

/// Is there a source file at `path`?
pub(super) fn is_file(path: &Path) -> bool {
    match installed() {
        Some(bundle) => bundle.files.contains_key(path),
        None => path.is_file(),
    }
}

/// The text of the source file at `path`.
pub(super) fn read(path: &Path) -> std::io::Result<String> {
    match installed() {
        Some(bundle) => bundle
            .files
            .get(path)
            .cloned()
            .ok_or_else(|| std::io::ErrorKind::NotFound.into()),
        None => std::fs::read_to_string(path),
    }
}

/// The first bytes of a packed bundle: a wrong length must not read other data as one.
const HEAD: &[u8] = b"chezzi bundle 1\n";

impl Bundle {
    /// The program of the checked `graph`. `entry_source` is the text of the entry module that was checked;
    /// every other module is read from the disk again.
    pub fn of(
        graph: &ModuleGraph,
        entry_source: &str,
        entry_fn: Option<&str>,
    ) -> Result<Bundle, String> {
        let old = &graph.packages;
        let roots: Vec<PathBuf> = (0..old.packages.len()).map(|i| new_root(old, i)).collect();
        let index = |root: &Path| old.packages.iter().position(|p| p.root == root);
        let new_of = |root: &Path| index(root).map(|i| roots[i].clone());
        let packages = PackageSet {
            packages: old
                .packages
                .iter()
                .zip(&roots)
                .map(|(package, root)| Package {
                    root: root.clone(),
                    deps: package
                        .deps
                        .iter()
                        .filter_map(|(alias, dep)| Some((alias.clone(), new_of(dep)?)))
                        .collect(),
                    libraries: Vec::new(),
                })
                .collect(),
        };
        let mut files = BTreeMap::new();
        let mut entry = None;
        for module in graph.modules.iter().filter(|m| !m.is_std()) {
            let path = &module.id.0;
            let package = old.of(path);
            if let Some((name, file)) = package.libraries.first() {
                return Err(format!(
                    "{} ships the shared library '{name}' ({}), and a built program cannot hold one",
                    package_name(old, package),
                    file.display()
                ));
            }
            let new = path
                .strip_prefix(&package.root)
                .ok()
                .zip(new_of(&package.root))
                .map(|(rel, root)| root.join(rel))
                .filter(|new| Some(&packages.of(new).root) == new_of(&package.root).as_ref())
                .ok_or_else(|| {
                    format!(
                        "{} is outside of its package {} (is it a link?)",
                        path.display(),
                        package.root.display()
                    )
                })?;
            if new.to_str().is_none() {
                return Err(format!("the path {} is not valid UTF-8", path.display()));
            }
            let is_entry = *path == graph.entry.0;
            let text = if is_entry {
                entry = Some(new.clone());
                entry_source.to_string()
            } else {
                read(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?
            };
            files.insert(new, text);
        }
        Ok(Bundle {
            files,
            packages,
            entry: entry.ok_or("a file of std cannot be built")?,
            entry_fn: entry_fn.map(str::to_string),
        })
    }

    /// Make this the program of the process: from now on the resolver reads no source file from the disk.
    pub fn install(self) -> &'static Bundle {
        INSTALLED.get_or_init(|| self)
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = HEAD.to_vec();
        put_path(&mut out, &self.entry);
        put_text(&mut out, self.entry_fn.as_deref().unwrap_or(""));
        put_len(&mut out, self.files.len());
        for (path, text) in &self.files {
            put_path(&mut out, path);
            put_text(&mut out, text);
        }
        put_len(&mut out, self.packages.packages.len());
        for package in &self.packages.packages {
            put_path(&mut out, &package.root);
            put_len(&mut out, package.deps.len());
            for (alias, root) in &package.deps {
                put_text(&mut out, alias);
                put_path(&mut out, root);
            }
        }
        out
    }

    /// The bundle that [`Bundle::to_bytes`] wrote. `None` when `bytes` is anything else.
    pub fn from_bytes(bytes: &[u8]) -> Option<Bundle> {
        let mut rest = bytes.strip_prefix(HEAD)?;
        let rest = &mut rest;
        let entry = take_path(rest)?;
        let entry_fn = Some(take_text(rest)?).filter(|name| !name.is_empty());
        let mut files = BTreeMap::new();
        for _ in 0..take_len(rest)? {
            files.insert(take_path(rest)?, take_text(rest)?);
        }
        let mut packages = Vec::new();
        for _ in 0..take_len(rest)? {
            let mut package = Package::single(take_path(rest)?);
            for _ in 0..take_len(rest)? {
                package.deps.push((take_text(rest)?, take_path(rest)?));
            }
            packages.push(package);
        }
        let whole = rest.is_empty() && !packages.is_empty() && files.contains_key(&entry);
        whole.then_some(Bundle {
            files,
            packages: PackageSet { packages },
            entry,
            entry_fn,
        })
    }
}

/// The alias by which another package imports `set.packages[index]`.
fn alias_of(set: &PackageSet, root: &Path) -> Option<String> {
    let mut deps = set.packages.iter().flat_map(|p| &p.deps);
    deps.find(|(_, dep)| dep == root)
        .map(|(alias, _)| alias.clone())
}

/// The root of package `index` in a bundle. The entry package is the first one.
fn new_root(set: &PackageSet, index: usize) -> PathBuf {
    match index {
        0 => PathBuf::new(),
        _ => {
            let alias = alias_of(set, &set.packages[index].root).unwrap_or_default();
            PathBuf::from(format!("{alias}@{index}"))
        }
    }
}

fn package_name(set: &PackageSet, package: &Package) -> String {
    match alias_of(set, &package.root) {
        Some(alias) => format!("the dependency '{alias}'"),
        None => "the project".to_string(),
    }
}

fn put_len(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&(n as u64).to_le_bytes());
}

fn put_text(out: &mut Vec<u8>, text: &str) {
    put_len(out, text.len());
    out.extend_from_slice(text.as_bytes());
}

fn put_path(out: &mut Vec<u8>, path: &Path) {
    put_text(out, path.to_str().expect("`Bundle::of` checked the paths"));
}

fn take_len(rest: &mut &[u8]) -> Option<usize> {
    let (n, after) = rest.split_first_chunk::<8>()?;
    *rest = after;
    u64::from_le_bytes(*n).try_into().ok()
}

fn take_text(rest: &mut &[u8]) -> Option<String> {
    let n = take_len(rest)?;
    let (text, after) = rest.split_at_checked(n)?;
    *rest = after;
    String::from_utf8(text.to_vec()).ok()
}

fn take_path(rest: &mut &[u8]) -> Option<PathBuf> {
    take_text(rest).map(PathBuf::from)
}
