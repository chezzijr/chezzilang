//! `std.process` — run a shell command and capture its output (M8).
//!
//! `cmd(line)` runs `line` through `sh -c`, so a full command line works (pipes, redirects,
//! arguments). The result mirrors how you read a command at a terminal: exit status 0 yields
//! `Ok(stdout)` as text, any other status (or a spawn failure) yields `Err(stderr)` — note that on
//! failure stdout is discarded (only stderr is surfaced). `cmd` decodes stdout strictly: non-UTF-8
//! is `Err` naming `run`, never a mangled string. This hits the real process table directly (like
//! `std.io.read_file` hits the real filesystem); it does not route through the injected `HostConfig`.
//!
//! SECURITY: because the line is handed to the shell (`shell=True`-style, like Python's
//! `subprocess`), interpolating untrusted input into it is a shell-injection vector. Callers must
//! sanitize or avoid building `cmd` strings from untrusted data.
//!
//! W6-4 — TEXT vs BYTES. `ProcResult.stdout`/`.stderr` are RAW BYTES (the binary-carrier standard,
//! `docs/design/stdlib-gaps.md` §1): `run`/`run_args` decode nothing, so an image/zip/non-UTF-8 stream
//! survives byte-exactly. Text is an explicit `r.stdout.decode()` (strict, `str!`) or
//! `r.stdout.decode_lossy()` (display only). `cmd` is the text convenience and decodes strictly: a
//! non-UTF-8 stdout is `Err` naming `run`, never a silently mangled string. That is the one place the
//! old lossy view remains: `cmd` has no place to put both text and the exact bytes, so it refuses
//! rather than corrupt. The byte-exact stdout-only twins `run_bytes`/`run_args_bytes` stay as the
//! no-status-channel convenience: any failed child is `Err` (stderr as the message, a status line if
//! it wrote none) — `Ok(bytes)` means "the command succeeded and these are its bytes". That is the
//! ratified R1 bytes-twin rule, stated verbatim by `request.rs`'s `lower_result_bytes` ("a non-2xx
//! status here MUST become `Err` — otherwise a 404/500 HTML error page comes back as `Ok(bytes)` and
//! a caller writes it to disk as if the download succeeded"). Returning `Ok` for a failed child would
//! make `run_bytes("gzip -dc missing.gz")` indistinguishable from a command that legitimately printed
//! nothing. A command that exits non-zero *and* has meaningful stdout (`grep`, `diff`) belongs on
//! `run`/`run_args`, which carry `code` + both byte streams.
//!
//! `run(line)` / `run_args(prog, args)` are the structured forms: both return `Result[ProcResult]`
//! where `ProcResult{stdout: bytes, stderr: bytes, code: int}` carries BOTH streams and the exit
//! code. A non-zero exit is a NORMAL `Ok(ProcResult)` with `code != 0` (stdout is NOT discarded) —
//! only a spawn failure (no such program, permission denied) is `Err`. A signal-killed process has
//! no exit code; it is reported as `code = -1`. `run` still goes through `sh -c` (same shell
//! semantics as `cmd`, same injection caveat); `run_args` runs `prog` directly with `args` as the
//! argv vector — NO shell — so metacharacters in `args` are passed literally and are injection-safe.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};

/// Run `line` through `sh -c` and capture both streams (the shell form: `cmd`/`run`/`run_bytes`).
fn spawn_shell(line: &str) -> std::io::Result<std::process::Output> {
    std::process::Command::new("sh")
        .arg("-c")
        .arg(line)
        .output()
}

fn cmd(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "cmd", 1)?;
    let line = h.arg_str(0)?;
    match spawn_shell(&line) {
        Ok(out) => {
            if out.status.success() {
                match String::from_utf8(out.stdout) {
                    Ok(stdout) => Ok(NativeRet::Ok(Box::new(NativeRet::Str(stdout)))),
                    Err(_) => Ok(NativeRet::Err(
                        "cmd: stdout is not valid UTF-8; use run(...).stdout for the exact bytes"
                            .into(),
                    )),
                }
            } else {
                Ok(NativeRet::Err(failure_msg(&out)))
            }
        }
        Err(e) => Ok(NativeRet::Err(format!("failed to run command: {e}"))),
    }
}

