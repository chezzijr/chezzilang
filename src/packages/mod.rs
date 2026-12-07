//! Package sources: resolve a project's `[dependencies]` into a `resolver::PackageSet`.
//!
//! The flow is deliberately small:
//!
//! ```text
//! chezzi.toml  --fetch-->  .chezzi/packages/<slug>-<rev>/  --load-->  PackageSet
//!       \                    ^                    /
//!        \               chezzi.lock  ----------
//! ```
//!
//! * `fetch` is the only step that touches the network (and only for `git` sources).
//! * `load` is pure filesystem: `run`, `check`, `test` and the LSP call it and never fetch.
//! * `vendor` copies the fetched trees into `vendor/`, so CI can run with no cache.
//! * A path dependency is local, unlocked and dev-only; a git dependency is pinned to a full commit
//!   in `chezzi.lock`.

use crate::manifest::{DepSource, Library, Manifest};
use crate::resolver::{Package, PackageSet};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

pub mod cli;
mod git;
mod lock;
#[cfg(test)]
mod tests;

pub use lock::{Lock, LockedPackage};

/// Read and parse a `chezzi.toml`.
pub fn read_manifest(path: &Path) -> Result<Manifest, String> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    crate::manifest::parse(&src).map_err(|e| format!("{}: {e}", path.display()))
}

/// The lock key for a git URL. One commit per source URL per project.
pub fn source_key(url: &str) -> String {
    format!("git+{url}")
}

/// A filesystem-safe, deterministic directory name for a source. No hashing: the name is readable
/// in `.chezzi/packages/` and stable across machines.
pub fn slug(source: &str) -> String {
    let s = source.strip_prefix("git+").unwrap_or(source);
    let s = s
        .strip_prefix("https://")
        .or_else(|| s.strip_prefix("http://"))
        .or_else(|| s.strip_prefix("ssh://"))
        .or_else(|| s.strip_prefix("git://"))
        .unwrap_or(s);
    let s = s.strip_prefix("git@").unwrap_or(s);
    let mut out = String::new();
    let mut dash = false;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            dash = false;
        } else if !dash && !out.is_empty() {
            out.push('-');
            dash = true;
        }
        if out.len() >= 60 {
            break;
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() {
        "pkg".to_string()
    } else {
        out
    }
}

/// Resolve `[dependencies]` into the package set the resolver consumes. Never runs git and never
/// writes the lock: a missing checkout is an error telling the user to run `chezzi fetch`. A
/// matching `vendor/` tree wins over `.chezzi/`.
pub fn load(project_root: &Path) -> Result<PackageSet, String> {
    load_from(project_root, true)
}

/// The package set for a project root, or `None` when it has no manifest (a standalone script).
/// One helper for the three callers so "manifest -> load, else one root" lives in one place.
pub fn load_project(root: &Path) -> Result<Option<PackageSet>, String> {
    if root.join("chezzi.toml").is_file() {
        load(root).map(Some)
    } else {
        Ok(None)
    }
}

/// `prefer_vendor` is false only for `vendor` itself, which must resolve from the cache: reading
/// its own marker would copy nothing and then delete every vendored package, and a stale marker
/// would block the very command that repairs it.
fn load_from(project_root: &Path, prefer_vendor: bool) -> Result<PackageSet, String> {
    let root = canonical_dir(project_root)?;
    let manifest = read_manifest(&root.join("chezzi.toml"))?;
    let lock = Lock::read(&root.join("chezzi.lock"))?;
    let vendor = Lock::read(&root.join("vendor").join(".chezzi-vendor"))?;

    let base = match vendor {
        Some(v) if prefer_vendor => {
            if let Some(l) = &lock
                && l != &v
            {
                return Err(
                    "vendor/ is out of date with chezzi.lock; run 'chezzi vendor'".to_string(),
                );
            }
            root.join("vendor")
        }
        Some(_) | None => root.join(".chezzi").join("packages"),
    };

    let mut set = PackageSet {
        packages: vec![Package::single(root.clone())],
    };
    let mut stack = Vec::new();
    load_walk(&root, &manifest, lock.as_ref(), &base, &mut set, &mut stack)?;
    Ok(set)
}

