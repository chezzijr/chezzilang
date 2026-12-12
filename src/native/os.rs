//! `std.os` — native process/environment access (M6c).
//!
//! Reads its data from the engine's injected [`super::HostConfig`] (args/env), never directly from
//! the real process — so runs are deterministic and testable. `getcwd` queries the real working
//! directory (an inherent process property).
//!
//! `exit(code)` is a cooperative hard exit: it records the code on the host and returns an error
//! sentinel that unwinds past any `recover:` to the top level, where the driver reports it as the
//! process exit status (clamped to `0..=255`). It is *not* catchable.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};

fn args(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "args", 0)?;
    let items = h.os_args().into_iter().map(NativeRet::Str).collect();
    Ok(NativeRet::List(items))
}

fn env(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "env", 1)?;
    let key = h.arg_str(0)?;
    match h.os_env(&key) {
        Some(v) => Ok(NativeRet::Some(Box::new(NativeRet::Str(v)))),
        None => Ok(NativeRet::None),
    }
}

/// `getcwd()` — the real working directory as RAW OS bytes (W7-8). `std/os.chz`'s bodied wrapper
/// re-wraps them into a `path.Path`, so the public signature is `Result[path.Path]` — a concrete
/// return type with NO type argument and no turbofish (a type-arg-dependent return is unimplementable
/// here: type args are erased before `Vm::call_native`).
fn getcwd(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "getcwd", 0)?;
    match h.os_getcwd() {
        Ok(p) => Ok(NativeRet::Ok(Box::new(NativeRet::Bytes(p)))),
        Err(e) => Ok(NativeRet::Err(e.message)),
    }
}

/// `getpid()` — the current process id (a real process property).
fn getpid(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "getpid", 0)?;
    Ok(NativeRet::Int(std::process::id() as i64))
}

/// `platform()` — the compile-time OS name (`"linux"`/`"macos"`/`"windows"`/…), from
/// `std::env::consts::OS`. Engine-agnostic.
fn platform(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "platform", 0)?;
    Ok(NativeRet::Str(std::env::consts::OS.to_string()))
}

/// `hostname()` — the system hostname via `libc::gethostname` (libc is already a dep — no new one).
/// `None` on the rare syscall failure — `Option[str]`, the same shape `env`/`home_dir` already use,
/// rather than a `""` that's indistinguishable from a real, if absurd, hostname.
fn hostname(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "hostname", 0)?;
    // ponytail: small unsafe libc::gethostname (same shape as cffi/net's existing libc use); a fixed
    // 256-byte buffer covers HOST_NAME_MAX (64 on Linux), lossy-decoded, None on nonzero return.
    // `libc::c_char` is i8 on x86_64 but u8 on aarch64/arm — use the platform alias so the buffer
    // element type matches `gethostname`'s `*mut c_char` on every target (not just the x86_64 dev box).
    let mut buf = [0 as libc::c_char; 256];
    let name = unsafe {
        if libc::gethostname(buf.as_mut_ptr(), buf.len() - 1) != 0 {
            None
        } else {
            let cstr = std::ffi::CStr::from_ptr(buf.as_ptr());
            Some(cstr.to_string_lossy().into_owned())
        }
    };
    match name {
        Some(v) => Ok(NativeRet::Some(Box::new(NativeRet::Str(v)))),
        None => Ok(NativeRet::None),
    }
}

/// `home_dir()` — the user home from the HostConfig `HOME` (the SAME source `env` reads, not
/// `std::env::var`), so an injected env decides it. `None` when unset. Unix-focused (Windows
/// `USERPROFILE` fallback is a follow-up).
fn home_dir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "home_dir", 0)?;
    match h.os_env("HOME") {
        Some(v) => Ok(NativeRet::Some(Box::new(NativeRet::Str(v)))),
        None => Ok(NativeRet::None),
    }
}

/// `cpu_count()` — the number of logical CPUs this process may use. `available_parallelism` respects
/// affinity/cgroup limits and never returns 0; fall back to 1 if the OS query fails.
fn cpu_count(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "cpu_count", 0)?;
    let n = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1) as i64;
    Ok(NativeRet::Int(n))
}

