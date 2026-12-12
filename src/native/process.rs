//! `std.process` — run a shell command and capture its output (M8), and a live `Child` handle (S2).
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
//!
//! S2 — CONTROL. `run`/`run_args` add the public controls `stdin: bytes = b""`,
//! `env: Map[str, str] = {}`, `cwd: PathLike = ""` and `timeout_ms: int = 0` — SENTINEL defaults,
//! not `T?` (a `T?` argument must be spelled `?x`). The wrappers in `std/process.chz` normalize
//! `PathLike` to raw bytes, so these native seams (`_run`/`_run_args`) take `bytes` with the same
//! sentinel, and the empty value becomes the internal `Option` ("unset"). `stdin` writes the bytes
//! then closes the pipe, so the child reads EOF; that matches `Command::output`'s existing behaviour
//! (it never inherits the parent's terminal). `env` is the WHOLE child environment, not a patch.
//! `timeout_ms` kills the child and returns `Err("timeout")` without waiting for a surviving
//! grandchild to close the drained pipes. `_spawn` is engine-intercepted: it allocates an
//! `Obj::Child` handle over an `Arc`'d core and returns it from `Vm::process_spawn`.
//! The `Child` methods are dispatched by `vm/child.rs`; pipe reads ride the `HostFd` wait (a pipe
//! can wait without end), exactly like `Reader` on a FIFO.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};
use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

/// A `sh -c` command (the shell form: `cmd`/`run`/`run_bytes`).
fn shell_command(line: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(line);
    cmd
}

fn spawn_shell(line: &str) -> std::io::Result<std::process::Output> {
    shell_command(line).output()
}

/// Apply the optional child settings shared by `run`, `run_args` and `spawn`.
pub fn apply_child_opts(cmd: &mut Command, env: Option<&[(String, String)]>, cwd: Option<&[u8]>) {
    if let Some(pairs) = env {
        cmd.env_clear();
        for (k, v) in pairs {
            cmd.env(k, v);
        }
    }
    if let Some(raw) = cwd {
        cmd.current_dir(crate::native::fs::bytes_path(raw));
    }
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
    proc_result_parts(out.stdout, out.stderr, out.status)
}

/// The one `ProcResult` builder from captured streams and an exit status.
pub fn proc_result_parts(stdout: Vec<u8>, stderr: Vec<u8>, status: ExitStatus) -> NativeRet {
    let code = status.code().unwrap_or(-1) as i64;
    NativeRet::Ok(Box::new(NativeRet::Struct {
        name: "ProcResult".into(),
        fields: vec![
            ("stdout".into(), NativeRet::Bytes(stdout)),
            ("stderr".into(), NativeRet::Bytes(stderr)),
            ("code".into(), NativeRet::Int(code)),
        ],
    }))
}

/// The timeout on `run`/`Child.wait`: `None` waits forever; `Some(ms)` gives the child `ms`
/// milliseconds and kills it at the deadline (a non-positive budget expires at once).
fn timeout_deadline(timeout_ms: Option<i64>) -> Option<Instant> {
    timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms.max(0) as u64))
}

