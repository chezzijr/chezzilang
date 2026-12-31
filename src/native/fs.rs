//! `std.fs` — filesystem queries + mutations (M8), and whole-file I/O: as `str` (`read_file`/`write_file`/
//! `append_file`, UTF-8) or raw `bytes` (`read_bytes`/`write_bytes`, R1).
//!
//! `list_dir` returns entry names (not full paths), sorted for determinism. `exists`/`is_file`/
//! `is_dir` are booleans; `size` returns the byte length as a `Result[int]`. `glob` is the Go
//! `filepath.Match` dialect — `*` (any run), `?` (single char), `[abc]`/`[a-z]`/`[^abc]` character
//! classes — in any path component (`a/*/b.txt`), as Go `filepath.Glob`, plus a recursive `**`
//! component (see `glob_paths`). No brace expansion, no escape character.
//! A malformed `[...]` class is an `Err` carrying "bad pattern", not a silent `Ok([])`.
//!
//! Mutations (each `Result[nil]`, recoverable fault on error): `mkdir` (recursive, idempotent),
//! `remove_file`, `remove_dir` (empty-only — no recursive `rm -rf`), `rename`, `copy` (file),
//! `copy_dir` (a whole tree), and `append_file` (create-or-append, never truncates). All filesystem access is real.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// Monotonic sequence for the names of [`create_unique`] (with the pid) — keeps concurrent calls on the
/// same directory from colliding.
static ATOMIC_SEQ: AtomicU64 = AtomicU64::new(0);

/// Serializes the golden tests that drive `tests/golden/stdlib/fs_mutations.chz`, which all write the single
/// fixed scratch dir `tests/.fs_scratch`. Held across a whole round-trip so concurrent goldens
/// can't interleave their mkdir/remove on the shared dir (test-runner parallelism).
#[cfg(any(test, feature = "test-api"))]
pub static FS_SCRATCH_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// W7-8 — read argument `i` as RAW OS path bytes. Every path-taking `std.fs`/`std.os` native
/// takes a `bytes` param now (the public `PathLike` wrapper in the `.chz` calls `p.as_path()` first),
/// so a non-UTF-8 filename reaches the syscall byte-exactly instead of through a `str` that cannot
/// represent it. On unix the bytes ARE the path (`OsStringExt`); elsewhere there is no byte-exact
/// `OsString`, so a lossy build is the only option (and non-unix is out of scope for this repo).
pub(crate) fn arg_path(h: &mut dyn Host, i: usize) -> Result<std::path::PathBuf, HostError> {
    let raw = h.arg_bytes(i)?;
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        Ok(std::path::PathBuf::from(std::ffi::OsString::from_vec(raw)))
    }
    #[cfg(not(unix))]
    {
        Ok(std::path::PathBuf::from(
            String::from_utf8_lossy(&raw).into_owned(),
        ))
    }
}

/// The raw OS bytes of a path, for handing one BACK to Chezzi as `path.Path`'s `raw` field.
/// Byte-exact on unix — this is the half W7-8 was losing.
pub fn path_bytes(p: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        p.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        p.to_string_lossy().into_owned().into_bytes()
    }
}

/// A path rendered for a HUMAN-facing error message. LOSSY on purpose — this is `Path::display()`'s
/// model (and `path.Path.str()`'s), NOT a missed decode: the value that gets USED is always the raw
/// bytes, and only the diagnostic text is substituted.
pub(crate) fn shown(p: &Path) -> std::path::Display<'_> {
    p.display()
}

fn list_dir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "list_dir", 1)?;
    let path = arg_path(h, 0)?;
    let rd = match std::fs::read_dir(&path) {
        Ok(rd) => rd,
        Err(e) => return Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    };
    // Sorted as RAW BYTES (not decoded strings) so the order stays deterministic — required for
    // byte-identical output regardless of worker count — and is well-defined for a name that is not UTF-8 at all.
    let mut names: Vec<Vec<u8>> = Vec::new();
    for entry in rd {
        match entry {
            Ok(e) => names.push(path_bytes(Path::new(&e.file_name()))),
            Err(e) => return Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
        }
    }
    names.sort();
    let items = names.into_iter().map(NativeRet::Bytes).collect();
    Ok(NativeRet::Ok(Box::new(NativeRet::List(items))))
}

fn exists(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "exists", 1)?;
    let path = arg_path(h, 0)?;
    Ok(NativeRet::Bool(path.exists()))
}

fn is_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "is_file", 1)?;
    let path = arg_path(h, 0)?;
    Ok(NativeRet::Bool(path.is_file()))
}

fn is_dir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "is_dir", 1)?;
    let path = arg_path(h, 0)?;
    Ok(NativeRet::Bool(path.is_dir()))
}

fn size(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "size", 1)?;
    let path = arg_path(h, 0)?;
    match std::fs::metadata(&path) {
        Ok(m) => Ok(NativeRet::Ok(Box::new(NativeRet::Int(m.len() as i64)))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Read filesystem metadata into a `FileInfo` struct. FOLLOWS symlinks for size/mtime/mode/is_dir/
/// is_file (matches `stat` / Python `os.stat`); `is_symlink` comes from a separate
/// `symlink_metadata` (best-effort `false` if that errors). A missing/unreadable path (or a broken
/// symlink, since the follow-`metadata` errors) returns a recoverable `Err`, never a fault. `mtime`
/// is UNIX-epoch seconds, `0` if the file's mtime predates the epoch or the platform can't report it.
/// `mode` is the raw unix `st_mode` (perm + type bits) on unix, `0` elsewhere.
fn stat(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "stat", 1)?;
    let path = arg_path(h, 0)?;
    let m = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => return Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    };
    let mtime = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    #[cfg(unix)]
    let (atime, ctime, mode, uid, gid, ino, dev, nlink) = {
        use std::os::unix::fs::MetadataExt;
        (
            // The decl says "0 if pre-epoch": clamp the raw (possibly negative) seconds, the same
            // rule `mtime` above follows.
            m.atime().max(0),
            m.ctime().max(0),
            m.mode() as i64,
            m.uid() as i64,
            m.gid() as i64,
            m.ino() as i64,
            m.dev() as i64,
            m.nlink() as i64,
        )
    };
    #[cfg(not(unix))]
    let (atime, ctime, mode, uid, gid, ino, dev, nlink) = (0, 0, 0, 0, 0, 0, 0, 0);
    let is_symlink = std::fs::symlink_metadata(&path)
        .map(|sm| sm.file_type().is_symlink())
        .unwrap_or(false);
    Ok(NativeRet::Ok(Box::new(NativeRet::Struct {
        name: "FileInfo".into(),
        fields: vec![
            ("size".into(), NativeRet::Int(m.len() as i64)),
            ("mtime".into(), NativeRet::Int(mtime)),
            ("atime".into(), NativeRet::Int(atime)),
            ("ctime".into(), NativeRet::Int(ctime)),
            ("mode".into(), NativeRet::Int(mode)),
            ("uid".into(), NativeRet::Int(uid)),
            ("gid".into(), NativeRet::Int(gid)),
            ("ino".into(), NativeRet::Int(ino)),
            ("dev".into(), NativeRet::Int(dev)),
            ("nlink".into(), NativeRet::Int(nlink)),
            ("is_dir".into(), NativeRet::Bool(m.is_dir())),
            ("is_file".into(), NativeRet::Bool(m.is_file())),
            ("is_symlink".into(), NativeRet::Bool(is_symlink)),
        ],
    })))
}

/// Recursively list every entry (files + dirs) strictly under `path`, as a flat list of full path
/// strings. Each directory's entries are SORTED by name before pushing/recursing — this makes the
/// order deterministic (`read_dir` yields filesystem-arbitrary order), which is REQUIRED for
/// byte-identical output regardless of worker count. Pre-order: a directory is listed before its children. A symlinked directory is
/// LISTED but NOT descended (cycle guard). An unreadable root is a recoverable `Err`. An unreadable
/// descendant is listed and skipped (CPython `os.walk`), or with `strict` aborts the walk with an
/// `Err`. Either error NAMES THE DIRECTORY THAT FAILED (W8-39): `walk_into`
/// formats the message at the failing level because a bare `std::io::Error` carries no path, so it
/// must not go back to propagating one with `?`.
fn walk(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "walk", 2)?;
    let root = arg_path(h, 0)?;
    let strict = h.arg_bool(1)?;
    let mut out: Vec<TreeEntry> = Vec::new();
    if let Err(msg) = walk_into(&root, strict, &mut out) {
        return Ok(NativeRet::Err(msg));
    }
    let items = out
        .iter()
        .map(|e| NativeRet::Bytes(path_bytes(&e.path)))
        .collect();
    Ok(NativeRet::Ok(Box::new(NativeRet::List(items))))
}