fn load_walk(
    pkg_root: &Path,
    manifest: &Manifest,
    lock: Option<&Lock>,
    base: &Path,
    set: &mut PackageSet,
    stack: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let canonical = canonical_dir(pkg_root)?;
    if stack.contains(&canonical) {
        return Err(format!(
            "dependency cycle: {} depends on itself",
            canonical.display()
        ));
    }
    stack.push(canonical.clone());

    let idx = set
        .packages
        .iter()
        .position(|p| p.root == canonical)
        .ok_or_else(|| {
            format!(
                "internal: package {} was not registered",
                canonical.display()
            )
        })?;

    let mut deps = Vec::new();
    for dep in &manifest.dependencies {
        let child = match &dep.source {
            DepSource::Path(p) => canonical_dir(&canonical.join(p)).map_err(|_| {
                format!(
                    "dependency '{}' at {} points at a missing path '{p}'",
                    dep.alias,
                    canonical.display()
                )
            })?,
            DepSource::Git { url, .. } => {
                let key = source_key(url);
                let rev = lock.and_then(|l| l.get(&key)).ok_or_else(|| {
                    format!(
                        "dependency '{}' is not fetched; run 'chezzi fetch'",
                        dep.alias
                    )
                })?;
                let dir = base.join(format!("{}-{}", slug(url), short_rev(rev)));
                canonical_dir(&dir).map_err(|_| {
                    format!(
                        "dependency '{}' is not fetched; run 'chezzi fetch'",
                        dep.alias
                    )
                })?
            }
        };
        let child_manifest = read_manifest(&child.join("chezzi.toml"))
            .map_err(|e| format!("dependency '{}': {e}", dep.alias))?;
        if !set.packages.iter().any(|p| p.root == child) {
            set.packages.push(Package::single(child.clone()));
        }
        load_walk(&child, &child_manifest, lock, base, set, stack)?;
        deps.push((dep.alias.clone(), child));
    }

    stack.pop();
    set.packages[idx].deps = deps;
    set.packages[idx].libraries = select_libraries(manifest, &canonical)?;
    Ok(())
}

/// How `fetch_walk` may resolve and repair checkouts.
///
/// One mode value instead of several booleans, because the three commands promise different
/// things: `fetch` may use the network, `fetch --locked` may only use the lock, and `vendor` must
/// work offline from a cache that is already complete.
#[derive(Clone, Copy)]
enum Mode {
    /// `chezzi fetch`: the manifest is authoritative. Resolve tags and clone; repair only with
    /// `--force`.
    Fetch { force: bool },
    /// `chezzi fetch --locked`: resolve nothing; the lock must already agree with the manifest.
    Locked,
    /// `chezzi vendor`: no network at all. A missing or modified cache is named, never repaired.
    Offline,
}

/// Resolve every git dependency to a commit, fetch it into `.chezzi/packages/`, and write
/// `chezzi.lock`. `locked` refuses to resolve a tag or accept a path source; `force` allows a
/// dirty or moved checkout to be replaced instead of named as an error.
pub fn fetch(project_root: &Path, locked: bool, force: bool) -> Result<Lock, String> {
    let root = canonical_dir(project_root)?;
    let mode = if locked {
        Mode::Locked
    } else {
        Mode::Fetch { force }
    };
    let (lock, existing) = walk_manifest(&root, mode)?;
    if locked && existing.as_ref() != Some(&lock) {
        return Err(
            "--locked: chezzi.toml and chezzi.lock disagree; run 'chezzi fetch'".to_string(),
        );
    }
    if !locked {
        let lock_path = root.join("chezzi.lock");
        if !lock.is_empty() || lock_path.exists() {
            lock.write(&lock_path)?;
        }
    }
    Ok(lock)
}

/// Walk every manifest reachable from the project root with `mode`, returning the resolved lock and
/// the lock as it was on disk.
fn walk_manifest(project_root: &Path, mode: Mode) -> Result<(Lock, Option<Lock>), String> {
    let root = canonical_dir(project_root)?;
    let manifest = read_manifest(&root.join("chezzi.toml"))?;
    let existing = Lock::read(&root.join("chezzi.lock"))?;
    let mut lock = existing.clone().unwrap_or_default();
    let mut used = HashSet::new();
    let mut stack = Vec::new();
    fetch_walk(
        &root, &root, &manifest, &mut lock, mode, false, &mut used, &mut stack,
    )?;
    // Vendor copies exactly the lock it reads, so it must not prune: the marker it writes has to
    // equal `chezzi.lock`, which is what `run` compares against.
    if !matches!(mode, Mode::Offline) {
        lock.retain_sources(&used);
    }
    Ok((lock, existing))
}

