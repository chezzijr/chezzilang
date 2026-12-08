//! `chezzi add`: turn a spec into one `[dependencies]` line, then fetch it.
//!
//! This is the only code that edits the user's `chezzi.toml`. It appends or inserts one line and
//! leaves every other byte alone, so comments, ordering and hand-written entries survive.

use super::{escape_quoted, fetch, insert_dependency_line, short_rev};
use crate::manifest::DepSource;
use std::path::{Path, PathBuf};

/// Add `spec` (`../greeter`, `https://…`, `git@…`, or `URL@v1.2.3`) under `as_name` or a derived
/// alias. Returns a human message; the caller prints it.
pub fn add(project_root: &Path, spec: &str, as_name: Option<&str>) -> Result<String, String> {
    let (source, default_alias) = parse_spec(spec)?;
    let alias = match as_name {
        Some(n) => n.to_string(),
        None => default_alias
            .ok_or_else(|| format!("cannot derive a name from '{spec}'; pass --as <name>"))?,
    };
    if alias == "std" {
        return Err("'std' is reserved and cannot name a dependency".to_string());
    }
    if !crate::manifest::is_import_alias(&alias) {
        return Err(format!("'{alias}' is not a valid import name"));
    }
    // A path spec is typed relative to the shell's cwd, but the manifest resolves it from the
    // project root. Store the root-relative form so `chezzi add` works from a subdirectory.
    let source = match source {
        DepSource::Path(p) => DepSource::Path(manifest_path(project_root, &p)?),
        other => other,
    };

    let manifest_path = project_root.join("chezzi.toml");
    let text = std::fs::read_to_string(&manifest_path)
        .map_err(|e| format!("cannot read {}: {e}", manifest_path.display()))?;
    let manifest =
        crate::manifest::parse(&text).map_err(|e| format!("{}: {e}", manifest_path.display()))?;
    if manifest.dependencies.iter().any(|d| d.alias == alias) {
        return Err(format!(
            "dependency '{alias}' already exists; pass --as <name> to add another"
        ));
    }

    let line = match &source {
        DepSource::Path(p) => format!("{alias} = {{ path = \"{}\" }}", escape_quoted(p)),
        DepSource::Git {
            url,
            tag: Some(tag),
            ..
        } => format!(
            "{alias} = {{ git = \"{}\", tag = \"{}\" }}",
            escape_quoted(url),
            escape_quoted(tag)
        ),
        DepSource::Git { url, tag: None, .. } => {
            format!("{alias} = {{ git = \"{}\" }}", escape_quoted(url))
        }
    };
    let out = insert_dependency_line(&text, &line)?;
    std::fs::write(&manifest_path, out)
        .map_err(|e| format!("cannot write {}: {e}", manifest_path.display()))?;

    // A failed fetch must not leave the manifest edited: restore it byte-for-byte.
    let lock = match fetch(project_root, false, false) {
        Ok(lock) => lock,
        Err(e) => {
            let _ = std::fs::write(&manifest_path, &text);
            return Err(e);
        }
    };
    let pin = match &source {
        DepSource::Git { url, .. } => lock
            .get(&super::source_key(url))
            .map(|rev| format!(" at {}", short_rev(rev)))
            .unwrap_or_default(),
        DepSource::Path(_) => String::new(),
    };
    Ok(format!("added {alias}{pin}"))
}

/// A path spec as written in the manifest: absolute or relative to the shell's cwd, made relative
/// to the project root.
fn manifest_path(project_root: &Path, spec: &str) -> Result<String, String> {
    let typed = Path::new(spec);
    let abs = if typed.is_absolute() {
        typed.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|e| format!("cannot read the current directory: {e}"))?
            .join(typed)
    };
    let abs = std::fs::canonicalize(&abs)
        .map_err(|_| format!("'{spec}' does not exist from {}", abs.display()))?;
    let root = std::fs::canonicalize(project_root)
        .map_err(|e| format!("cannot resolve {}: {e}", project_root.display()))?;
    Ok(relative_path(&root, &abs).to_string_lossy().into_owned())
}