/// One entry below the directory given to [`walk_into`]. A symlink is neither `is_dir` nor followed.
struct TreeEntry {
    path: std::path::PathBuf,
    is_dir: bool,
}

/// Everything below `dir`, for [`walk`], a `**` in [`glob_paths`] and [`copy_dir`]: sort each
/// directory's entries by file name, then push each entry and recurse into it only if it is a real
/// (non-symlink) directory. `Err` names the directory that failed: `dir`, or with `strict` any
/// descendant too. Not `strict`, an unreadable descendant is pushed and skipped.
fn walk_into(dir: &Path, strict: bool, out: &mut Vec<TreeEntry>) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", shown(dir)))?;
    // A `DirEntry` keeps its directory open. Take what is needed and drop it before the recursion,
    // or a deep tree runs out of open files. `file_type` does NOT follow symlinks, so a symlink to a
    // directory is no `is_dir`.
    let mut entries = rd
        .map(|e| e.map(|e| (e.path(), e.file_type())))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| format!("{}: {e}", shown(dir)))?;
    entries.sort_by(|(a, _), (b, _)| a.file_name().cmp(&b.file_name()));
    for (path, file_type) in entries {
        let is_dir = match file_type {
            Ok(ft) => ft.is_dir(),
            Err(err) if strict => return Err(format!("{}: {err}", shown(&path))),
            Err(_) => false,
        };
        out.push(TreeEntry {
            path: path.clone(),
            is_dir,
        });
        if is_dir
            && let Err(msg) = walk_into(&path, strict, out)
            && strict
        {
            return Err(msg);
        }
    }
    Ok(())
}

/// Resolve symlinks and `.`/`..` to an absolute, real path via `std::fs::canonicalize`. Unlike the
/// purely lexical `path.normalize` (no filesystem access), this hits the real filesystem and so
/// REQUIRES the path to exist — a nonexistent path faults (recoverable `Result[str]` error).
fn canonicalize(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "canonicalize", 1)?;
    let path = arg_path(h, 0)?;
    match std::fs::canonicalize(&path) {
        Ok(p) => Ok(NativeRet::Ok(Box::new(NativeRet::Bytes(path_bytes(&p))))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Set a file's unix permission bits (e.g. `0o755`). Unix-only: the `mode` int is passed straight to
/// `PermissionsExt::from_mode` (no masking — matches `std::fs`; caller owns out-of-range bits). On a
/// non-unix target this always faults with "chmod is unix-only".
fn chmod(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "chmod", 2)?;
    let path = arg_path(h, 0)?;
    let mode = h.arg_int(1)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        match std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode as u32)) {
            Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
            Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        Ok(NativeRet::Err("chmod is unix-only".into()))
    }
}

/// Atomically replace a file: write the contents to a temp file in the SAME directory as the target,
/// then `rename` it over the target. `rename` is atomic only WITHIN one filesystem, so the temp being
/// a sibling (not in `/tmp`) is load-bearing. On any error the temp is cleaned up and the fault is
/// returned; a concurrent reader sees either the old contents or the new — never a half-written file.
/// (This is concurrent-observer atomicity via `rename`, NOT crash/power-loss durability: there is no
/// `fsync`, so an OS crash mid-op can still lose the write. Matching `write_file`, that is out of scope.)
/// When the target already exists the temp is private while it is written, then takes the target's
/// permission bits before the rename — a umask-default temp would show a restrictive (e.g. `0o600`)
/// file's new text to others. With no target the temp keeps the umask default (a genuinely new file).
fn atomic_write(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    use std::io::Write;
    expect_args(h, "atomic_write", 2)?;
    let path = arg_path(h, 0)?;
    let contents = h.arg_str(1)?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    // Only a target known to be absent is a new file: an unreadable mode stays private.
    let is_new = std::fs::metadata(&path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    let made = create_unique(&parent, ".chezzi_tmp", "", |p| create_new_file(p, !is_new));
    let (tmp, mut file) = match made {
        Ok(made) => made,
        Err((_, e)) => return Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    };
    let written = file.write_all(contents.as_bytes()).and_then(|()| {
        // Read here, not before the write: a `chmod` made during a long write must not be undone.
        if let Ok(meta) = std::fs::metadata(&path) {
            file.set_permissions(meta.permissions())?;
        }
        drop(file);
        std::fs::rename(&tmp, &path)
    });
    match written {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Ok(NativeRet::Err(format!("{}: {e}", shown(&path))))
        }
    }
}

fn glob(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "glob", 1)?;
    // W7-8 — the PATTERN is raw bytes too, and matching runs over bytes: an ASCII pattern must be able
    // to match a non-UTF-8 filename (`*.txt` over `A\xffB.txt`), and re-attaching the caller's
    // directory prefix must be byte-exact or the fix would be undone one layer up.
    let pattern = h.arg_bytes(0)?;
    let shown_pat = String::from_utf8_lossy(&pattern).into_owned(); // human-facing text only
    // W8-33 — a bad pattern is wrong regardless of whether the directory exists; `Ok([])` must never
    // again mean "your pattern was not understood". Every part is checked, not only the last one
    // (Go 1.26 `Glob("nope/[/x")` is `syntax error in pattern`).
    for part in pattern.split(|&b| b == b'/') {
        if let Err(msg) = check_pattern(part) {
            return Ok(NativeRet::Err(format!("{shown_pat}: {msg}")));
        }
    }
    let first_meta = pattern
        .iter()
        .position(|&b| matches!(b, b'*' | b'?' | b'['));
    let Some(hits) = glob_paths(&pattern, first_meta, 0) else {
        return Ok(NativeRet::Err(format!(
            "{shown_pat}: bad pattern: {GLOB_DEPTH_LIMIT} or more wildcard directory parts"
        )));
    };
    let items = hits.into_iter().map(NativeRet::Bytes).collect();
    Ok(NativeRet::Ok(Box::new(NativeRet::List(items))))
}

/// How deep [`glob_paths`] may recurse: one level per wildcard directory part. Go 1.27
/// `pathSeparatorsLimit` (CVE-2022-30632): 9999 parts match, 10000 are `ErrBadPattern`. Without it
/// a pattern of 1000000 `*/` parts overflowed the native stack and aborted the process.
const GLOB_DEPTH_LIMIT: usize = 10000;

/// Go `filepath.Glob` over a pattern already checked by [`check_pattern`]. A pattern with no
/// wildcard is returned as written when it exists (Go `Lstat`: `"a/"` and `"a/.."` match). Else the
/// directory part is expanded first, recursively when it holds a wildcard itself, and the last part
/// is matched inside each directory found. Results go directory by directory, each one's names
/// sorted by bytes (Go: `a/x` before `a-b/x`). The caller's directory prefix is kept byte-exact.
/// `None` when the recursion reaches [`GLOB_DEPTH_LIMIT`].
///
/// Beyond Go: a part that is exactly `**` stands for zero or more directories (CPython
/// `pathlib.Path.glob`): hidden ones count, a symlink to a directory is not entered, and no path is
/// listed twice. As the last part it lists every entry below the directory, not the directory.
///
/// Every level's pattern is a prefix of the caller's, so `first_meta` (the byte index of the
/// caller's first `*`, `?` or `[`; there is no escape character) answers "does this prefix hold a
/// wildcard" in O(1). Rescanning each prefix made a long literal prefix cost quadratic time.
fn glob_paths(pattern: &[u8], first_meta: Option<usize>, depth: usize) -> Option<Vec<Vec<u8>>> {
    let has_meta = |prefix: &[u8]| first_meta.is_some_and(|m| m < prefix.len());
    if depth == GLOB_DEPTH_LIMIT {
        return None;
    }
    if !has_meta(pattern) {
        return Some(match std::fs::symlink_metadata(bytes_path(pattern)) {
            Ok(_) => vec![pattern.to_vec()],
            Err(_) => Vec::new(),
        });
    }
    let (dir, pat): (Option<&[u8]>, &[u8]) = match pattern.iter().rposition(|&b| b == b'/') {
        Some(i) => (Some(&pattern[..i]), &pattern[i + 1..]),
        None => (None, pattern),
    };
    let mut hits: Vec<Vec<u8>> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for d in glob_dirs(dir, first_meta, depth + 1)? {
        if pat == b"**" {
            let below = tree_below(d.as_deref()).into_iter().map(|(p, _)| p);
            hits.extend(below.filter(|p| seen.insert(p.clone())));
            continue;
        }
        // Go `filepath.Glob` ignores I/O errors reading directories (measured Go 1.26.6:
        // `Glob("nope/*")`, `Glob("noperm/*")` and `Glob("plain.txt/*")` all give `[] err=<nil>`),
        // and its `readDirNames` discards the per-entry `Readdirnames` error the same way.
        let Ok(rd) = std::fs::read_dir(scan_path(d.as_deref())) else {
            continue;
        };
        let mut names: Vec<Vec<u8>> = rd
            .filter_map(|e| e.ok())
            .map(|e| path_bytes(Path::new(&e.file_name())))
            .filter(|name| wildcard_match(pat, name))
            .collect();
        names.sort();
        hits.extend(names.iter().map(|name| under(d.as_deref(), name)));
    }
    Some(hits)
}