/// Is `p` a regular file this process may execute? On unix `access(2)` asks the kernel for THIS
/// process's permission — the `execvp`/Python `shutil.which`/Go `exec.LookPath` rule. A mode-bit mask
/// would accept a root-owned `0700` binary or a `0001` file the caller cannot run. Elsewhere
/// `is_file` is the best portable answer.
fn executable(p: &std::path::Path) -> bool {
    let Ok(m) = std::fs::metadata(p) else {
        return false;
    };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt as _;
        let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else {
            return false;
        };
        // SAFETY: `c` is a valid NUL-terminated path that outlives the call.
        unsafe { libc::access(c.as_ptr(), libc::X_OK) == 0 }
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// `_which(name, path)` — search the `path` value (the public `which` passes `env("PATH")`, the SAME
/// injected map `env` reads) for an executable regular file. A name containing a separator is checked
/// directly. Returns the raw path bytes, so a non-UTF-8 PATH entry survives; the public `os.which`
/// wraps it as `path.Path?`. `Kind::Blocking`: one `access(2)` per PATH entry can stall on a network
/// mount, so it never pins a core worker.
fn which(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_which", 2)?;
    let name = h.arg_str(0)?;
    let path_var = h.arg_str(1)?;
    let sep = if cfg!(unix) { '/' } else { '\\' };
    let found = if name.contains(sep) {
        let p = std::path::Path::new(&name);
        executable(p).then(|| p.to_path_buf())
    } else {
        let split = if cfg!(unix) { ':' } else { ';' };
        path_var
            .split(split)
            .map(|dir| {
                let dir = if dir.is_empty() { "." } else { dir };
                std::path::Path::new(dir).join(&name)
            })
            .find(|p| executable(p))
    };
    match found {
        Some(p) => Ok(NativeRet::Some(Box::new(NativeRet::Bytes(
            super::fs::path_bytes(&p),
        )))),
        None => Ok(NativeRet::None),
    }
}

/// `getppid()` — the parent process id. `0` on a non-unix target (the repo targets unix).
fn getppid(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "getppid", 0)?;
    #[cfg(unix)]
    let ppid = unsafe { libc::getppid() } as i64;
    #[cfg(not(unix))]
    let ppid = 0;
    Ok(NativeRet::Int(ppid))
}

/// `unsetenv(key)` — remove a key from the HostConfig env map (`env`/`environ` then stop seeing it).
fn unsetenv(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "unsetenv", 1)?;
    let key = h.arg_str(0)?;
    h.os_unsetenv(key);
    Ok(NativeRet::Nil)
}

/// `uid()` / `gid()` — the real user/group id. `0` on a non-unix target.
fn uid(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "uid", 0)?;
    #[cfg(unix)]
    let id = unsafe { libc::getuid() } as i64;
    #[cfg(not(unix))]
    let id = 0;
    Ok(NativeRet::Int(id))
}

fn gid(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "gid", 0)?;
    #[cfg(unix)]
    let id = unsafe { libc::getgid() } as i64;
    #[cfg(not(unix))]
    let id = 0;
    Ok(NativeRet::Int(id))
}

/// `username()` — the login name of the real user id, via `getpwuid_r` with a buffer that grows on
/// `ERANGE` (an NSS/LDAP entry with a long GECOS field is legitimately bigger than a 1 KiB buffer).
/// `None` when the lookup fails (no passwd entry, a non-unix target) rather than an empty string that
/// names nobody. `Kind::Blocking`: NSS can be a network lookup, so it never pins a core worker.
fn username(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "username", 0)?;
    #[cfg(unix)]
    {
        let uid = unsafe { libc::getuid() };
        // `sysconf` is the suggested starting size; 1 KiB is its usual answer and a safe floor.
        let hint = unsafe { libc::sysconf(libc::_SC_GETPW_R_SIZE_MAX) };
        let mut cap = if hint > 0 { hint as usize } else { 1024 };
        loop {
            let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
            let mut buf = vec![0 as libc::c_char; cap];
            let mut out: *mut libc::passwd = std::ptr::null_mut();
            let rc =
                unsafe { libc::getpwuid_r(uid, &mut pwd, buf.as_mut_ptr(), buf.len(), &mut out) };
            if rc == libc::EINTR {
                continue;
            }
            if rc == libc::ERANGE && cap < (1 << 20) {
                cap *= 2;
                continue;
            }
            if rc != 0 || out.is_null() || pwd.pw_name.is_null() {
                return Ok(NativeRet::None);
            }
            let name = unsafe { std::ffi::CStr::from_ptr(pwd.pw_name) };
            return Ok(NativeRet::Some(Box::new(NativeRet::Str(
                name.to_string_lossy().into_owned(),
            ))));
        }
    }
    #[cfg(not(unix))]
    {
        Ok(NativeRet::None)
    }
}