/// `to` relative to `from`. Both are absolute and canonical.
fn relative_path(from: &Path, to: &Path) -> PathBuf {
    let from: Vec<_> = from.components().collect();
    let to: Vec<_> = to.components().collect();
    let common = from
        .iter()
        .zip(to.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut out = PathBuf::new();
    for _ in common..from.len() {
        out.push("..");
    }
    for c in &to[common..] {
        out.push(c);
    }
    out
}

/// `(source, default alias)`. A spec with `://` or an scp-style `git@` prefix is git; anything else
/// is a path. `URL@v1.2.3` takes the part after the last `@`, but only when that `@` follows the
/// last `/` — a userinfo `@` in `ssh://git@host/repo` is not a tag separator.
pub fn parse_spec(spec: &str) -> Result<(DepSource, Option<String>), String> {
    let is_git = spec.contains("://") || spec.starts_with("git@");
    if is_git {
        let tag_split = spec
            .rfind('@')
            .filter(|&at| match spec.rfind('/') {
                Some(slash) => slash < at,
                None => true,
            })
            .filter(|&at| at + 1 < spec.len());
        let (url, tag) = match tag_split {
            Some(at) => (spec[..at].to_string(), Some(spec[at + 1..].to_string())),
            None => (spec.to_string(), None),
        };
        let alias = alias_from_url(&url);
        Ok((
            DepSource::Git {
                url,
                tag,
                rev: None,
            },
            alias,
        ))
    } else {
        let alias = Path::new(spec)
            .file_name()
            .and_then(|s| s.to_str())
            .map(str::to_string)
            .filter(|s| !s.is_empty());
        Ok((DepSource::Path(spec.to_string()), alias))
    }
}

fn alias_from_url(url: &str) -> Option<String> {
    let s = url.trim_end_matches('/');
    let last = s.rsplit(['/', ':']).next()?;
    let last = last.trim_end_matches(".git");
    (!last.is_empty()).then(|| last.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_spec_derives_the_directory_name() {
        let (source, alias) = parse_spec("../greeter").unwrap();
        assert_eq!(alias.as_deref(), Some("greeter"));
        assert_eq!(source, DepSource::Path("../greeter".into()));
    }

    #[test]
    fn a_dot_spec_has_no_alias_so_as_is_required() {
        let (source, alias) = parse_spec(".").unwrap();
        assert_eq!(alias, None, "--as must supply the name");
        assert_eq!(source, DepSource::Path(".".into()));
    }

    #[test]
    fn github_spec_splits_the_tag() {
        let (source, alias) = parse_spec("https://github.com/alice/greeter@v0.3.0").unwrap();
        assert_eq!(alias.as_deref(), Some("greeter"));
        assert_eq!(
            source,
            DepSource::Git {
                url: "https://github.com/alice/greeter".into(),
                tag: Some("v0.3.0".into()),
                rev: None,
            }
        );
    }

    #[test]
    fn scp_spec_is_not_split_at_the_user_at() {
        let (source, alias) = parse_spec("git@github.com:alice/greeter.git").unwrap();
        assert_eq!(alias.as_deref(), Some("greeter"));
        assert_eq!(
            source,
            DepSource::Git {
                url: "git@github.com:alice/greeter.git".into(),
                tag: None,
                rev: None,
            }
        );
    }

    #[test]
    fn ssh_userinfo_is_not_a_tag_separator() {
        let (source, alias) = parse_spec("ssh://git@host/alice/greeter.git").unwrap();
        assert_eq!(alias.as_deref(), Some("greeter"));
        assert_eq!(
            source,
            DepSource::Git {
                url: "ssh://git@host/alice/greeter.git".into(),
                tag: None,
                rev: None,
            }
        );
    }

    #[test]
    fn ssh_userinfo_with_a_tag_splits_at_the_last_at() {
        let (source, _) = parse_spec("ssh://git@host/alice/greeter.git@v1.0.0").unwrap();
        assert_eq!(
            source,
            DepSource::Git {
                url: "ssh://git@host/alice/greeter.git".into(),
                tag: Some("v1.0.0".into()),
                rev: None,
            }
        );
    }

    #[test]
    fn relative_path_reaches_a_sibling() {
        assert_eq!(
            relative_path(Path::new("/a/app"), Path::new("/a/greeter")),
            PathBuf::from("../greeter")
        );
        assert_eq!(
            relative_path(Path::new("/a/app"), Path::new("/a/app/src")),
            PathBuf::from("src")
        );
    }

    #[test]
    fn local_file_url_is_a_git_source() {
        let (source, alias) = parse_spec("file:///tmp/greeter.git@v0.1.0").unwrap();
        assert_eq!(alias.as_deref(), Some("greeter"));
        assert!(matches!(source, DepSource::Git { .. }));
    }
}