/// The directories that the directory part of a [`glob_paths`] pattern names. `None` is the current
/// directory of a pattern with no directory part, whose results carry no prefix; it is not
/// `Some("")`, the root that `/x` names.
fn glob_dirs(
    dir: Option<&[u8]>,
    first_meta: Option<usize>,
    depth: usize,
) -> Option<Vec<Option<Vec<u8>>>> {
    let Some(d) = dir else {
        return Some(vec![None]);
    };
    if first_meta.is_none_or(|m| m >= d.len()) {
        return Some(vec![Some(d.to_vec())]);
    }
    // `**/**` is `**`.
    let mut base = Some(d);
    let mut any_depth = false;
    while let Some(b) = base {
        let (parent, last) = match b.iter().rposition(|&c| c == b'/') {
            Some(i) => (Some(&b[..i]), &b[i + 1..]),
            None => (None, b),
        };
        if last != b"**" {
            break;
        }
        any_depth = true;
        base = parent;
    }
    if !any_depth {
        return Some(
            glob_paths(d, first_meta, depth)?
                .into_iter()
                .map(Some)
                .collect(),
        );
    }
    if depth >= GLOB_DEPTH_LIMIT {
        return None;
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for b in glob_dirs(base, first_meta, depth + 1)? {
        let below = tree_below(b.as_deref())
            .into_iter()
            .filter(|(_, is_dir)| *is_dir)
            .map(|(p, _)| Some(p));
        out.extend(
            std::iter::once(b.clone())
                .chain(below)
                .filter(|p| seen.insert(p.clone())),
        );
    }
    Some(out)
}

/// The path to read for a [`glob_dirs`] directory.
fn scan_path(dir: Option<&[u8]>) -> std::path::PathBuf {
    bytes_path(match dir {
        None => b".",
        Some(b"") => b"/",
        Some(d) => d,
    })
}

/// `name` below a [`glob_dirs`] directory, with the prefix the caller wrote.
fn under(dir: Option<&[u8]>, name: &[u8]) -> Vec<u8> {
    let Some(d) = dir else {
        return name.to_vec();
    };
    let mut full = d.to_vec();
    full.push(b'/');
    full.extend_from_slice(name);
    full
}

/// Everything below a [`glob_dirs`] directory, and whether each entry is a directory. What cannot be
/// read is skipped, as in the rest of [`glob_paths`].
fn tree_below(dir: Option<&[u8]>) -> Vec<(Vec<u8>, bool)> {
    let root = scan_path(dir);
    let mut entries = Vec::new();
    // An unreadable root has nothing below it.
    let _ = walk_into(&root, false, &mut entries);
    entries
        .iter()
        .map(|e| {
            let rel = e.path.strip_prefix(&root).unwrap_or(&e.path);
            (under(dir, &path_bytes(rel)), e.is_dir)
        })
        .collect()
}

/// Raw OS bytes → an owned `PathBuf` (byte-exact on unix, lossy elsewhere). The `&[u8]` twin of
/// [`arg_path`], for a path already in hand (a glob's scan dir, the VM-intercepted `io` openers).
pub fn bytes_path(b: &[u8]) -> std::path::PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        std::path::PathBuf::from(std::ffi::OsStr::from_bytes(b))
    }
    #[cfg(not(unix))]
    {
        std::path::PathBuf::from(String::from_utf8_lossy(b).into_owned())
    }
}

// --- Mutations (M8+). All return `Result[nil]`, faulting (never panicking) on an I/O error,
// mirroring `write_file`'s `Ok(NativeRet::Ok(Nil))` / `Ok(NativeRet::Err("{path}: {e}"))`
// idiom so a permission-denied / missing-parent failure is a catchable Chezzi error.

/// Create a directory, recursively (like `mkdir -p`): missing parents are created and an existing
/// directory is a no-op (idempotent). Faults only on a real error (e.g. a parent component is a file).
/// An EMPTY path is an `Err`: `create_dir_all("")` returns `Ok(())` in Rust std (measured), which
/// made `mkdir("")` a silent no-op, while every sibling here (`remove_dir("")`) already reports
/// ENOENT.
fn mkdir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "mkdir", 1)?;
    let path = arg_path(h, 0)?;
    if path.as_os_str().is_empty() {
        return Ok(NativeRet::Err(format!(
            "{}: No such file or directory (os error 2)",
            shown(&path)
        )));
    }
    match std::fs::create_dir_all(&path) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Delete a single file. Faults if the path is missing or is a directory (use `remove_dir` for dirs).
fn remove_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "remove_file", 1)?;
    let path = arg_path(h, 0)?;
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Delete an EMPTY directory (non-recursive — faults on a non-empty dir, avoiding a silent `rm -rf`).
fn remove_dir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "remove_dir", 1)?;
    let path = arg_path(h, 0)?;
    match std::fs::remove_dir(&path) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Move/rename a path. Faults if the source is missing (or a cross-device move is unsupported).
fn rename(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "rename", 2)?;
    let from = arg_path(h, 0)?;
    let to = arg_path(h, 1)?;
    match std::fs::rename(&from, &to) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!(
            "{} -> {}: {e}",
            shown(&from),
            shown(&to)
        ))),
    }
}

/// Do `a` and `b` name the SAME file? Inode identity (dev+ino), not a path-string compare — a
/// symlink or a hardlink reaches one inode under two names. A missing side is never "the same",
/// so a copy to a new destination falls straight through.
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::metadata(a), std::fs::metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        }
    }
}

/// Copy a file's contents (file-only). Faults if the source is missing. The byte count is dropped
/// to keep the return shape simple, matching `write_file`'s `Result[nil]` shape.
///
/// Refuses a SAME-FILE copy (same path, or via a symlink/hardlink to one inode) with an `Err`,
/// leaving the file untouched — `std::fs::copy` opens the destination `O_TRUNC`, so without this
/// guard `copy(p, p)` returned `Ok` after wiping the file. Matches Python `shutil.copyfile`'s
/// `SameFileError` and coreutils `cp a a`.
fn copy(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "copy", 2)?;
    let from = arg_path(h, 0)?;
    let to = arg_path(h, 1)?;
    if same_file(&from, &to) {
        return Ok(NativeRet::Err(format!(
            "{} -> {}: are the same file",
            shown(&from),
            shown(&to)
        )));
    }
    match std::fs::copy(&from, &to) {
        Ok(_) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!(
            "{} -> {}: {e}",
            shown(&from),
            shown(&to)
        ))),
    }
}

/// Copy the directory `src` and everything below it to the new directory `dst`, with permission bits.
/// A symlink is copied as a symlink. `Err` when `dst` exists (CPython `shutil.copytree`), when it is
/// inside `src`, or when any directory of `src` cannot be read; those three create nothing. A later
/// error leaves the part copied so far.
fn copy_dir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "copy_dir", 2)?;
    let from = arg_path(h, 0)?;
    let to = arg_path(h, 1)?;
    Ok(match copy_tree(&from, &to) {
        Ok(()) => NativeRet::Ok(Box::new(NativeRet::Nil)),
        Err(e) => NativeRet::Err(format!("{} -> {}: {e}", shown(&from), shown(&to))),
    })
}

fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    let named = |p: &Path, e: std::io::Error| format!("{}: {e}", shown(p));
    let root = std::fs::metadata(from).map_err(|e| named(from, e))?;
    if !root.is_dir() {
        return Err("the source is not a directory".to_string());
    }
    if std::fs::symlink_metadata(to).is_ok() {
        return Err("the target exists".to_string());
    }
    let parent = to
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let real_parent = std::fs::canonicalize(parent).map_err(|e| named(parent, e))?;
    let real_from = std::fs::canonicalize(from).map_err(|e| named(from, e))?;
    if real_parent.starts_with(&real_from) {
        return Err("the target is inside the source".to_string());
    }
    let mut entries = Vec::new();
    walk_into(from, true, &mut entries)?;
    create_private_dir(to).map_err(|e| named(to, e))?;
    // A directory gets its mode last: a read-only one could not be filled. Until then, and after an
    // error, only the owner can enter it: the source may be private.
    let mut modes = vec![(to.to_path_buf(), root.permissions())];
    for e in &entries {
        let dst = to.join(e.path.strip_prefix(from).unwrap_or(&e.path));
        let meta = std::fs::symlink_metadata(&e.path).map_err(|err| named(&e.path, err))?;
        if e.is_dir {
            create_private_dir(&dst).map_err(|err| named(&dst, err))?;
            modes.push((dst, meta.permissions()));
        } else if meta.is_symlink() {
            copy_symlink(&e.path, &dst).map_err(|err| named(&e.path, err))?;
        } else if meta.is_file() {
            std::fs::copy(&e.path, &dst).map_err(|err| named(&e.path, err))?;
        } else {
            // Opening a FIFO to copy it would wait for a writer.
            return Err(format!(
                "{}: not a file, directory or symlink",
                shown(&e.path)
            ));
        }
    }
    for (dir, mode) in modes.into_iter().rev() {
        std::fs::set_permissions(&dir, mode).map_err(|e| named(&dir, e))?;
    }
    Ok(())
}