#[allow(clippy::too_many_arguments)]
fn fetch_walk(
    project_root: &Path,
    pkg_root: &Path,
    manifest: &Manifest,
    lock: &mut Lock,
    mode: Mode,
    from_git: bool,
    used: &mut HashSet<String>,
    stack: &mut Vec<PathBuf>,
) -> Result<(), String> {
    let canonical = canonical_dir(pkg_root)?;
    if stack.contains(&canonical) {
        return Err(format!(
            "dependency cycle: {} depends on itself",
            canonical.display()
        ));
    }
    stack.push(canonical.clone());

    for dep in &manifest.dependencies {
        match &dep.source {
            DepSource::Path(p) => {
                if matches!(mode, Mode::Locked) {
                    return Err(format!(
                        "--locked: dependency '{}' is a path dependency (path sources cannot be locked; use a git source)",
                        dep.alias
                    ));
                }
                if from_git {
                    return Err(format!(
                        "dependency '{}': a git-sourced package may not declare a path dependency",
                        dep.alias
                    ));
                }
                let child = canonical_dir(&canonical.join(p)).map_err(|_| {
                    format!(
                        "dependency '{}' at {} points at a missing path '{p}'",
                        dep.alias,
                        canonical.display()
                    )
                })?;
                let cm = read_manifest(&child.join("chezzi.toml"))
                    .map_err(|e| format!("dependency '{}': {e}", dep.alias))?;
                fetch_walk(project_root, &child, &cm, lock, mode, false, used, stack)?;
            }
            DepSource::Git { url, tag, rev } => {
                let key = source_key(url);
                let commit = match mode {
                    // Vendor copies exactly what the lock resolved, even when the manifest moved on:
                    // the marker it writes must match the lock `run` will check.
                    Mode::Offline => lock.get(&key).map(str::to_string).ok_or_else(|| {
                        format!(
                            "dependency '{}' is not fetched; run 'chezzi fetch'",
                            dep.alias
                        )
                    })?,
                    Mode::Locked => {
                        let Some(lr) = lock.get(&key) else {
                            return Err(format!(
                                "--locked: dependency '{}' is not in chezzi.lock; run 'chezzi fetch'",
                                dep.alias
                            ));
                        };
                        if let Some(r) = rev {
                            git::validate_rev(r)
                                .map_err(|e| format!("dependency '{}': {e}", dep.alias))?;
                            if lr != r {
                                return Err(format!(
                                    "--locked: dependency '{}' pins {r}, but chezzi.lock has {lr}",
                                    dep.alias
                                ));
                            }
                        }
                        lr.to_string()
                    }
                    Mode::Fetch { .. } => {
                        if let Some(r) = rev {
                            git::validate_rev(r)
                                .map_err(|e| format!("dependency '{}': {e}", dep.alias))?;
                            r.clone()
                        } else {
                            // The manifest is authoritative. Re-resolve the tag so a changed tag (or a
                            // tag moved upstream) updates the lock instead of being ignored forever.
                            git::resolve_tag(url, tag.as_deref())
                                .map_err(|e| format!("dependency '{}': {e}", dep.alias))?
                                .1
                        }
                    }
                };

                let dir = cache_dir(project_root, url, &commit);
                git::ensure_checkout(url, &commit, &dir, mode)
                    .map_err(|e| format!("dependency '{}': {e}", dep.alias))?;
                lock.set(&key, &commit);
                used.insert(key);
                let cm = read_manifest(&dir.join("chezzi.toml"))
                    .map_err(|e| format!("dependency '{}': {e}", dep.alias))?;
                fetch_walk(project_root, &dir, &cm, lock, mode, true, used, stack)?;
            }
        }
    }

    stack.pop();
    Ok(())
}

/// Copy every fetched git package into `vendor/` and write `vendor/.chezzi-vendor`, so a fresh
/// checkout needs no network. Path dependencies are local and are not vendored.
pub fn vendor(project_root: &Path, locked: bool) -> Result<(), String> {
    let root = canonical_dir(project_root)?;
    let (lock, existing) = walk_manifest(&root, Mode::Offline)?;
    if locked && existing.as_ref() != Some(&lock) {
        return Err(
            "--locked: chezzi.toml and chezzi.lock disagree; run 'chezzi fetch'".to_string(),
        );
    }
    let set = load_from(&root, false)?;
    let cache = root.join(".chezzi").join("packages");
    let vendor = root.join("vendor");
    std::fs::create_dir_all(&vendor)
        .map_err(|e| format!("cannot create {}: {e}", vendor.display()))?;

    let mut keep = HashSet::new();
    for pkg in &set.packages {
        if pkg.root == root || !pkg.root.starts_with(&cache) {
            continue;
        }
        let Some(name) = pkg.root.file_name() else {
            continue;
        };
        keep.insert(name.to_os_string());
        let dst = vendor.join(name);
        if dst.exists() {
            std::fs::remove_dir_all(&dst)
                .map_err(|e| format!("cannot replace {}: {e}", dst.display()))?;
        }
        copy_dir(&pkg.root, &dst)?;
    }

    for entry in
        std::fs::read_dir(&vendor).map_err(|e| format!("cannot read {}: {e}", vendor.display()))?
    {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", vendor.display()))?;
        if entry.file_name() == ".chezzi-vendor" || keep.contains(&entry.file_name()) {
            continue;
        }
        let path = entry.path();
        if path.is_dir() {
            std::fs::remove_dir_all(&path)
                .map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
        }
    }

    lock.write(&vendor.join(".chezzi-vendor"))
}

