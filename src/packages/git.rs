//! The only place a Chezzi package run shells out to `git`.
//!
//! Reusing the `git` binary (rather than a Rust git library) keeps ssh, private repos, credential
//! helpers, proxies and GitHub auth working exactly as the user configured them. Only `add` and
//! `fetch` reach this module; `run`/`check`/`test`/LSP never do.

use super::Mode;
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

/// `git ls-remote --tags <url>`: every tag name and the commit it points at (the peeled commit for
/// an annotated tag). Tags that are not `vX.Y.Z` are returned too; the caller filters.
pub fn ls_remote_tags(url: &str) -> Result<Vec<(String, String)>, String> {
    let out = run(
        Command::new("git").args(["ls-remote", "--tags", url]),
        &format!("git ls-remote {url}"),
    )?;
    let mut map: HashMap<String, (String, bool)> = HashMap::new();
    for line in out.lines() {
        let Some((sha, refname)) = line.split_once('\t') else {
            continue;
        };
        let Some(name) = refname.strip_prefix("refs/tags/") else {
            continue;
        };
        let peeled = name.ends_with("^{}");
        let base = name.trim_end_matches("^{}");
        match map.get_mut(base) {
            Some((sha0, peeled0)) => {
                if peeled && !*peeled0 {
                    *sha0 = sha.to_string();
                    *peeled0 = true;
                }
            }
            None => {
                map.insert(base.to_string(), (sha.to_string(), peeled));
            }
        }
    }
    Ok(map
        .into_iter()
        .map(|(name, (sha, _))| (name, sha))
        .collect())
}

/// Resolve a tag (or the highest `vX.Y.Z` when `wanted` is `None`) to `(tag, full commit)`.
pub fn resolve_tag(url: &str, wanted: Option<&str>) -> Result<(String, String), String> {
    let tags = ls_remote_tags(url)?;
    if let Some(wanted) = wanted {
        let want_v = format!("v{wanted}");
        for name in [wanted, want_v.as_str()] {
            if let Some((_, sha)) = tags.iter().find(|(n, _)| n == name) {
                return Ok((name.to_string(), sha.clone()));
            }
        }
        return Err(format!("tag '{wanted}' not found in {url}"));
    }
    let mut best: Option<((u64, u64, u64), String, String)> = None;
    for (name, sha) in tags {
        let Some(ver) = parse_version(&name) else {
            continue;
        };
        if best.as_ref().is_none_or(|(b, _, _)| ver > *b) {
            best = Some((ver, name, sha));
        }
    }
    best.map(|(_, name, sha)| (name, sha))
        .ok_or_else(|| format!("{url} has no vX.Y.Z tag"))
}

/// `v1.2.3` / `1.2.3` -> `(1, 2, 3)`. A prerelease or a fourth component is not a release tag.
fn parse_version(tag: &str) -> Option<(u64, u64, u64)> {
    let s = tag.strip_prefix('v').unwrap_or(tag);
    if s.contains('-') || s.contains('+') {
        return None;
    }
    let mut parts = s.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

/// Make `dir` a checkout of `url` at `commit` (a full 40-hex SHA).
///
/// Only `Mode::Fetch` may use the network. A moved or dirty checkout is repaired only with
/// `--force`; without it the error names the command. `Mode::Offline` (vendor) refuses a missing
/// checkout instead of cloning.
pub fn ensure_checkout(url: &str, commit: &str, dir: &Path, mode: Mode) -> Result<(), String> {
    if dir.exists() {
        let head = git_in(dir, &["rev-parse", "HEAD"]);
        let clean = git_in(dir, &["status", "--porcelain"]).map(|s| s.is_empty());
        if matches!((&head, &clean), (Ok(h), Ok(true)) if *h == commit) {
            return Ok(());
        }
        if !matches!(mode, Mode::Fetch { force: true }) {
            let why = match (&head, &clean) {
                (Ok(h), _) if h != commit => {
                    format!(
                        "is at {}, but chezzi.lock pins {commit}",
                        super::short_rev(h)
                    )
                }
                (Ok(_), Ok(_)) => "was modified".to_string(),
                _ => "is not a git checkout".to_string(),
            };
            return Err(format!(
                "checkout at {} {why}; run 'chezzi fetch --force'",
                dir.display()
            ));
        }
        std::fs::remove_dir_all(dir)
            .map_err(|e| format!("cannot replace checkout {}: {e}", dir.display()))?;
    } else if matches!(mode, Mode::Offline) {
        return Err(format!(
            "checkout at {} is missing; run 'chezzi fetch'",
            dir.display()
        ));
    }

    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    git_in(dir, &["init", "--quiet"])?;
    git_in(dir, &["remote", "add", "origin", url])?;
    // A reachable full SHA can be fetched directly (fast, shallow). If the server refuses, fall
    // back to a full fetch so an ordinary clone still works.
    if git_in(dir, &["fetch", "--quiet", "--depth", "1", "origin", commit]).is_err() {
        git_in(dir, &["fetch", "--quiet", "origin"])?;
    }
    git_in(dir, &["checkout", "--quiet", "--detach", commit])?;
    let head = git_in(dir, &["rev-parse", "HEAD"])?;
    if head != commit {
        return Err(format!(
            "checkout at {} ended at {}, expected {commit}",
            dir.display(),
            super::short_rev(&head)
        ));
    }
    Ok(())
}

/// The full commit a `rev` names. v0 requires a full 40-hex SHA for `rev` (a tag is the portable
/// selector), so this is a validation, not a repository lookup.
pub fn validate_rev(rev: &str) -> Result<(), String> {
    if rev.len() == 40 && rev.chars().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(format!(
            "rev '{rev}' must be a full 40-character commit SHA (use a tag for a short name)"
        ))
    }
}

fn git_in(dir: &Path, args: &[&str]) -> Result<String, String> {
    run(
        Command::new("git").arg("-C").arg(dir).args(args),
        &format!("git -C {}", dir.display()),
    )
}

fn run(cmd: &mut Command, what: &str) -> Result<String, String> {
    let out = cmd
        .output()
        .map_err(|e| format!("{what}: cannot run git: {e}"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = stderr.trim();
        return Err(format!(
            "{what}: {}",
            if stderr.is_empty() {
                format!("exit {}", out.status)
            } else {
                stderr.to_string()
            }
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::parse_version;

    #[test]
    fn versions_parse_strictly() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("0.1.0"), Some((0, 1, 0)));
        assert_eq!(parse_version("v1.2.3-rc1"), None);
        assert_eq!(parse_version("v1.2.3.4"), None);
        assert_eq!(parse_version("main"), None);
    }
}