/// Create a directory that only its owner can enter.
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(dir)
}

/// Make `dst` a symlink with the target text of the symlink `src`.
fn copy_symlink(src: &Path, dst: &Path) -> std::io::Result<()> {
    let target = std::fs::read_link(src)?;
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, dst)
    }
    #[cfg(not(unix))]
    {
        let _ = (target, dst);
        Err(std::io::Error::other("symlink is unix-only"))
    }
}

/// Upper bound on `read_file` input, so a huge or unbounded file (`/dev/zero`, a multi-GB log)
/// returns a clean error instead of exhausting memory — mirroring `range`'s length cap.
const MAX_READ_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn read_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read_file", 1)?;
    // W7-8 — the path is RAW OS bytes; only the error TEXT is lossily rendered (`Path::display()`).
    let path = arg_path(h, 0)?;
    let shown = path.display();
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => return Ok(NativeRet::Err(format!("{shown}: {e}"))),
    };
    // Read at most the cap + 1 byte: if we got more than the cap, the file is over-limit.
    let mut buf = String::new();
    match file.take(MAX_READ_FILE_BYTES + 1).read_to_string(&mut buf) {
        Ok(_) if buf.len() as u64 > MAX_READ_FILE_BYTES => Ok(NativeRet::Err(format!(
            "{shown}: file exceeds the {MAX_READ_FILE_BYTES}-byte read limit"
        ))),
        Ok(_) => Ok(NativeRet::Ok(Box::new(NativeRet::Str(buf)))),
        // R1 — a non-UTF-8 file is not a mystery I/O error: point at the binary reader.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok(NativeRet::Err(format!(
            "{shown}: {e} — use fs.read_bytes for binary files"
        ))),
        Err(e) => Ok(NativeRet::Err(format!("{shown}: {e}"))),
    }
}

/// R1 — read a file as raw `bytes` (the binary twin of `read_file`, which decodes UTF-8 and so hard-
/// fails on any binary file). Same `MAX_READ_FILE_BYTES` read cap.
fn read_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read_bytes", 1)?;
    let path = arg_path(h, 0)?;
    let shown = path.display();
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => return Ok(NativeRet::Err(format!("{shown}: {e}"))),
    };
    let mut buf = Vec::new();
    match file.take(MAX_READ_FILE_BYTES + 1).read_to_end(&mut buf) {
        Ok(_) if buf.len() as u64 > MAX_READ_FILE_BYTES => Ok(NativeRet::Err(format!(
            "{shown}: file exceeds the {MAX_READ_FILE_BYTES}-byte read limit"
        ))),
        Ok(_) => Ok(NativeRet::Ok(Box::new(NativeRet::Bytes(buf)))),
        Err(e) => Ok(NativeRet::Err(format!("{shown}: {e}"))),
    }
}

/// R1 — write raw `bytes` to a file. No size cap, matching `write_file` (the cap
/// is read-side only: the writer already holds the data in memory).
fn write_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "write_bytes", 2)?;
    let path = arg_path(h, 0)?;
    let data = h.arg_bytes(1)?;
    match std::fs::write(&path, &data) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", path.display()))),
    }
}

fn write_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "write_file", 2)?;
    let path = arg_path(h, 0)?;
    let contents = h.arg_str(1)?;
    match std::fs::write(&path, &contents) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", path.display()))),
    }
}

/// Append a string to a file, creating it if absent (never truncates — complements
/// `write_file`'s overwrite). Faults on a real I/O error.
fn append_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    use std::io::Write;
    expect_args(h, "append_file", 2)?;
    let path = arg_path(h, 0)?;
    let contents = h.arg_str(1)?;
    let result = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .and_then(|mut f| f.write_all(contents.as_bytes()));
    match result {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Remove a directory and everything under it (Python `shutil.rmtree`, Go `os.RemoveAll`). A missing
/// path is an `Err`, unlike Go's `RemoveAll`: this module reports a missing path everywhere else, and
/// a silent no-op would hide a typo.
fn remove_dir_all(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "remove_dir_all", 1)?;
    let path = arg_path(h, 0)?;
    match std::fs::remove_dir_all(&path) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Create a symbolic link at `link` pointing at `target`. Unix-only; a non-unix target returns a
/// clean `Err` rather than guessing file-vs-directory (`symlink_file`/`symlink_dir`).
fn symlink(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "symlink", 2)?;
    let target = arg_path(h, 0)?;
    let link = arg_path(h, 1)?;
    #[cfg(unix)]
    {
        match std::os::unix::fs::symlink(&target, &link) {
            Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
            Err(e) => Ok(NativeRet::Err(format!(
                "{} -> {}: {e}",
                shown(&link),
                shown(&target)
            ))),
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (&target, &link);
        Ok(NativeRet::Err("symlink is unix-only".into()))
    }
}

/// Read the target of a symbolic link. The target is returned as raw OS bytes, so a non-UTF-8
/// target survives; a path that is not a symlink is an `Err` (the OS's `EINVAL`).
fn readlink(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "readlink", 1)?;
    let path = arg_path(h, 0)?;
    match std::fs::read_link(&path) {
        Ok(target) => Ok(NativeRet::Ok(Box::new(NativeRet::Bytes(path_bytes(
            &target,
        ))))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Create a hard link at `dst` for `src`.
fn link(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "link", 2)?;
    let src = arg_path(h, 0)?;
    let dst = arg_path(h, 1)?;
    match std::fs::hard_link(&src, &dst) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!(
            "{} -> {}: {e}",
            shown(&src),
            shown(&dst)
        ))),
    }
}

/// A prefix/suffix must be a bare filename piece: no path separator and no `..`. The temp name is
/// `{prefix}{pid}_{seq}_{nanos}{suffix}` joined to the temp dir, so a separator would let the caller
/// create the entry in another directory (`Path::join` does not normalise) — the result would not be
/// "in the temp dir" as the API promises. CPython `mkstemp` takes the same bare-name contract.
fn bare_name_piece(s: &str) -> bool {
    !s.chars().any(|c| c == '/' || c == '\\' || c == '\0') && s != "." && s != ".."
}

/// Run `make` on fresh names in `dir` until one does not exist yet. `make` must fail with
/// `AlreadyExists` on a taken name (`create_new`/`create_dir`), so the reservation is atomic: two
/// tasks racing the same counter still get different names, and a planted or stale entry is never
/// reused. The error carries the path it is about.
fn create_unique<T>(
    dir: &Path,
    prefix: &str,
    suffix: &str,
    make: impl Fn(&Path) -> std::io::Result<T>,
) -> Result<(std::path::PathBuf, T), (std::path::PathBuf, std::io::Error)> {
    for _ in 0..128 {
        let seq = ATOMIC_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos())
            .unwrap_or(0);
        let name = format!("{prefix}{}_{seq}_{nanos}{suffix}", std::process::id());
        let path = dir.join(name);
        match make(&path) {
            Ok(made) => return Ok((path, made)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err((path, e)),
        }
    }
    Err((
        dir.to_path_buf(),
        std::io::Error::other("could not create a unique name"),
    ))
}

/// Create a file that must not exist yet. `private` makes it `0600` on unix from the start.
fn create_new_file(path: &Path, private: bool) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if private {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    #[cfg(not(unix))]
    let _ = private;
    options.open(path)
}

/// A unique path in the system temp dir. On unix the entry is created `0600`/`0700` (what every
/// `mkstemp`/`CreateTemp`/`MkdirTemp` does): the returned path is for the caller's private data.
fn unique_temp(prefix: &str, suffix: &str, is_dir: bool) -> Result<std::path::PathBuf, String> {
    if !bare_name_piece(prefix) || !bare_name_piece(suffix) {
        return Err(
            "a make_temp_file/make_temp_dir prefix or suffix must be a bare filename piece \
                    (no path separator or \"..\")"
                .into(),
        );
    }
    let made = create_unique(&std::env::temp_dir(), prefix, suffix, |path| {
        if !is_dir {
            return create_new_file(path, true).map(drop);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            std::fs::DirBuilder::new().mode(0o700).create(path)
        }
        #[cfg(not(unix))]
        std::fs::create_dir(path)
    });
    match made {
        Ok((path, ())) => Ok(path),
        Err((path, e)) => Err(format!("{}: {e}", shown(&path))),
    }
}