/// Add a dependency line to `chezzi.toml` (the caller has already resolved `alias`). Kept here so
/// the CLI never edits the manifest text itself.
pub(crate) fn insert_dependency_line(text: &str, line: &str) -> Result<String, String> {
    let mut lines: Vec<&str> = text.lines().collect();
    if let Some(start) = lines.iter().position(|l| l.trim() == "[dependencies]") {
        let mut end = start + 1;
        while end < lines.len() && !lines[end].trim_start().starts_with('[') {
            end += 1;
        }
        let mut at = end;
        while at > start + 1 && lines[at - 1].trim().is_empty() {
            at -= 1;
        }
        lines.insert(at, line);
        let mut out = lines.join("\n");
        out.push('\n');
        Ok(out)
    } else {
        let mut out = text.trim_end().to_string();
        if !out.is_empty() {
            out.push_str("\n\n");
        }
        out.push_str("[dependencies]\n");
        out.push_str(line);
        out.push('\n');
        Ok(out)
    }
}

/// The one owner of platform selection: `greet.linux` beats `greet`, and an entry for another OS is
/// skipped. The selected path is relative to the package root and must exist.
fn select_libraries(
    manifest: &Manifest,
    pkg_root: &Path,
) -> Result<Vec<(String, PathBuf)>, String> {
    let os = std::env::consts::OS;
    let mut chosen: HashMap<&str, &Library> = HashMap::new();
    for lib in &manifest.libraries {
        match lib.target_os.as_deref() {
            Some(o) if o == os => {
                chosen.insert(lib.name.as_str(), lib);
            }
            Some(_) => {}
            None => {
                chosen.entry(lib.name.as_str()).or_insert(lib);
            }
        }
    }
    let mut out = Vec::with_capacity(chosen.len());
    for (name, lib) in chosen {
        let path = pkg_root.join(&lib.path);
        let path = std::fs::canonicalize(&path).map_err(|_| {
            format!(
                "package at {} declares library '{name}' = '{}', which does not exist",
                pkg_root.display(),
                lib.path
            )
        })?;
        out.push((name.to_string(), path));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn cache_dir(project_root: &Path, url: &str, rev: &str) -> PathBuf {
    project_root
        .join(".chezzi")
        .join("packages")
        .join(format!("{}-{}", slug(url), short_rev(rev)))
}

/// The first 12 characters of a rev, safely (a rev from a hand-edited lock may not be ASCII).
pub(crate) fn short_rev(rev: &str) -> &str {
    rev.get(..12).unwrap_or(rev)
}

/// Escape a string for a double-quoted TOML value. One owner: the manifest line and the lock both
/// write quoted strings.
pub(crate) fn escape_quoted(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn canonical_dir(p: &Path) -> Result<PathBuf, String> {
    std::fs::canonicalize(p).map_err(|e| format!("cannot resolve {}: {e}", p.display()))
}

fn copy_dir(src: &Path, dst: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dst).map_err(|e| format!("cannot create {}: {e}", dst.display()))?;
    for entry in
        std::fs::read_dir(src).map_err(|e| format!("cannot read {}: {e}", src.display()))?
    {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", src.display()))?;
        let name = entry.file_name();
        if matches!(
            name.to_str(),
            Some(".git" | ".chezzi" | "vendor" | "target")
        ) {
            continue;
        }
        let to = dst.join(&name);
        let ty = entry
            .file_type()
            .map_err(|e| format!("cannot stat {}: {e}", entry.path().display()))?;
        if ty.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if ty.is_file() || ty.is_symlink() {
            std::fs::copy(entry.path(), &to)
                .map_err(|e| format!("cannot copy {}: {e}", entry.path().display()))?;
        }
    }
    Ok(())
}
