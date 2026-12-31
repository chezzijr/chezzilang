//! Minimal hand-rolled `chezzi.toml` manifest parser (zero new deps).
//!
//! Chezzi's manifest is a tiny, fixed schema — not a general TOML document. We parse only what the
//! toolchain reads today:
//!
//! ```toml
//! [project]
//! name = "myapp"
//! version = "0.1.0"
//! entrypoint = "src.main:main"   # module path + ":function" the bare `chezzi run` executes
//! ```
//!
//! The `entrypoint` value is a dotted module path, optionally suffixed with `:function`. With a
//! `:function` suffix (e.g. `"src.main:main"`) a bare `chezzi run` runs the module's top-level and
//! then calls that function — so the source needs no trailing call. Without the suffix
//! (`"src.main"`) it just runs the module top-level (scripting model). [`parse`] keeps the value
//! verbatim; [`split_entrypoint`] / [`entrypoint_file`] interpret it, and [`entry_fn_for`] answers
//! the one question every static consumer asks — "is THIS file the project's entry module, and what
//! function does it owe?".
//!
//! Recognized syntax: `[section]` headers, `key = "value"` string pairs, `#` comments, blank lines,
//! and leading/trailing whitespace. Only `[project]` keys (`name`/`version`/`entrypoint`) are
//! captured; unknown sections and unknown keys are ignored. A line that is neither blank, a comment,
//! a section header, nor a quoted `key = "value"` pair is a hard parse error (the schema is small and
//! fixed — silently skipping a malformed line would hide e.g. an `entrypoint` typo). A single leading
//! U+FEFF byte-order mark is stripped before parsing.
//!
//! An **empty** manifest parses fine to an all-`None` `Manifest` (the existing fixtures are empty
//! root markers): `entrypoint` is optional.

/// The parsed `[project]` fields the toolchain understands. All optional.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub name: Option<String>,
    pub version: Option<String>,
    pub entrypoint: Option<String>,
    /// `[dependencies]`: local aliases a package may import.
    pub dependencies: Vec<Dependency>,
    /// `[libraries]`: `extern "name"` targets shipped inside the package.
    pub libraries: Vec<Library>,
}

/// One `[dependencies]` entry: the alias this package imports, and where it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dependency {
    pub alias: String,
    pub source: DepSource,
}

/// A dependency source. v0 has no registry and no version range: a path, or one git commit
/// (selected by `tag` or `rev`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepSource {
    Path(String),
    Git {
        url: String,
        tag: Option<String>,
        rev: Option<String>,
    },
}

/// One `[libraries]` entry: an `extern` library name and the `.so` that backs it, relative to the
/// package root. `target_os = Some("macos")` means the key was `name.macos`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Library {
    pub name: String,
    pub target_os: Option<String>,
    pub path: String,
}