/// Create a uniquely named empty file in the system temp dir and return its raw path bytes.
fn make_temp_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "make_temp_file", 2)?;
    let prefix = h.arg_str(0)?;
    let suffix = h.arg_str(1)?;
    match unique_temp(&prefix, &suffix, false) {
        Ok(p) => Ok(NativeRet::Ok(Box::new(NativeRet::Bytes(path_bytes(&p))))),
        Err(e) => Ok(NativeRet::Err(e)),
    }
}

/// Create a uniquely named empty directory in the system temp dir and return its raw path bytes.
fn make_temp_dir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "make_temp_dir", 1)?;
    let prefix = h.arg_str(0)?;
    match unique_temp(&prefix, "", true) {
        Ok(p) => Ok(NativeRet::Ok(Box::new(NativeRet::Bytes(path_bytes(&p))))),
        Err(e) => Ok(NativeRet::Err(e)),
    }
}

/// Set a file's length: shorten it, or zero-extend it. A negative `len` is an `Err` (a length cannot
/// be negative); the OS also rejects a length it cannot represent.
fn truncate(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "truncate", 2)?;
    let path = arg_path(h, 0)?;
    let len = h.arg_int(1)?;
    if len < 0 {
        return Ok(NativeRet::Err(format!(
            "{}: length must be >= 0, got {len}",
            shown(&path)
        )));
    }
    let result = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .and_then(|f| f.set_len(len as u64));
    match result {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Set a file's modification time to the UNIX-epoch second `mtime` (negative = before the epoch).
/// Uses `File::set_modified` so the call is fd-based; a read-only open is tried after a writable one,
/// because `futimens` only needs ownership on unix, not write access.
fn utime(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "utime", 2)?;
    let path = arg_path(h, 0)?;
    let secs = h.arg_int(1)?;
    let delta = std::time::Duration::from_secs(secs.unsigned_abs());
    let when = if secs >= 0 {
        std::time::UNIX_EPOCH.checked_add(delta)
    } else {
        std::time::UNIX_EPOCH.checked_sub(delta)
    };
    let Some(when) = when else {
        return Ok(NativeRet::Err(format!(
            "{}: mtime {secs} is out of range",
            shown(&path)
        )));
    };
    let file = std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .or_else(|_| std::fs::File::open(&path));
    match file.and_then(|f| f.set_modified(when)) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", shown(&path)))),
    }
}

/// Length in bytes of the UTF-8 scalar starting at `n[i]`, or `1` when `i` begins no valid sequence.
/// This is what keeps `glob`'s `?` counting CHARACTERS (Python `fnmatch` / Go `filepath.Match`) on a
/// normal filename while staying defined on a non-UTF-8 one — where "one character" has no meaning and
/// one byte is the only honest answer.
fn utf8_len_at(n: &[u8], i: usize) -> usize {
    let want = match n[i] {
        b if b < 0x80 => 1,
        b if b >> 5 == 0b110 => 2,
        b if b >> 4 == 0b1110 => 3,
        b if b >> 3 == 0b11110 => 4,
        _ => return 1, // a continuation byte or an invalid lead: not a sequence start
    };
    if i + want <= n.len() && std::str::from_utf8(&n[i..i + want]).is_ok() {
        want
    } else {
        1 // truncated or over-long: consume one byte so the walk always advances
    }
}

/// One class character at `p[j]` (Go `getEsc`): `None` at the end of the pattern or on a `]` or
/// `-`, which may not begin a class item or end a range.
fn class_char_at(p: &[u8], j: usize) -> Option<&[u8]> {
    match p.get(j) {
        None | Some(b']') | Some(b'-') => None,
        Some(_) => Some(&p[j..j + utf8_len_at(p, j)]),
    }
}

/// Parse a `[...]` character class starting at `p[i]` (`p[i] == b'['`). Returns
/// `(index just past the closing ']', negated?, [(lo, hi), ...])`, or `None` on a malformed class.
///
/// Go 1.27 `filepath.Match` rules (`getEsc`): the class is non-empty and terminated, an item may not
/// start with `]` or `-` (`[]a]`, `[-a]` are bad), and a range end may not be `]` or `-` (`[a-]` is
/// bad). An inverted range (`[c-a]`) is valid and matches nothing.
///
/// Entries compare as byte slices, which IS code-point order for valid UTF-8. There is deliberately NO
/// escape character — this matcher has never had one, and adding it would change what every
/// existing `*`/`?` pattern containing a backslash matches.
type ClassResult<'a> = Option<(usize, bool, Vec<(&'a [u8], &'a [u8])>)>;

fn class_at(p: &[u8], i: usize) -> ClassResult<'_> {
    let mut j = i + 1;
    let neg = j < p.len() && p[j] == b'^';
    if neg {
        j += 1;
    }
    let mut items: Vec<(&[u8], &[u8])> = Vec::new();
    loop {
        if j >= p.len() {
            return None; // unterminated
        }
        if p[j] == b']' && !items.is_empty() {
            return Some((j + 1, neg, items));
        }
        let lo = class_char_at(p, j)?;
        j += lo.len();
        let mut hi = lo;
        if j < p.len() && p[j] == b'-' {
            hi = class_char_at(p, j + 1)?;
            j += 1 + hi.len();
        }
        items.push((lo, hi));
    }
}

/// Reject a malformed `[` character class anywhere in `pat` — validated BEFORE `read_dir` so the
/// verdict does not depend on whether the directory exists. `Ok([])` must never mean "your pattern
/// was not understood".
fn check_pattern(pat: &[u8]) -> Result<(), String> {
    let mut i = 0;
    while i < pat.len() {
        if pat[i] == b'[' {
            match class_at(pat, i) {
                Some((next, _, _)) => i = next,
                None => return Err("bad pattern: malformed '[' character class".to_string()),
            }
        } else {
            i += utf8_len_at(pat, i);
        }
    }
    Ok(())
}