/// Wait for a spawned child, with an optional deadline. `Ok(None)` means the deadline expired and
/// the child was killed + reaped. The caller owns the pipes, so a blocked writer cannot deadlock
/// this wait.
pub fn wait_child(
    child: &mut Child,
    timeout_ms: Option<i64>,
) -> std::io::Result<Option<ExitStatus>> {
    let Some(deadline) = timeout_deadline(timeout_ms) else {
        return child.wait().map(Some);
    };
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            // Reap the killed child so no zombie is left (ignore the status).
            let _ = child.wait();
            return Ok(None);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Run a command with the full S2 controls and capture both streams. The fast path (`stdin` and
/// `timeout_ms` absent) is `Command::output` — the historical behaviour, byte for byte.
pub(super) fn run_controlled(
    mut cmd: Command,
    stdin: Option<Vec<u8>>,
    env: Option<Vec<(String, String)>>,
    cwd: Option<Vec<u8>>,
    timeout_ms: Option<i64>,
) -> NativeRet {
    apply_child_opts(&mut cmd, env.as_deref(), cwd.as_deref());
    if stdin.is_none() && timeout_ms.is_none() {
        return match cmd.output() {
            Ok(out) => proc_result_ret(out),
            Err(e) => NativeRet::Err(format!("failed to run command: {e}")),
        };
    }
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => return NativeRet::Err(format!("failed to run command: {e}")),
    };
    // Feed stdin from a thread: writing a large buffer inline would deadlock a child that fills a
    // stdout pipe before it reads its input. The thread ends at EOF on a child that never reads.
    let writer = stdin.map(|data| {
        let mut pipe = child.stdin.take();
        std::thread::spawn(move || {
            if let Some(p) = pipe.as_mut() {
                let _ = p.write_all(&data);
            }
            // Dropping the pipe closes stdin, so the child sees EOF.
        })
    });
    // Drain both output pipes while the child runs, so a chatty child never blocks on a full pipe.
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = wait_child(&mut child, timeout_ms);
    // A timed-out call returns now, without joining the drain threads: a surviving GRANDCHILD can
    // hold the inherited pipes open for minutes (`sh -c 'sleep 3; true'` is killed at the deadline,
    // but its `sleep` child is not), and a bounded call must not wait for that. The threads end at
    // EOF on their own; dropping a `JoinHandle` detaches it.
    if matches!(status, Ok(None)) {
        drop(stdout);
        drop(stderr);
        drop(writer);
        return NativeRet::Err("timeout".into());
    }
    let stdout = stdout
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    let stderr = stderr
        .map(|h| h.join().unwrap_or_default())
        .unwrap_or_default();
    if let Some(w) = writer {
        let _ = w.join();
    }
    match status {
        Ok(Some(status)) => proc_result_parts(stdout, stderr, status),
        // `Ok(None)` returned above.
        Ok(None) => NativeRet::Err("timeout".into()),
        Err(e) => NativeRet::Err(format!("failed to wait for command: {e}")),
    }
}

/// Read one pipe to EOF on its own thread. `None` (no pipe) gives an empty join handle.
fn drain(pipe: Option<impl Read + Send + 'static>) -> Option<std::thread::JoinHandle<Vec<u8>>> {
    pipe.map(|mut p| {
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = p.read_to_end(&mut out);
            out
        })
    })
}

/// `std.process._run(command, stdin, env, cwd, timeout_ms)` — the byte seam behind `run`.
/// The sentinel controls (`b""`, an empty map, `b""`, `0`) mean "unset".
fn run(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_run", 5)?;
    let line = h.arg_str(0)?;
    let stdin = nonempty(h.arg_bytes(1)?);
    let env = nonempty_pairs(h.arg_str_map(2)?);
    let cwd = nonempty(h.arg_bytes(3)?);
    let ms = h.arg_int(4)?;
    let timeout = (ms > 0).then_some(ms);
    Ok(run_controlled(
        shell_command(&line),
        stdin,
        env,
        cwd,
        timeout,
    ))
}

/// `std.process._run_args(command, args, stdin, env, cwd, timeout_ms)` — the byte seam behind
/// `run_args`.
fn run_args(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_run_args", 6)?;
    let prog = h.arg_str(0)?;
    let args = h.arg_str_list(1)?;
    let stdin = nonempty(h.arg_bytes(2)?);
    let env = nonempty_pairs(h.arg_str_map(3)?);
    let cwd = nonempty(h.arg_bytes(4)?);
    let ms = h.arg_int(5)?;
    let timeout = (ms > 0).then_some(ms);
    let mut cmd = Command::new(&prog);
    cmd.args(&args);
    Ok(run_controlled(cmd, stdin, env, cwd, timeout))
}

/// The sentinel `b""` means "no bytes".
fn nonempty(b: Vec<u8>) -> Option<Vec<u8>> {
    (!b.is_empty()).then_some(b)
}

/// The sentinel empty map means "keep the inherited environment".
fn nonempty_pairs(pairs: Vec<(String, String)>) -> Option<Vec<(String, String)>> {
    (!pairs.is_empty()).then_some(pairs)
}