/// Parse a `chezzi.toml` source string into a [`Manifest`]. Returns `Err(message)` on a malformed
/// line; an empty (or comment/whitespace-only) file is `Ok(Manifest::default())`.
pub fn parse(src: &str) -> Result<Manifest, String> {
    // DEC-058: strip a leading U+FEFF exactly once, via `strip_prefix` semantics (a second BOM or a
    // mid-file BOM stays an error) — matching what the lexer already does for `.chz` source. The
    // strip cannot cross a newline, so every `chezzi.toml:<line>` number below is unaffected.
    let src = crate::lexer::strip_bom(src);
    let mut manifest = Manifest::default();
    let mut section: Option<String> = None;

    for (i, raw) in src.lines().enumerate() {
        let lineno = i + 1;
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = line.strip_prefix('[') {
            // Section header: `[name]`.
            let Some(name) = rest.strip_suffix(']') else {
                return Err(format!(
                    "chezzi.toml:{lineno}: malformed section header '{}' (expected '[name]')",
                    line
                ));
            };
            let name = name.trim();
            if name.is_empty() {
                return Err(format!("chezzi.toml:{lineno}: empty section header '[]'"));
            }
            section = Some(name.to_string());
            continue;
        }

        // Otherwise it must be a `key = "value"` pair (or `{ ... }` inside `[dependencies]`).
        let Some((key, value_raw)) = line.split_once('=') else {
            return Err(format!(
                "chezzi.toml:{lineno}: expected 'key = \"value\"', got '{}'",
                line
            ));
        };
        let key = key.trim();
        if key.is_empty() {
            return Err(format!("chezzi.toml:{lineno}: empty key before '='"));
        }

        if section.as_deref() == Some("dependencies") {
            let dep = parse_dependency(key, value_raw.trim(), lineno)?;
            if manifest.dependencies.iter().any(|d| d.alias == dep.alias) {
                return Err(format!(
                    "chezzi.toml:{lineno}: duplicate dependency '{}'",
                    dep.alias
                ));
            }
            manifest.dependencies.push(dep);
            continue;
        }

        let value = parse_string_value(value_raw.trim()).ok_or_else(|| {
            format!(
                "chezzi.toml:{lineno}: value for '{key}' must be a double-quoted string, got '{}'",
                value_raw.trim()
            )
        })?;

        // Only `[project]`, `[dependencies]` and `[libraries]` keys are captured; everything else is
        // ignored.
        match section.as_deref() {
            Some("project") => match key {
                "name" => manifest.name = Some(value),
                "version" => manifest.version = Some(value),
                "entrypoint" => manifest.entrypoint = Some(value),
                _ => {} // unknown key — ignore
            },
            Some("libraries") => {
                let lib = parse_library(key, value, lineno)?;
                if manifest
                    .libraries
                    .iter()
                    .any(|l| l.name == lib.name && l.target_os == lib.target_os)
                {
                    return Err(format!(
                        "chezzi.toml:{lineno}: duplicate library '{}'",
                        library_label(&lib.name, lib.target_os.as_deref())
                    ));
                }
                manifest.libraries.push(lib);
            }
            _ => {} // unknown section — ignore
        }
    }

    Ok(manifest)
}