/// The `Err` payload for a child that exited non-zero, shared by `cmd` and the W6-4 bytes twins (the
/// three status-channel-less forms). stderr is the message; fall back to a status line if it wrote
/// nothing there, so the error is never an empty string. Decoded lossily — this is a DIAGNOSTIC
/// rendering, not user payload (the payload path is `Ok(bytes)`), so U+FFFD here loses nothing.
fn failure_msg(out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if stderr.is_empty() {
        match out.status.code() {
            Some(c) => format!("command exited with status {c}"),
            None => "command terminated by signal".to_string(),
        }
    } else {
        stderr
    }
}

/// W6-4 — the bytes twin's result: the child's stdout, byte-exact, on SUCCESS only. `Result[bytes]` has
/// no status channel, so a failed child MUST be `Err` (`cmd`'s partition, and the ratified R1 rule
/// `request.rs::lower_result_bytes` states verbatim) — otherwise `Ok(b"")` for a failed command is
/// byte-identical to a successful one that printed nothing and the caller writes a 0-byte file believing
/// it succeeded. Use `run`/`run_args` when a non-zero exit still has meaningful stdout (`grep`, `diff`).
/// stdout ONLY (see the module doc's residual).
fn stdout_bytes_ret(out: std::process::Output) -> NativeRet {
    if out.status.success() {
        NativeRet::Ok(Box::new(NativeRet::Bytes(out.stdout)))
    } else {
        NativeRet::Err(failure_msg(&out))
    }
}

fn run_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "run_bytes", 1)?;
    let line = h.arg_str(0)?;
    Ok(match spawn_shell(&line) {
        Ok(out) => stdout_bytes_ret(out),
        Err(e) => NativeRet::Err(format!("failed to run command: {e}")),
    })
}

fn run_args_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "run_args_bytes", 2)?;
    let prog = h.arg_str(0)?;
    let args = h.arg_str_list(1)?;
    Ok(
        match std::process::Command::new(&prog).args(&args).output() {
            Ok(out) => stdout_bytes_ret(out),
            Err(e) => NativeRet::Err(format!("failed to run command: {e}")),
        },
    )
}

/// Build a `Result[ProcResult]` from a finished command's captured output. A signal-killed process
/// (no exit code) reports `code = -1`. Both streams are RAW BYTES: the caller decodes explicitly with
/// `.decode()` (strict) or `.decode_lossy()` (display), per the binary-carrier standard.
pub(super) fn proc_result_ret(out: std::process::Output) -> NativeRet {
    let code = out.status.code().unwrap_or(-1) as i64;
    NativeRet::Ok(Box::new(NativeRet::Struct {
        name: "ProcResult".into(),
        fields: vec![
            ("stdout".into(), NativeRet::Bytes(out.stdout)),
            ("stderr".into(), NativeRet::Bytes(out.stderr)),
            ("code".into(), NativeRet::Int(code)),
        ],
    }))
}

/// Run `line` through `sh -c` and capture the full structured result. Non-zero exit is `Ok` (code
/// carried); only a spawn failure is `Err`.
fn do_run(line: &str) -> NativeRet {
    match spawn_shell(line) {
        Ok(out) => proc_result_ret(out),
        Err(e) => NativeRet::Err(format!("failed to run command: {e}")),
    }
}

/// Run `prog` directly with `args` as the argv vector — NO shell, so `args` are passed literally
/// (injection-safe). Non-zero exit is `Ok` (code carried); only a spawn failure is `Err`.
fn do_run_args(prog: &str, args: &[String]) -> NativeRet {
    match std::process::Command::new(prog).args(args).output() {
        Ok(out) => proc_result_ret(out),
        Err(e) => NativeRet::Err(format!("failed to run command: {e}")),
    }
}

fn run(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "run", 1)?;
    let line = h.arg_str(0)?;
    Ok(do_run(&line))
}