/// S2 — placeholder for the engine-intercepted `_spawn`: `Vm::process_spawn` allocates the `Child`
/// handle, so this body must never run.
fn intercepted(_h: &mut dyn Host) -> Result<NativeRet, HostError> {
    Err(HostError {
        message:
            "std.process._spawn is handled by the engine and must not run as an off-heap native"
                .into(),
    })
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("cmd", cmd, Kind::Blocking),
    ("_run", run, Kind::Blocking),
    ("_run_args", run_args, Kind::Blocking),
    ("run_bytes", run_bytes, Kind::Blocking),
    ("run_args_bytes", run_args_bytes, Kind::Blocking),
    (
        "_spawn",
        intercepted,
        Kind::InterceptProcess(crate::native::ProcessOp::Spawn),
    ),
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
        let ok = run_controlled(shell_command("echo hi"), None, None, None, None);
        assert_eq!(as_bytes(proc_field(&ok, "stdout")), b"hi\n");
        assert_eq!(as_bytes(proc_field(&ok, "stderr")), b"");
        assert_eq!(as_int(proc_field(&ok, "code")), 0);

        // Non-zero exit is Ok WITH the code + stderr, stdout NOT discarded.
        let nz = run_controlled(
            shell_command("echo out; echo err 1>&2; exit 3"),
            None,
            None,
            None,
            None,
        );
        assert_eq!(as_bytes(proc_field(&nz, "stdout")), b"out\n");
        assert_eq!(as_bytes(proc_field(&nz, "stderr")), b"err\n");
        assert_eq!(as_int(proc_field(&nz, "code")), 3);
    }

    #[test]
    fn do_run_streams_are_byte_exact() {
        // A non-UTF-8 payload survives BOTH streams; it is no longer decoded lossily.
        let p = std::env::temp_dir().join(format!("chz_proc_{}.bin", std::process::id()));
        std::fs::write(&p, b"A\xffB").unwrap();
        let mut cmd = Command::new("cat");
        cmd.arg(&p);
        let ret = run_controlled(cmd, None, None, None, None);
        let _ = std::fs::remove_file(&p);
        assert_eq!(as_bytes(proc_field(&ret, "stdout")), b"A\xffB");
    }

    #[test]
    fn do_run_args_no_shell_interpretation() {
        // Injection-safety proof: shell metacharacters are passed LITERALLY, never evaluated.
        let args: Vec<String> = vec!["$(echo PWNED)".into(), ";".into(), "&&".into()];
        let mut cmd = Command::new("echo");
        cmd.args(&args);
        let ret = run_controlled(cmd, None, None, None, None);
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
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "exit 7"]);
        let ret = run_controlled(cmd, None, None, None, None);
        assert_eq!(as_int(proc_field(&ret, "code")), 7);
    }

    #[test]
    fn do_run_args_spawn_failure_is_err() {
        let ret = run_controlled(
            Command::new("definitely-no-such-prog-xyz"),
            None,
            None,
            None,
            None,
        );
        assert!(matches!(ret, NativeRet::Err(_)), "got: {ret:?}");
    }

    #[test]
    fn stdin_is_written_then_closed() {
        let ret = run_controlled(
            shell_command("cat"),
            Some(b"hi\n".to_vec()),
            None,
            None,
            None,
        );
        assert_eq!(as_bytes(proc_field(&ret, "stdout")), b"hi\n");
        assert_eq!(as_int(proc_field(&ret, "code")), 0);
    }

    #[test]
    fn env_is_the_whole_child_environment() {
        // Both supplied vars reach the child...
        let env = vec![("CHZ_A".into(), "1".into()), ("CHZ_B".into(), "2".into())];
        let ret = run_controlled(
            shell_command("printf %s \"$CHZ_A$CHZ_B\""),
            None,
            Some(env),
            None,
            None,
        );
        assert_eq!(as_bytes(proc_field(&ret, "stdout")), b"12");
        // ...and a parent var is NOT inherited (env_clear). `HOME` avoids the shell's default PATH.
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let ret = run_controlled(
            shell_command("printf %s \"${HOME-unset}\""),
            None,
            Some(vec![("CHZ_A".into(), "1".into())]),
            None,
            None,
        );
        let got = String::from_utf8_lossy(as_bytes(proc_field(&ret, "stdout"))).into_owned();
        assert_eq!(
            got, "unset",
            "parent HOME leaked: {got:?} (parent HOME={home:?})"
        );
    }

    #[test]
    fn cwd_is_the_child_working_directory() {
        let dir = std::env::temp_dir();
        let ret = run_controlled(
            shell_command("pwd"),
            None,
            None,
            Some(crate::native::fs::path_bytes(&dir)),
            None,
        );
        let got = String::from_utf8_lossy(as_bytes(proc_field(&ret, "stdout"))).into_owned();
        assert_eq!(got.trim_end(), dir.to_string_lossy());
    }

    #[test]
    fn timeout_kills_and_reports() {
        // `sleep 5` outlives the 50 ms budget, so reaching `Err("timeout")` proves the deadline
        // fired and the child was killed + reaped (a child that exited in budget yields `Ok`).
        let ret = run_controlled(shell_command("sleep 5"), None, None, None, Some(50));
        assert!(
            matches!(&ret, NativeRet::Err(e) if e == "timeout"),
            "got: {ret:?}"
        );
    }
}