/// `temp_dir()` — the system temp directory (`std::env::temp_dir()`). Engine-agnostic.
///
/// W7-8 (review) — RAW OS bytes, like `getcwd`. `std::env::temp_dir()` reads `$TMPDIR` through
/// `var_os`, so it is byte-exact at the source; the old `.display().to_string()` threw that away and
/// left a path-RETURNING API through which a `U+FFFD` path was still constructible — the same defect
/// class W7-8 closes, in a site its original report did not name.
fn temp_dir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "temp_dir", 0)?;
    Ok(NativeRet::Bytes(super::fs::path_bytes(
        &std::env::temp_dir(),
    )))
}

/// `environ()` — ALL environment variables from the SAME HostConfig env map `env` reads (shared by
/// `Arc` across M:N workers), sorted by key (see `VmHost::os_environ`). Paired with `setenv` (which
/// writes that map), so a `setenv` is observed here too — one consistent source.
fn environ(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "environ", 0)?;
    let pairs = h
        .os_environ()
        .into_iter()
        .map(|(k, v)| (NativeRet::Str(k), NativeRet::Str(v)))
        .collect();
    Ok(NativeRet::Map(pairs))
}

/// `setenv(key, value)` — set an env var in the HostConfig env map (the source `env`/`environ` read),
/// shared by `Arc` across M:N workers so the write is visible to the parent + sibling tasks. Does NOT
/// touch `std::env::set_var` (a third disagreeing, process-global-racy source).
fn setenv(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "setenv", 2)?;
    let key = h.arg_str(0)?;
    let value = h.arg_str(1)?;
    h.os_setenv(key, value);
    Ok(NativeRet::Nil)
}

/// `chdir(path) -> Result[nil]` — change the REAL process cwd (`getcwd` reads the real cwd, so this
/// mutates the same). `Err` on failure.
///
/// ponytail: process-global cwd — shared by all M:N workers; a task's chdir shifts sibling tasks'
/// relative paths. Python/Go have the same ceiling; per-task virtual cwd would need a whole path-resolution
/// layer, not worth it.
fn chdir(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "chdir", 1)?;
    let p = super::fs::arg_path(h, 0)?;
    match std::env::set_current_dir(&p) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", super::fs::shown(&p)))),
    }
}

/// `exit(code)` — record a cooperative hard exit and unwind. The returned error is a sentinel: the
/// engine recognizes the pending exit and reports `code` as the process exit status rather than a
/// runtime error. The message is never surfaced (the unwind is intercepted before it prints).
fn exit(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "exit", 1)?;
    let code = h.arg_int(0)?;
    h.request_exit(code);
    Err(HostError {
        message: "exit".into(),
    })
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("args", args, Kind::Inline),
    ("env", env, Kind::Inline),
    // W7-8 — `_`-prefixed = the INTERNAL byte seam (raw `bytes` in/out); the public `getcwd`/`chdir`
    // are bodied `PathLike`/`path.Path` wrappers in `std/os.chz`.
    ("_getcwd", getcwd, Kind::Inline),
    ("exit", exit, Kind::Inline),
    ("getpid", getpid, Kind::Inline),
    ("platform", platform, Kind::Inline),
    ("hostname", hostname, Kind::Inline),
    ("home_dir", home_dir, Kind::Inline),
    ("cpu_count", cpu_count, Kind::Inline),
    ("_which", which, Kind::Blocking),
    ("getppid", getppid, Kind::Inline),
    ("unsetenv", unsetenv, Kind::Inline),
    ("uid", uid, Kind::Inline),
    ("gid", gid, Kind::Inline),
    ("username", username, Kind::Blocking),
    ("_temp_dir", temp_dir, Kind::Inline),
    ("environ", environ, Kind::Inline),
    ("setenv", setenv, Kind::Inline),
    ("_chdir", chdir, Kind::Inline),
];