fn run_args(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "run_args", 2)?;
    let prog = h.arg_str(0)?;
    let args = h.arg_str_list(1)?;
    Ok(do_run_args(&prog, &args))
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("cmd", cmd, Kind::Blocking),
    ("run", run, Kind::Blocking),
    ("run_args", run_args, Kind::Blocking),
    ("run_bytes", run_bytes, Kind::Blocking),
    ("run_args_bytes", run_args_bytes, Kind::Blocking),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Pull a field out of a `NativeRet::Struct`, asserting the wrapper/struct shape. Returns the
    /// field's `NativeRet`. Panics with a clear message if the shape is wrong.
    fn proc_field<'a>(ret: &'a NativeRet, field: &str) -> &'a NativeRet {
        let NativeRet::Ok(inner) = ret else {
            panic!("expected ?ProcResult, got {ret:?}");
        };
        let NativeRet::Struct { name, fields } = inner.as_ref() else {
            panic!("expected Struct ProcResult, got {inner:?}");
        };
        assert_eq!(name, "ProcResult");
        fields
            .iter()
            .find(|(k, _)| k == field)
            .map(|(_, v)| v)
            .unwrap_or_else(|| panic!("ProcResult has no field {field}"))
    }

    fn as_bytes(ret: &NativeRet) -> &[u8] {
        match ret {
            NativeRet::Bytes(b) => b,
            other => panic!("expected Bytes, got {other:?}"),
        }
    }

    fn as_int(ret: &NativeRet) -> i64 {
        match ret {
            NativeRet::Int(n) => *n,
            other => panic!("expected Int, got {other:?}"),
        }
    }

    #[test]
    fn do_run_captures_both_streams_and_code() {
        // stdout + zero exit.
        let ok = do_run("echo hi");
        assert_eq!(as_bytes(proc_field(&ok, "stdout")), b"hi\n");
        assert_eq!(as_bytes(proc_field(&ok, "stderr")), b"");
        assert_eq!(as_int(proc_field(&ok, "code")), 0);

        // Non-zero exit is Ok WITH the code + stderr, stdout NOT discarded.
        let nz = do_run("echo out; echo err 1>&2; exit 3");
        assert_eq!(as_bytes(proc_field(&nz, "stdout")), b"out\n");
        assert_eq!(as_bytes(proc_field(&nz, "stderr")), b"err\n");
        assert_eq!(as_int(proc_field(&nz, "code")), 3);
    }

    #[test]
    fn do_run_streams_are_byte_exact() {
        // A non-UTF-8 payload survives BOTH streams; it is no longer decoded lossily.
        let p = std::env::temp_dir().join(format!("chz_proc_{}.bin", std::process::id()));
        std::fs::write(&p, b"A\xffB").unwrap();
        let ret = do_run_args("cat", &[p.to_string_lossy().into_owned()]);
        let _ = std::fs::remove_file(&p);
        assert_eq!(as_bytes(proc_field(&ret, "stdout")), b"A\xffB");
    }

    #[test]
    fn do_run_args_no_shell_interpretation() {
        // Injection-safety proof: shell metacharacters are passed LITERALLY, never evaluated.
        let args: Vec<String> = vec!["$(echo PWNED)".into(), ";".into(), "&&".into()];
        let ret = do_run_args("echo", &args);
        let stdout = String::from_utf8_lossy(as_bytes(proc_field(&ret, "stdout"))).into_owned();
        assert!(stdout.contains("$(echo PWNED)"), "got: {stdout:?}");
        assert!(stdout.contains(';'), "got: {stdout:?}");
        assert!(!stdout.contains("PWNED\n") || stdout.contains("$(echo PWNED)"));
        // The literal substring must NOT have been substituted to its command output.
        assert!(
            !stdout.replace("$(echo PWNED)", "").contains("PWNED"),
            "shell substitution leaked: {stdout:?}"
        );
        assert_eq!(as_int(proc_field(&ret, "code")), 0);
    }

    #[test]
    fn do_run_args_exit_code_nonzero_is_ok() {
        // `false` exits non-zero — a normal Ok result carrying the code, not an Err.
        let ret = do_run_args("sh", &["-c".into(), "exit 7".into()]);
        assert_eq!(as_int(proc_field(&ret, "code")), 7);
    }

    #[test]
    fn do_run_args_spawn_failure_is_err() {
        let ret = do_run_args("definitely-no-such-prog-xyz", &[]);
        assert!(matches!(ret, NativeRet::Err(_)), "got: {ret:?}");
    }
}