/// Strip an unquoted trailing `#` comment. A `#` inside a double-quoted string is preserved. The
/// scanner honors `\"` / `\\` escapes inside strings so it agrees with [`parse_string_value`] on
/// where a string literal ends (otherwise a value like `"a\"#b"` would be truncated at the `#`).
fn strip_comment(line: &str) -> &str {
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_str {
            match ch {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_str = false,
                _ => {}
            }
        } else {
            match ch {
                '"' => in_str = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

/// Parse a double-quoted string literal (the only value form the schema allows). Returns `None` if
/// it is not a `"..."` literal. Supports `\\` and `\"` escapes.
fn parse_string_value(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    Some(out)
}

/// One `[dependencies]` entry: `alias = { path = "..." }` or
/// `alias = { git = "URL", tag|rev = "..." }`. Exactly one source key, one of `tag`/`rev` (not both).
fn parse_dependency(alias: &str, raw: &str, lineno: usize) -> Result<Dependency, String> {
    if !is_import_alias(alias) {
        return Err(format!(
            "chezzi.toml:{lineno}: dependency name '{alias}' must be an identifier"
        ));
    }
    if alias == "std" {
        return Err(format!(
            "chezzi.toml:{lineno}: 'std' is reserved and cannot name a dependency"
        ));
    }
    let Some(inner) = raw.strip_prefix('{').and_then(|s| s.strip_suffix('}')) else {
        return Err(format!(
            "chezzi.toml:{lineno}: dependency '{alias}' must be an inline table {{ ... }}, got '{raw}'"
        ));
    };

    let mut path = None;
    let mut git = None;
    let mut tag = None;
    let mut rev = None;
    let mut seen = std::collections::HashSet::new();
    for field in split_inline_fields(inner) {
        let field = field.trim();
        if field.is_empty() {
            continue;
        }
        let Some((k, v)) = field.split_once('=') else {
            return Err(format!(
                "chezzi.toml:{lineno}: expected 'key = \"value\"' in dependency '{alias}', got '{field}'"
            ));
        };
        let k = k.trim();
        if !seen.insert(k.to_string()) {
            return Err(format!(
                "chezzi.toml:{lineno}: dependency '{alias}' repeats key '{k}'"
            ));
        }
        let v = parse_string_value(v.trim()).ok_or_else(|| {
            format!(
                "chezzi.toml:{lineno}: dependency '{alias}' value for '{k}' must be a double-quoted string"
            )
        })?;
        match k {
            "path" => path = Some(v),
            "git" => git = Some(v),
            "tag" => tag = Some(v),
            "rev" => rev = Some(v),
            other => {
                return Err(format!(
                    "chezzi.toml:{lineno}: unknown dependency key '{other}'"
                ));
            }
        }
    }

    match (path, git) {
        (Some(path), None) => {
            if tag.is_some() || rev.is_some() {
                return Err(format!(
                    "chezzi.toml:{lineno}: a path dependency cannot take 'tag' or 'rev'"
                ));
            }
            if path.is_empty() {
                return Err(format!(
                    "chezzi.toml:{lineno}: dependency '{alias}' has an empty path"
                ));
            }
            Ok(Dependency {
                alias: alias.to_string(),
                source: DepSource::Path(path),
            })
        }
        (None, Some(url)) => {
            if url.is_empty() {
                return Err(format!(
                    "chezzi.toml:{lineno}: dependency '{alias}' has an empty git URL"
                ));
            }
            if tag.is_some() && rev.is_some() {
                return Err(format!(
                    "chezzi.toml:{lineno}: dependency '{alias}' takes 'tag' or 'rev', not both"
                ));
            }
            Ok(Dependency {
                alias: alias.to_string(),
                source: DepSource::Git { url, tag, rev },
            })
        }
        _ => Err(format!(
            "chezzi.toml:{lineno}: dependency '{alias}' needs exactly one of 'path' or 'git'"
        )),
    }
}

/// One `[libraries]` entry: `name = "rel/path"` or `name.os = "rel/path"`. The path is relative to
/// the package root and may not escape it.
fn parse_library(key: &str, value: String, lineno: usize) -> Result<Library, String> {
    let (name, target_os) = match key.split_once('.') {
        Some((name, os)) => {
            if os.is_empty() || os.contains('.') {
                return Err(format!(
                    "chezzi.toml:{lineno}: library key '{key}' must be 'name' or 'name.os'"
                ));
            }
            (name, Some(os.to_string()))
        }
        None => (key, None),
    };
    if !is_import_alias(name) {
        return Err(format!(
            "chezzi.toml:{lineno}: library name '{name}' must be an identifier"
        ));
    }
    let p = std::path::Path::new(&value);
    if p.is_absolute() {
        return Err(format!(
            "chezzi.toml:{lineno}: library '{key}' path must be relative to the package root"
        ));
    }
    if p.components()
        .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err(format!(
            "chezzi.toml:{lineno}: library '{key}' path may not contain a '..' component"
        ));
    }
    Ok(Library {
        name: name.to_string(),
        target_os,
        path: value,
    })
}

/// Split an inline table's body on top-level commas, honoring quoted strings (a URL or path may
/// contain a comma). No nested tables in v0.
fn split_inline_fields(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_str = false;
    let mut escaped = false;
    for ch in s.chars() {
        if in_str {
            cur.push(ch);
            match ch {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_str = false,
                _ => {}
            }
        } else {
            match ch {
                '"' => {
                    in_str = true;
                    cur.push(ch);
                }
                ',' => out.push(std::mem::take(&mut cur)),
                _ => cur.push(ch),
            }
        }
    }
    out.push(cur);
    out
}

/// A dependency alias must be spellable as an import head: one identifier, not a keyword.
pub(crate) fn is_import_alias(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_') && !crate::lexer::is_keyword(s)
}

fn library_label(name: &str, os: Option<&str>) -> String {
    match os {
        Some(os) => format!("{name}.{os}"),
        None => name.to_string(),
    }
}

/// Split a manifest `entrypoint` value into its dotted module path and an optional `:function`
/// suffix; `"src.main"` → `("src.main", None)`, `"src.main:main"` → `("src.main", Some("main"))`.
/// A `:` with no function after it (`"src.main:"`) is rejected — otherwise it reaches the VM as an
/// empty name and produces a baffling "function `` not found" error. So is a function part that is
/// not ONE identifier (a second `:`, a `.`, padding): it could never name a binding, and would
/// otherwise pass validation and fail only at run time, naming no file. Pure (no I/O) so it is
/// unit-testable.
pub fn split_entrypoint(entrypoint: &str) -> Result<(&str, Option<&str>), String> {
    match entrypoint.split_once(':') {
        Some((_, "")) => Err(format!(
            "has an invalid [project] entrypoint {entrypoint:?}; the ':' must be followed by a function name like \"src.main:main\""
        )),
        Some((_, func)) if !is_identifier(func) => Err(format!(
            "has an invalid [project] entrypoint {entrypoint:?}; the function after ':' must be a single name like \"src.main:main\""
        )),
        Some((module, func)) => Ok((module, Some(func))),
        None => Ok((entrypoint, None)),
    }
}

/// One identifier under the lexer's rule (`Lexer::identifier`): a leading alphabetic or `_`, then
/// alphanumerics or `_`.
fn is_identifier(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_alphabetic() || c == '_')
        && chars.all(|c| c.is_alphanumeric() || c == '_')
}

/// Map a manifest `[project] entrypoint` (a dotted module path) to its `.chz` file, root-relatively.
/// Validates the path FIRST: an empty / whitespace / leading- or trailing-dot / doubled-dot value
/// would otherwise feed empty path segments to [`crate::resolver::module_file`], whose `push("")` +
/// `set_extension` rewrites the project-root dir's own extension and escapes the root (e.g.
/// `<root>.chz`), producing a baffling "cannot read" error.
pub fn entrypoint_file(
    entrypoint: &str,
    root: &std::path::Path,
) -> Result<std::path::PathBuf, String> {
    // Trim surrounding whitespace on EACH segment before building the path, so a padded value like
    // `" app "` resolves to `app.chz` rather than the baffling `<root>/ app .chz` ("cannot read").
    // An embedded path separator would resolve by accident via `PathBuf::push` instead of the
    // documented dotted form, so reject it up front.
    if entrypoint.contains('/') || entrypoint.contains('\\') {
        return Err(format!(
            "has an invalid [project] entrypoint {entrypoint:?}; the module path must use '.' separators, not '/'"
        ));
    }
    let segs: Vec<String> = entrypoint
        .split('.')
        .map(|s| s.trim().to_string())
        .collect();
    if segs.iter().any(String::is_empty) {
        return Err(format!(
            "has an invalid [project] entrypoint {entrypoint:?}; expected a dotted module path like \"src.main\""
        ));
    }
    crate::resolver::module_file(&segs, root, &crate::resolver::std_root())
        .map_err(|e| format!("has an ambiguous [project] entrypoint {entrypoint:?}: {e}"))
}

/// M24 — the manifest entry FUNCTION `file` is declared to provide, or `None`.
///
/// `Some("main")` exactly when the project `file` belongs to has `entrypoint = "<path>:main"` AND
/// `<path>` resolves to `file` itself. That is a property of the PROJECT, not of one CLI invocation:
/// the manifest declares the function's required shape (invoked by name, with no arguments), the
/// same way Go rejects a `func main` with parameters at build time. So this is the ONE derivation
/// every consumer that STATICALLY CHECKS a file uses (`chezzi check`, the editor / LSP); bare
/// `chezzi run` passes the name it already resolved and gets the same answer.
///
/// NOT used by `chezzi run <file>`, which is script mode — it runs the file's top level and invokes
/// nothing, so a `main` the manifest could not call is none of that run's business. Deriving it
/// there stopped a project from running its own entry file as a script (`main::EntryGate::Script`).
///
/// Silent (`None`) on every failure — no manifest, unreadable, malformed, no `entrypoint`, no
/// `:function` suffix, a different module. Reporting those is the run path's job; a file with no
/// project around it must still check.
pub fn entry_fn_for(file: &std::path::Path) -> Option<String> {
    // Canonicalize FIRST: the caller's path is often relative to the cwd, and `find_root_from_dir`
    // walks `Path::parent`, which on a relative path stops at `""` — it would then read the cwd's
    // manifest for a file two directories up. Both sides of the identity compare are canonical too,
    // so a symlinked or `./`-prefixed spelling of the entry module still matches.
    let file = std::fs::canonicalize(file).ok()?;
    let root = crate::resolver::find_root_from_dir(file.parent()?)?;
    let src = std::fs::read_to_string(root.join("chezzi.toml")).ok()?;
    let entrypoint = parse(&src).ok()?.entrypoint?;
    let (module_path, entry_fn) = split_entrypoint(&entrypoint).ok()?;
    let entry_fn = entry_fn?;
    let declared = std::fs::canonicalize(entrypoint_file(module_path, &root).ok()?).ok()?;
    (declared == file).then(|| entry_fn.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_full() {
        let src = "[project]\nname = \"myapp\"\nversion = \"0.1.0\"\nentrypoint = \"src.main\"\n";
        let m = parse(src).expect("should parse");
        assert_eq!(m.name.as_deref(), Some("myapp"));
        assert_eq!(m.version.as_deref(), Some("0.1.0"));
        assert_eq!(m.entrypoint.as_deref(), Some("src.main"));
    }

    #[test]
    fn parse_empty() {
        // Empty manifest (the existing root-marker fixtures) → all None, not an error.
        assert_eq!(parse("").unwrap(), Manifest::default());
        assert_eq!(parse("\n\n").unwrap(), Manifest::default());
    }

    #[test]
    fn parse_comments_ws() {
        let src = "\
# top comment
   \t
[project]
   name = \"spaced\"      # trailing comment
\tversion = \"1.2.3\"
# entrypoint = \"unused.commented\"
";
        let m = parse(src).expect("should parse");
        assert_eq!(m.name.as_deref(), Some("spaced"));
        assert_eq!(m.version.as_deref(), Some("1.2.3"));
        // The commented-out entrypoint must NOT be captured.
        assert_eq!(m.entrypoint, None);
    }

    #[test]
    fn parse_malformed_line_errors() {
        // A non-blank, non-comment, non-section line that is not `key = "value"`.
        let err = parse("[project]\nthis is not valid\n").unwrap_err();
        assert!(err.contains("chezzi.toml:2"), "got: {err}");
    }

    #[test]
    fn parse_unquoted_value_errors() {
        let err = parse("[project]\nname = bare\n").unwrap_err();
        assert!(err.contains("double-quoted"), "got: {err}");
    }

    /// A leading UTF-8 BOM (`U+FEFF`) is a file-entry artifact from Windows/VS Code editors, not
    /// program text — the lexer already strips one (`src/lexer/mod.rs::strip_bom`), and a
    /// BOM-prefixed source file with the SAME project runs fine. The manifest parser did not get
    /// the same fix, so a BOM-prefixed `chezzi.toml` fails on line 1 quoting the BOM itself.
    #[test]
    fn parse_strips_leading_bom() {
        let with_bom = "\u{feff}[project]\nname = \"myapp\"\n";
        let without_bom = "[project]\nname = \"myapp\"\n";
        assert_eq!(
            parse(with_bom),
            parse(without_bom),
            "expected a leading BOM to parse identically to the same file without it"
        );
    }

    #[test]
    fn escaped_quote_before_hash_is_preserved() {
        // strip_comment must honor `\"` so the `#` inside the value is not treated as a comment.
        let m = parse("[project]\nname = \"a\\\"#b\"\n").expect("should parse");
        assert_eq!(m.name.as_deref(), Some("a\"#b"));
    }

    #[test]
    fn unknown_sections_and_keys_ignored() {
        let src = "[other]\nname = \"ignored\"\n[project]\nunknown = \"x\"\nname = \"real\"\n";
        let m = parse(src).expect("should parse");
        assert_eq!(m.name.as_deref(), Some("real"));
        assert_eq!(m.version, None);
    }

    // ---- dependencies + libraries ----

    #[test]
    fn parse_dependency_path_inline_table() {
        let m = parse("[dependencies]\ngreeter = { path = \"../greeter\" }\n").expect("parse");
        assert_eq!(m.dependencies.len(), 1);
        assert_eq!(m.dependencies[0].alias, "greeter");
        assert_eq!(
            m.dependencies[0].source,
            DepSource::Path("../greeter".into())
        );
    }

    #[test]
    fn parse_dependency_git_tag() {
        let src =
            "[dependencies]\ngreeter = { git = \"https://example.com/g\", tag = \"v0.1.0\" }\n";
        let m = parse(src).expect("parse");
        assert_eq!(
            m.dependencies[0].source,
            DepSource::Git {
                url: "https://example.com/g".into(),
                tag: Some("v0.1.0".into()),
                rev: None,
            }
        );
    }

    #[test]
    fn parse_dependency_git_rev() {
        let src = "[dependencies]\ng = { git = \"https://example.com/g\", rev = \"e91c0b7\" }\n";
        let m = parse(src).expect("parse");
        assert_eq!(
            m.dependencies[0].source,
            DepSource::Git {
                url: "https://example.com/g".into(),
                tag: None,
                rev: Some("e91c0b7".into()),
            }
        );
    }

    #[test]
    fn parse_dependency_rejects_two_sources() {
        let err = parse("[dependencies]\ng = { path = \"../g\", git = \"u\" }\n").unwrap_err();
        assert!(err.contains("exactly one of 'path' or 'git'"), "got: {err}");
    }

    #[test]
    fn parse_dependency_rejects_unknown_key() {
        let err = parse("[dependencies]\ng = { git = \"u\", branch = \"main\" }\n").unwrap_err();
        assert!(
            err.contains("unknown dependency key 'branch'"),
            "got: {err}"
        );
    }

    #[test]
    fn parse_dependency_rejects_std_alias() {
        let err = parse("[dependencies]\nstd = { path = \"../std\" }\n").unwrap_err();
        assert!(err.contains("reserved"), "got: {err}");
    }

    #[test]
    fn parse_library_platform_key() {
        let src = "[libraries]\ngreet = \"native/libgreet.so\"\ngreet.macos = \"native/libgreet.dylib\"\n";
        let m = parse(src).expect("parse");
        assert_eq!(m.libraries.len(), 2);
        assert_eq!(m.libraries[0].name, "greet");
        assert_eq!(m.libraries[0].target_os, None);
        assert_eq!(m.libraries[1].name, "greet");
        assert_eq!(m.libraries[1].target_os.as_deref(), Some("macos"));
    }

    #[test]
    fn parse_library_rejects_parent_escape() {
        let err = parse("[libraries]\ng = \"../evil.so\"\n").unwrap_err();
        assert!(err.contains("'..'"), "got: {err}");
    }

    #[test]
    fn parse_library_rejects_absolute_path() {
        let err = parse("[libraries]\ng = \"/usr/lib/libg.so\"\n").unwrap_err();
        assert!(err.contains("relative"), "got: {err}");
    }

    #[test]
    fn parse_library_rejects_duplicate_platform() {
        let err = parse("[libraries]\ng.linux = \"a.so\"\ng.linux = \"b.so\"\n").unwrap_err();
        assert!(err.contains("duplicate"), "got: {err}");
    }
}