/// Match a single path component against a `*`/`?`/`[...]` wildcard (Go `filepath.Match` dialect).
/// `*` matches any run of bytes (including empty), `?` matches exactly one character, `[abc]`/
/// `[a-z]`/`[^abc]` matches one character against a POSIX character class; every other byte is
/// literal. Uses the classic greedy two-pointer algorithm with a single backtrack mark — linear-ish,
/// no exponential blowup on adversarial patterns like `*a*a*a…b`.
///
/// W7-8 — matching is over BYTES, not a decoded string: a filename need not be valid UTF-8 at all, and
/// decoding it first is exactly the bug this closes. `?` and a class's single character still consume
/// one **Unicode scalar** wherever the name actually is valid UTF-8 (Go's `filepath.Match` and
/// Python's `fnmatch` both count characters, and drifting from them would be its own bug — see
/// [`utf8_len_at`]); both fall back to one byte only for a byte that begins no valid sequence, which
/// is the only rule defined there at all.
fn wildcard_match(pat: &[u8], name: &[u8]) -> bool {
    let p = pat;
    let n = name;
    let (mut pi, mut ni) = (0, 0);
    let (mut star, mut mark) = (None, 0);
    while ni < n.len() {
        let step: Option<(usize, usize)> = if pi < p.len() && p[pi] == b'?' {
            Some((pi + 1, utf8_len_at(n, ni)))
        } else if pi < p.len() && p[pi] == b'[' {
            match class_at(p, pi) {
                Some((next, neg, items)) => {
                    let cl = utf8_len_at(n, ni);
                    let ch = &n[ni..ni + cl];
                    let hit = items.iter().any(|&(lo, hi)| lo <= ch && ch <= hi) != neg;
                    if hit { Some((next, cl)) } else { None }
                }
                None => None,
            }
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
            continue;
        } else if pi < p.len() && p[pi] == n[ni] {
            Some((pi + 1, 1))
        } else {
            None
        };
        match step {
            Some((next_pi, consumed)) => {
                pi = next_pi;
                ni += consumed;
            }
            None => {
                if let Some(s) = star {
                    // Backtrack: the last `*` swallows one more character.
                    pi = s + 1;
                    mark += 1;
                    ni = mark;
                } else {
                    return false;
                }
            }
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// Callable members. `(name, fn, kind)` — every filesystem syscall is [`Kind::Blocking`] (offloaded to
/// the dirty pool so it can't pin an M:N core worker), with no exceptions.
///
/// W7-8 — every path-taking member is `_`-prefixed and takes RAW `bytes`. It is the INTERNAL byte
/// seam: the PUBLIC name (`fs.exists`) is a bodied pure-Chezzi wrapper in `std/fs.chz` that takes a
/// `PathLike`, calls `p.as_path()`, and re-wraps a returned path into `path.Path`. The `_` is
/// convention only (there is no privacy mechanism) — stated once in `std.fs` docs, not per name.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("_list_dir", list_dir, Kind::Blocking),
    ("_exists", exists, Kind::Blocking),
    ("_is_file", is_file, Kind::Blocking),
    ("_is_dir", is_dir, Kind::Blocking),
    ("_size", size, Kind::Blocking),
    // W7-19 — these two were never in the pre-`Kind` `is_blocking` name list (they were added after
    // it was written), so until 2026-08-05 they ran INLINE and pinned a core M:N worker for their
    // syscalls — `walk` for a whole tree walk. Off-heap-safe like their siblings: `arg_path` reads
    // `Host::arg_bytes`, and the returns are primitive `NativeRet`s already crossed by members that
    // offload today (`_list_dir` returns the same `Ok(List([Bytes…]))`). Neither touches the heap, stdio or os state during the call.
    ("_stat", stat, Kind::Blocking),
    ("_walk", walk, Kind::Blocking),
    ("_canonicalize", canonicalize, Kind::Blocking),
    ("_glob", glob, Kind::Blocking),
    ("_chmod", chmod, Kind::Blocking),
    ("_atomic_write", atomic_write, Kind::Blocking),
    ("_mkdir", mkdir, Kind::Blocking),
    ("_remove_file", remove_file, Kind::Blocking),
    ("_remove_dir", remove_dir, Kind::Blocking),
    ("_remove_dir_all", remove_dir_all, Kind::Blocking),
    ("_symlink", symlink, Kind::Blocking),
    ("_readlink", readlink, Kind::Blocking),
    ("_link", link, Kind::Blocking),
    ("_make_temp_file", make_temp_file, Kind::Blocking),
    ("_make_temp_dir", make_temp_dir, Kind::Blocking),
    ("_truncate", truncate, Kind::Blocking),
    ("_utime", utime, Kind::Blocking),
    ("_rename", rename, Kind::Blocking),
    ("_copy", copy, Kind::Blocking),
    ("_copy_dir", copy_dir, Kind::Blocking),
    ("_read_file", read_file, Kind::Blocking),
    ("_write_file", write_file, Kind::Blocking),
    ("_read_bytes", read_bytes, Kind::Blocking),
    ("_write_bytes", write_bytes, Kind::Blocking),
    ("_append_file", append_file, Kind::Blocking),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal `Host` for exercising the fs natives in isolation. `strs` holds string args by
    /// index; `ints` holds int args by index (only `chmod`'s mode arg today) so the same host serves
    /// mixed str/int calls without a second type.
    #[derive(Default)]
    struct StrHost {
        strs: Vec<String>,
        ints: std::collections::HashMap<usize, i64>,
    }

    impl Host for StrHost {
        fn arg_count(&self) -> usize {
            self.strs.len() + self.ints.len()
        }
        fn arg_int(&mut self, i: usize) -> Result<i64, HostError> {
            self.ints.get(&i).copied().ok_or(HostError {
                message: "missing int arg".into(),
            })
        }
        fn arg_bool(&mut self, i: usize) -> Result<bool, HostError> {
            self.arg_int(i).map(|n| n != 0)
        }
        fn arg_float(&mut self, _i: usize) -> Result<f64, HostError> {
            Err(HostError {
                message: "no float args".into(),
            })
        }
        fn arg_is_int(&self, i: usize) -> bool {
            self.ints.contains_key(&i)
        }
        fn arg_str(&mut self, i: usize) -> Result<String, HostError> {
            self.strs.get(i).cloned().ok_or(HostError {
                message: "missing arg".into(),
            })
        }
        // W7-8 — the path-taking natives read their path through `arg_bytes` now. This unit host still
        // stores paths as `String` (every fixture it builds is UTF-8), so serve their UTF-8 bytes.
        fn arg_bytes(&mut self, i: usize) -> Result<Vec<u8>, HostError> {
            self.strs
                .get(i)
                .map(|s| s.as_bytes().to_vec())
                .ok_or(HostError {
                    message: "missing arg".into(),
                })
        }
        fn arg_str_map(&mut self, _i: usize) -> Result<Vec<(String, String)>, HostError> {
            Err(HostError {
                message: "no map args".into(),
            })
        }
        fn write_stdout(&mut self, _s: &str) {}
        fn write_stderr(&mut self, _s: &str) {}
        fn read_line(&mut self) -> Result<Option<String>, HostError> {
            Ok(None)
        }
        fn os_args(&self) -> Vec<String> {
            vec![]
        }
        fn os_env(&self, _key: &str) -> Option<String> {
            None
        }
        fn os_getcwd(&self) -> Result<Vec<u8>, HostError> {
            Ok(b"/".to_vec())
        }
    }

    fn host(strs: &[&str]) -> StrHost {
        StrHost {
            strs: strs.iter().map(|s| s.to_string()).collect(),
            ints: std::collections::HashMap::new(),
        }
    }

    /// Host for `chmod(path, mode)` and `walk(path, strict)`: str at 0, int (or bool as 0/1) at 1.
    fn host_path_mode(path: &str, mode: i64) -> StrHost {
        StrHost {
            strs: vec![path.to_string()],
            ints: std::collections::HashMap::from([(1, mode)]),
        }
    }

    use crate::test_support::TmpDir;

    /// `rel` inside `tmp`, as the `str` a native fs call takes.
    fn at(tmp: &TmpDir, rel: &str) -> String {
        tmp.join(rel).to_string_lossy().into_owned()
    }

    fn is_ok(r: NativeRet) -> bool {
        matches!(r, NativeRet::Ok(_))
    }
    fn is_err(r: NativeRet) -> bool {
        matches!(r, NativeRet::Err(_))
    }

    #[test]
    fn fs_mutations_roundtrip() {
        let tmp = TmpDir::new();
        // mkdir (recursive: creates nested parents).
        let nested = at(&tmp, "a/b/c");
        assert!(is_ok(mkdir(&mut host(&[&nested])).unwrap()));
        assert!(Path::new(&nested).is_dir());
        // mkdir is idempotent on an existing dir.
        assert!(is_ok(mkdir(&mut host(&[&nested])).unwrap()));

        // append_file creates the file if absent, then appends (never truncates).
        let f = at(&tmp, "a/b/c/log.txt");
        assert!(is_ok(append_file(&mut host(&[&f, "hello"])).unwrap()));
        assert!(is_ok(append_file(&mut host(&[&f, " world"])).unwrap()));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello world");

        // rename moves the file.
        let renamed = at(&tmp, "a/b/c/moved.txt");
        assert!(is_ok(rename(&mut host(&[&f, &renamed])).unwrap()));
        assert!(!Path::new(&f).exists());
        assert!(Path::new(&renamed).exists());

        // copy duplicates the file contents.
        let copied = at(&tmp, "a/b/c/copy.txt");
        assert!(is_ok(copy(&mut host(&[&renamed, &copied])).unwrap()));
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "hello world");
        assert!(Path::new(&renamed).exists()); // source still there

        // remove_file deletes a file.
        assert!(is_ok(remove_file(&mut host(&[&renamed])).unwrap()));
        assert!(is_ok(remove_file(&mut host(&[&copied])).unwrap()));
        assert!(!Path::new(&renamed).exists());

        // remove_dir deletes an empty dir.
        assert!(is_ok(remove_dir(&mut host(&[&nested])).unwrap()));
        assert!(!Path::new(&nested).exists());
    }

    #[test]
    fn fs_mutation_errors_are_recoverable() {
        let tmp = TmpDir::new();
        // remove_file on a missing path → Err (not panic, not Ok).
        let missing = at(&tmp, "nope.txt");
        assert!(is_err(remove_file(&mut host(&[&missing])).unwrap()));
        // remove_dir on a non-empty dir → Err (non-recursive).
        let dir = at(&tmp, "d");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(at(&tmp, "d/x"), "x").unwrap();
        assert!(is_err(remove_dir(&mut host(&[&dir])).unwrap()));
        // rename / copy from a missing source → Err.
        let dst = at(&tmp, "dst.txt");
        assert!(is_err(rename(&mut host(&[&missing, &dst])).unwrap()));
        assert!(is_err(copy(&mut host(&[&missing, &dst])).unwrap()));
        // mkdir where a parent component is a FILE → Err.
        let file = at(&tmp, "file");
        std::fs::write(&file, "x").unwrap();
        let under_file = at(&tmp, "file/sub");
        assert!(is_err(mkdir(&mut host(&[&under_file])).unwrap()));
    }

    #[test]
    fn wildcard_matches_posix_character_classes() {
        assert!(wildcard_match(b"*.[ch]", b"a.c"));
        assert!(wildcard_match(b"*.[ch]", b"b.h"));
        assert!(!wildcard_match(b"*.[ch]", b"c.txt"));
        assert!(wildcard_match(b"[a-c]x", b"bx"));
        assert!(!wildcard_match(b"[^a-c]x", b"bx"));
        assert!(!wildcard_match(b"[c-a]", b"b"));
        assert!(!wildcard_match(b"[abc]", b""));
    }

    #[test]
    fn check_pattern_rejects_a_malformed_class() {
        assert!(check_pattern(b"*.[ch").is_err());
        assert!(check_pattern(b"*.[ch]").is_ok());
    }

    #[test]
    fn wildcard_star_and_question() {
        assert!(wildcard_match(b"*.txt", b"a.txt"));
        assert!(wildcard_match(b"*.txt", b".txt"));
        assert!(!wildcard_match(b"*.txt", b"a.md"));
        assert!(wildcard_match(b"a?c", b"abc"));
        assert!(!wildcard_match(b"a?c", b"ac"));
        assert!(wildcard_match(b"*", b"anything"));
        assert!(wildcard_match(b"foo*bar", b"fooXYZbar"));
        assert!(!wildcard_match(b"foo*bar", b"fooXYZbaz"));
        assert!(wildcard_match(b"exact", b"exact"));
        assert!(!wildcard_match(b"exact", b"exacted"));
    }

    /// W7-8 — the matcher runs over BYTES, so an ASCII pattern still matches a filename that is not
    /// valid UTF-8 at all (the whole point: decoding it first is the bug being closed).
    #[test]
    fn wildcard_matches_a_non_utf8_name() {
        assert!(wildcard_match(b"*.txt", b"A\xffB.txt"));
        assert!(wildcard_match(b"A?B.txt", b"A\xffB.txt"));
        assert!(!wildcard_match(b"*.md", b"A\xffB.txt"));
    }

    /// W7-8 (review) — `?` must still count one **Unicode scalar**, not one byte, on a name that IS
    /// valid UTF-8: Python `fnmatch` and Go `filepath.Match` both count characters, and a byte-counting
    /// `?` would silently stop matching every non-ASCII filename.
    #[test]
    fn wildcard_question_counts_one_character_not_one_byte() {
        assert!(wildcard_match("a?c".as_bytes(), "aéc".as_bytes())); // é is 2 bytes
        assert!(wildcard_match("?".as_bytes(), "😀".as_bytes())); // 4 bytes, one scalar
        assert!(wildcard_match("a??".as_bytes(), "aéf".as_bytes()));
        assert!(!wildcard_match("a?".as_bytes(), "aéf".as_bytes())); // one scalar left over
        // ...and it degrades to ONE byte only where no valid sequence starts.
        assert!(wildcard_match(b"a?c", b"a\xffc"));
        assert!(!wildcard_match(b"a?c", b"a\xff\xfec"));
    }

    /// Regression (review): a multi-star pattern against a long non-matching name must not blow up
    /// exponentially. The greedy two-pointer matcher returns near-instantly.
    #[test]
    fn wildcard_no_catastrophic_backtracking() {
        let pat = b"*a*a*a*a*a*a*a*a*a*a*b";
        let name = vec![b'a'; 64]; // no 'b' → never matches
        assert!(!wildcard_match(pat, &name));
        assert!(wildcard_match(b"*a*a*b", b"aaaaaaab"));
    }

    /// Unwrap an `Ok(Bytes)` NativeRet's path payload into a `String` (W7-8 — the path-returning
    /// natives hand back RAW bytes now; every fixture here is UTF-8, so the decode is exact).
    fn ok_str(r: NativeRet) -> String {
        match r {
            NativeRet::Ok(inner) => match *inner {
                NativeRet::Bytes(b) => String::from_utf8(b).expect("utf-8 fixture path"),
                other => panic!("expected ?Bytes, got ?{other:?}"),
            },
            other => panic!("expected ?Bytes, got {other:?}"),
        }
    }

    /// `canonicalize` resolves symlinks + `.`/`..` to the real absolute path (unlike the purely
    /// lexical `path.normalize`). Unix-only symlink fixture.
    #[cfg(unix)]
    #[test]
    fn fs_canonicalize_resolves_symlink() {
        let tmp = TmpDir::new();
        let target = at(&tmp, "target.txt");
        std::fs::write(&target, "x").unwrap();
        let link = at(&tmp, "link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        // canonicalize(link) resolves to the real target path.
        let got = ok_str(canonicalize(&mut host(&[&link])).unwrap());
        let want = std::fs::canonicalize(&target).unwrap();
        assert_eq!(got, want.to_string_lossy());
        // A nonexistent path errs (canonicalize requires the path to exist).
        assert!(is_err(
            canonicalize(&mut host(&[&at(&tmp, "nope")])).unwrap()
        ));
    }

    /// `chmod` sets the unix permission bits; a metadata read confirms them.
    #[cfg(unix)]
    #[test]
    fn fs_chmod_sets_mode() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TmpDir::new();
        let f = at(&tmp, "f");
        std::fs::write(&f, "x").unwrap();
        assert!(is_ok(chmod(&mut host_path_mode(&f, 0o644)).unwrap()));
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o644
        );
        assert!(is_ok(chmod(&mut host_path_mode(&f, 0o600)).unwrap()));
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
        // chmod on a missing path errs.
        assert!(is_err(
            chmod(&mut host_path_mode(&at(&tmp, "nope"), 0o644)).unwrap()
        ));
    }

    /// `atomic_write` writes the contents via a same-dir temp + rename, leaving no stray temp file.
    #[test]
    fn fs_atomic_write_writes_and_leaves_no_temp() {
        let tmp = TmpDir::new();
        let f = at(&tmp, "out.txt");
        assert!(is_ok(atomic_write(&mut host(&[&f, "hello"])).unwrap()));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "hello");
        // Overwrite atomically.
        assert!(is_ok(atomic_write(&mut host(&[&f, "world"])).unwrap()));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "world");
        // Exactly one entry named out.txt — proves the temp was same-dir + got renamed, not stranded.
        let names: Vec<String> = std::fs::read_dir(&tmp.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["out.txt".to_string()]);
        // A nonexistent parent dir errs.
        assert!(is_err(
            atomic_write(&mut host(&[&at(&tmp, "no/dir/x.txt"), "y"])).unwrap()
        ));
    }

    // --- fs.stat/fs.walk (gaps §6 metadata READ + recursive walk) ---

    /// Pull the `Ok(Struct)` fields out of a `NativeRet`, else panic.
    fn ok_struct_fields(r: NativeRet) -> (String, Vec<(String, NativeRet)>) {
        match r {
            NativeRet::Ok(inner) => match *inner {
                NativeRet::Struct { name, fields } => (name, fields),
                other => panic!("expected ?Struct, got ?{other:?}"),
            },
            other => panic!("expected ?Struct, got {other:?}"),
        }
    }

    /// `stat` reads real filesystem metadata into a `FileInfo` struct: known byte size, positive
    /// mtime, nonzero mode (unix), and the is_dir/is_file/is_symlink flags.
    #[test]
    fn fs_stat_reads_metadata() {
        let tmp = TmpDir::new();
        let f = at(&tmp, "hello.txt");
        std::fs::write(&f, "hello\n").unwrap(); // 6 bytes
        let (name, fields) = ok_struct_fields(stat(&mut host(&[&f])).unwrap());
        assert_eq!(name, "FileInfo");
        let mut names: Vec<&str> = fields.iter().map(|(n, _)| n.as_str()).collect();
        names.sort_unstable();
        let mut decl = crate::native::native_struct_layout("FileInfo")
            .expect("a FileInfo decl")
            .to_vec();
        decl.sort_unstable();
        assert_eq!(
            names, decl,
            "the stat builder's fields are not FileInfo's decl's"
        );
        assert_eq!(fields[0].1, NativeRet::Int(6)); // size
        assert!(matches!(fields[1].1, NativeRet::Int(t) if t > 0)); // mtime
        #[cfg(unix)]
        assert!(matches!(fields[4].1, NativeRet::Int(m) if m != 0)); // mode
        assert_eq!(fields[10].1, NativeRet::Bool(false)); // is_dir
        assert_eq!(fields[11].1, NativeRet::Bool(true)); // is_file
        assert_eq!(fields[12].1, NativeRet::Bool(false)); // is_symlink

        // stat a directory → is_dir true / is_file false.
        let (_, dfields) = ok_struct_fields(stat(&mut host(&[&at(&tmp, ".")])).unwrap());
        assert_eq!(dfields[10].1, NativeRet::Bool(true)); // is_dir
        assert_eq!(dfields[11].1, NativeRet::Bool(false)); // is_file

        // stat a missing path → Err (recoverable, not a fault).
        assert!(is_err(stat(&mut host(&[&at(&tmp, "nope")])).unwrap()));
    }

    /// `stat` follows symlinks for size/is_file (matches `stat`/os.stat default) but reports
    /// is_symlink=true from a separate symlink_metadata check.
    #[cfg(unix)]
    #[test]
    fn fs_stat_follows_symlink_but_flags_it() {
        let tmp = TmpDir::new();
        let target = at(&tmp, "t.txt");
        std::fs::write(&target, "abcd").unwrap(); // 4 bytes
        let link = at(&tmp, "link.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let (_, fields) = ok_struct_fields(stat(&mut host(&[&link])).unwrap());
        assert_eq!(fields[0].1, NativeRet::Int(4)); // size = target (followed)
        assert_eq!(fields[11].1, NativeRet::Bool(true)); // is_file (target)
        assert_eq!(fields[12].1, NativeRet::Bool(true)); // is_symlink
    }

    /// Unwrap `Ok(List(Bytes…))` into the path strings, else panic (W7-8 — raw bytes now).
    fn ok_str_list(r: NativeRet) -> Vec<String> {
        match r {
            NativeRet::Ok(inner) => match *inner {
                NativeRet::List(items) => items
                    .into_iter()
                    .map(|it| match it {
                        NativeRet::Bytes(b) => String::from_utf8(b).expect("utf-8 fixture path"),
                        other => panic!("expected Bytes item, got {other:?}"),
                    })
                    .collect(),
                other => panic!("expected ?List, got ?{other:?}"),
            },
            other => panic!("expected ?List, got {other:?}"),
        }
    }

    /// `walk` recursively lists every entry under a root in a deterministic per-dir-sorted, dir-before-
    /// children order (required for byte-identical output regardless of worker count). The root itself is excluded.
    #[test]
    fn fs_walk_recursive_sorted() {
        let tmp = TmpDir::new();
        let root = at(&tmp, "root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(at(&tmp, "root/a.txt"), "a").unwrap();
        std::fs::write(at(&tmp, "root/b.txt"), "b").unwrap();
        std::fs::create_dir(at(&tmp, "root/sub")).unwrap();
        std::fs::write(at(&tmp, "root/sub/c.txt"), "c").unwrap();
        let got = ok_str_list(walk(&mut host_path_mode(&root, 0)).unwrap());
        assert_eq!(
            got,
            vec![
                at(&tmp, "root/a.txt"),
                at(&tmp, "root/b.txt"),
                at(&tmp, "root/sub"),
                at(&tmp, "root/sub/c.txt"),
            ]
        );
        // walk a missing root → Err.
        assert!(is_err(
            walk(&mut host_path_mode(&at(&tmp, "nope"), 0)).unwrap()
        ));
    }

    /// `walk` lists a symlinked directory entry but does NOT recurse into it (cycle guard).
    #[cfg(unix)]
    #[test]
    fn fs_walk_does_not_follow_symlink_dirs() {
        let tmp = TmpDir::new();
        let root = at(&tmp, "r");
        std::fs::create_dir(&root).unwrap();
        let real = at(&tmp, "r/real");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(at(&tmp, "r/real/x.txt"), "x").unwrap();
        // A symlink to the sibling dir — must be listed but NOT descended.
        std::os::unix::fs::symlink(&real, at(&tmp, "r/lnk")).unwrap();
        let got = ok_str_list(walk(&mut host_path_mode(&root, 0)).unwrap());
        assert_eq!(
            got,
            vec![
                at(&tmp, "r/lnk"), // symlink entry listed, not recursed
                at(&tmp, "r/real"),
                at(&tmp, "r/real/x.txt"),
            ]
        );
    }

    /// A `strict` `walk` over a readable root holding an unreadable subdirectory must name the subdirectory in
    /// the `Err`, not the root — the message is formatted at the level that actually failed.
    #[cfg(unix)]
    #[test]
    fn fs_walk_error_names_the_failing_subdir_not_the_root() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TmpDir::new();
        let root = at(&tmp, "wroot");
        let sub = at(&tmp, "wroot/sub");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&sub).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o000)).unwrap();
        let got = walk(&mut host_path_mode(&root, 1)).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o755)).unwrap();
        match got {
            NativeRet::Err(msg) => assert!(
                msg.starts_with(sub.as_str()),
                "expected the message to name {sub}, got {msg}"
            ),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    /// `walk` over an unreadable root must still name the root — the fix moves blame onto the
    /// failing path, it must not move blame off the root.
    #[cfg(unix)]
    #[test]
    fn fs_walk_unreadable_root_still_names_the_root() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TmpDir::new();
        let root = at(&tmp, "wroot2");
        std::fs::create_dir(&root).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o000)).unwrap();
        let got = walk(&mut host_path_mode(&root, 0)).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        match got {
            NativeRet::Err(msg) => assert!(
                msg.starts_with(root.as_str()),
                "expected the message to name {root}, got {msg}"
            ),
            other => panic!("expected Err, got {other:?}"),
        }
    }

    /// Overwriting an existing restrictive file must PRESERVE its mode — the rename swaps in a fresh
    /// umask-default temp inode, which would otherwise silently widen a `0o600` file to `~0o644`.
    #[cfg(unix)]
    #[test]
    fn fs_atomic_write_preserves_target_mode() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TmpDir::new();
        let f = at(&tmp, "secret");
        std::fs::write(&f, "old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(is_ok(atomic_write(&mut host(&[&f, "new"])).unwrap()));
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "new");
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600,
            "atomic_write widened a 0o600 target"
        );
    }

    /// The temp file next to a private target is private while it is being written, not only after:
    /// it already holds the new text. A watcher reads its mode during large writes.
    #[cfg(unix)]
    #[test]
    fn fs_atomic_write_temp_is_private_while_written() {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::AtomicBool;
        let tmp = TmpDir::new();
        let f = at(&tmp, "secret");
        std::fs::write(&f, "old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
        let text = "x".repeat(32 << 20);
        let done = AtomicBool::new(false);
        let modes = std::thread::scope(|s| {
            let watcher = s.spawn(|| {
                let mut modes = std::collections::BTreeSet::new();
                while !done.load(Ordering::Relaxed) {
                    for e in std::fs::read_dir(&tmp.0).unwrap().flatten() {
                        if e.file_name() != "secret"
                            && let Ok(m) = std::fs::symlink_metadata(e.path())
                        {
                            modes.insert(m.permissions().mode() & 0o777);
                        }
                    }
                }
                modes
            });
            for _ in 0..5 {
                assert!(is_ok(atomic_write(&mut host(&[&f, &text])).unwrap()));
            }
            done.store(true, Ordering::Relaxed);
            watcher.join().unwrap()
        });
        assert_eq!(
            modes.into_iter().collect::<Vec<_>>(),
            vec![0o600],
            "modes seen on the temp file"
        );
    }

    /// A new file still gets the default mode, the same as `write_file` gives.
    #[cfg(unix)]
    #[test]
    fn fs_atomic_write_new_file_has_the_default_mode() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TmpDir::new();
        let (plain, atomic) = (at(&tmp, "plain"), at(&tmp, "atomic"));
        std::fs::write(&plain, "x").unwrap();
        assert!(is_ok(atomic_write(&mut host(&[&atomic, "x"])).unwrap()));
        let mode = |p: &str| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&atomic), mode(&plain));
    }

    /// A `chmod` of the target during a long write is kept: the mode is read at the rename.
    #[cfg(unix)]
    #[test]
    fn fs_atomic_write_keeps_a_chmod_made_during_the_write() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TmpDir::new();
        let f = at(&tmp, "out");
        std::fs::write(&f, "old").unwrap();
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o644)).unwrap();
        let text = "x".repeat(32 << 20);
        std::thread::scope(|s| {
            s.spawn(|| {
                while std::fs::read_dir(&tmp.0).unwrap().count() < 2 {}
                std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o600)).unwrap();
            });
            assert!(is_ok(atomic_write(&mut host(&[&f, &text])).unwrap()));
            // Ends the watcher's loop if it never saw the temp file.
            std::fs::write(at(&tmp, "end"), "").unwrap();
        });
        assert_eq!(
            std::fs::metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    /// A target whose mode cannot be read is not "a new file": the text stays private.
    #[cfg(unix)]
    #[test]
    fn fs_atomic_write_stays_private_when_the_mode_is_unreadable() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = TmpDir::new();
        let (dir, f) = (at(&tmp, "locked"), at(&tmp, "link"));
        std::fs::create_dir(&dir).unwrap();
        let target = at(&tmp, "locked/t");
        std::fs::write(&target, "old").unwrap();
        let set =
            |p: &str, m| std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        set(&target, 0o600);
        std::os::unix::fs::symlink(&target, &f).unwrap();
        set(&dir, 0o000);
        let wrote = atomic_write(&mut host(&[&f, "new"])).unwrap();
        set(&dir, 0o700);
        assert!(is_ok(wrote));
        assert_eq!(
            std::fs::symlink_metadata(&f).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
