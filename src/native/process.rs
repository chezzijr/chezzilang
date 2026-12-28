//! `std.process` — run a shell command and capture its output (M8). The parts of a live `Child` (S2),
//! which is Chezzi code over the `Fd`s of `std._fd`, are here too: the spawn and the wait.
//!
//! `cmd(line)` runs `line` through `sh -c`, so a full command line works (pipes, redirects,
//! arguments). The result mirrors how you read a command at a terminal: exit status 0 yields
//! `Ok(stdout)` as text, any other status (or a spawn failure) yields `Err(stderr)` — note that on
//! failure stdout is discarded (only stderr is surfaced). `cmd` decodes stdout strictly: non-UTF-8
//! is `Err` naming `run`, never a mangled string. This hits the real process table directly (like
//! `std.io.read_file` hits the real filesystem). A child inherits the real environment with the
//! `os.setenv` changes of the injected `HostConfig` on top.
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
//! S2 — CONTROL. `run`/`run_args` add the public controls `stdin: bytes = b""`, `env: Map[str, str]
//! = {}`, `cwd: PathLike = ""`, `timeout_ms: int = 0` and `extra_env: Map[str, str] = {}` —
//! SENTINEL defaults, not `T?` (a `T?` argument must be spelled `?x`). The wrappers in
//! `std/process.chz` normalize `PathLike` to raw bytes, so these native seams (`_run`/`_run_args`)
//! take `bytes` with the same sentinel, and the empty value means "unset". `stdin` writes the bytes
//! then closes the pipe, so the child reads EOF; that matches `Command::output`'s existing
//! behaviour (it never inherits the parent's terminal). `env` is the WHOLE child environment, not a
//! patch; [`ChildOpts`] owns how it, `extra_env` and the `os.setenv` changes combine.
//! `timeout_ms` kills the child and returns `Err("timeout")` without waiting for a surviving
//! grandchild to close the drained pipes.

use super::socket_fd::StreamFd;
use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};
use std::io::{PipeReader, PipeWriter, Read, Write};
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// A `sh -c` command (the shell form: `cmd`/`run`/`run_bytes`).
fn shell_command(line: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(line);
    cmd
}

/// The settings a child process starts with: its environment and its working directory.
#[derive(Default)]
pub(super) struct ChildOpts {
    /// What `std.os.setenv`/`unsetenv` changed ([`super::EnvChanges`]).
    pub changes: Vec<(String, Option<String>)>,
    /// The whole environment. Empty: the inherited one with `changes` on top.
    pub env: Vec<(String, String)>,
    /// Variables added last.
    pub extra_env: Vec<(String, String)>,
    /// The working directory as raw bytes. Empty: the parent's.
    pub cwd: Vec<u8>,
}

impl ChildOpts {
    /// The settings of a call that has no controls of its own.
    fn inherited(h: &dyn Host) -> ChildOpts {
        ChildOpts {
            changes: h.os_env_changes(),
            ..Default::default()
        }
    }

    /// Put the settings on `cmd`. This is the one owner of a child's environment. The error names a
    /// variable that no environment can hold: the OS would read `A=B` with value `v` as `A`, `B=v`.
    fn apply(&self, cmd: &mut Command) -> Result<(), String> {
        let set = |cmd: &mut Command, k: &str, v: &str| {
            if k.is_empty() || k.contains(['=', '\0']) {
                return Err(format!("invalid environment variable name {k:?}"));
            }
            if v.contains('\0') {
                return Err(format!(
                    "the value of environment variable {k:?} contains a NUL character"
                ));
            }
            cmd.env(k, v);
            Ok(())
        };
        if self.env.is_empty() {
            for (k, v) in &self.changes {
                match v {
                    Some(v) => set(cmd, k, v)?,
                    None => {
                        cmd.env_remove(k);
                    }
                }
            }
        } else {
            cmd.env_clear();
        }
        for (k, v) in self.env.iter().chain(&self.extra_env) {
            set(cmd, k, v)?;
        }
        if !self.cwd.is_empty() {
            cmd.current_dir(crate::native::fs::bytes_path(&self.cwd));
        }
        Ok(())
    }
}

/// The `!e` of a child that did not start.
fn not_started(e: impl std::fmt::Display) -> NativeRet {
    NativeRet::Err(format!("failed to run command: {e}"))
}

/// Run a command that has no controls to its end, and capture its output.
fn output(h: &dyn Host, mut cmd: Command) -> Result<std::process::Output, NativeRet> {
    ChildOpts::inherited(h)
        .apply(&mut cmd)
        .map_err(not_started)?;
    cmd.output().map_err(not_started)
}

fn cmd(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "cmd", 1)?;
    let line = h.arg_str(0)?;
    match output(h, shell_command(&line)) {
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
        Err(e) => Ok(e),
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
    Ok(output(h, shell_command(&line)).map_or_else(|e| e, stdout_bytes_ret))
}

fn run_args_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "run_args_bytes", 2)?;
    let prog = h.arg_str(0)?;
    let args = h.arg_str_list(1)?;
    let mut cmd = Command::new(&prog);
    cmd.args(&args);
    Ok(output(h, cmd).map_or_else(|e| e, stdout_bytes_ret))
}

/// Build a `Result[ProcResult]` from a finished command's captured output. A signal-killed process
/// (no exit code) reports `code = -1`. Both streams are RAW BYTES: the caller decodes explicitly with
/// `.decode()` (strict) or `.decode_lossy()` (display), per the binary-carrier standard.
pub(super) fn proc_result_ret(out: std::process::Output) -> NativeRet {
    proc_result_parts(out.stdout, out.stderr, out.status)
}

/// The exit code a program sees: -1 when a signal ended the child.
pub(super) fn exit_code(status: ExitStatus) -> i64 {
    status.code().unwrap_or(-1) as i64
}

/// The one `ProcResult` builder from captured streams and an exit status.
fn proc_result_parts(stdout: Vec<u8>, stderr: Vec<u8>, status: ExitStatus) -> NativeRet {
    let code = exit_code(status);
    NativeRet::Ok(Box::new(NativeRet::Struct {
        name: "ProcResult".into(),
        fields: vec![
            ("stdout".into(), NativeRet::Bytes(stdout)),
            ("stderr".into(), NativeRet::Bytes(stderr)),
            ("code".into(), NativeRet::Int(code)),
        ],
    }))
}

/// The timeout on `run`/`wait_child`: `None` waits forever; `Some(ms)` gives the child `ms`
/// milliseconds and kills it at the deadline (a non-positive budget expires at once).
fn timeout_deadline(timeout_ms: Option<i64>) -> Option<Instant> {
    timeout_ms.map(|ms| Instant::now() + Duration::from_millis(ms.max(0) as u64))
}

/// Wait for a spawned child, with an optional deadline. `Ok(None)` means the deadline expired and
/// the child was killed + reaped. The caller owns the pipes, so a blocked writer cannot deadlock
/// this wait.
fn wait_child(mut child: Child, timeout_ms: Option<i64>) -> std::io::Result<Option<ExitStatus>> {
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

/// A live `Child` of `std._fd`. Its end is no fd that a task could park on (`pidfd_open` is Linux
/// only), so a thread waits for it and then closes a pipe: `ended` hangs up.
#[derive(Debug)]
pub struct LiveChild {
    child: Mutex<Child>,
    ended: PipeReader,
    /// The other end of `ended`, until the child has ended, and is the thread started?
    notice: Mutex<(Option<PipeWriter>, bool)>,
}

impl LiveChild {
    /// `end`: a new pipe. The caller makes it before the child, so a full fd table starts none.
    fn new(child: Child, end: (PipeReader, PipeWriter)) -> LiveChild {
        LiveChild {
            child: Mutex::new(child),
            ended: end.0,
            notice: Mutex::new((Some(end.1), false)),
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The fd that is ready to read once the child has ended, when [`Self::poll_end`] said `WouldBlock`.
    pub(super) fn end_fd(&self) -> RawFd {
        self.ended.as_raw_fd()
    }

    /// The status of an ended child, which this reaps, or a `WouldBlock` error. The first such answer
    /// starts the thread.
    pub(super) fn poll_end(self: &Arc<Self>) -> std::io::Result<ExitStatus> {
        let mut child = self.lock();
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        let pid = child.id();
        let mut notice = self.notice.lock().unwrap_or_else(|e| e.into_inner());
        if !notice.1 {
            let me = Arc::clone(self);
            std::thread::Builder::new()
                .name("chezzi-child".into())
                .stack_size(64 * 1024)
                .spawn(move || {
                    // An error too ends the wait: the next `try_wait` of a task gives it.
                    let _ = wait_ended(pid);
                    me.notice.lock().unwrap_or_else(|e| e.into_inner()).0 = None;
                })
                // The OS error is `EAGAIN`, which must not read as "not ready".
                .map_err(|e| std::io::Error::other(format!("cannot start a thread: {e}")))?;
            notice.1 = true;
        }
        Err(std::io::ErrorKind::WouldBlock.into())
    }
}

/// Wait until the child `pid` has ended, and leave it to be reaped (Go's `blockUntilWaitable`): its
/// pid stays its own until a caller that holds the lock reaps it.
fn wait_ended(pid: u32) -> std::io::Result<()> {
    loop {
        // SAFETY: all-zero is a valid `siginfo_t`, and the call writes to nothing else.
        let rc = unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            libc::waitid(
                libc::P_PID,
                pid as libc::id_t,
                &mut info,
                libc::WEXITED | libc::WNOWAIT,
            )
        };
        if rc == 0 {
            return Ok(());
        }
        let e = std::io::Error::last_os_error();
        match e.raw_os_error() {
            Some(libc::EINTR) => {}
            // Another waiter reaped it, and the `Child` keeps the status.
            Some(libc::ECHILD) => return Ok(()),
            _ => return Err(e),
        }
    }
}

/// Run a command with the full S2 controls and capture both streams. The fast path (`stdin` and
/// `timeout_ms` absent) is `Command::output` — the historical behaviour, byte for byte.
pub(super) fn run_controlled(
    mut cmd: Command,
    stdin: Option<Vec<u8>>,
    opts: &ChildOpts,
    timeout_ms: Option<i64>,
) -> NativeRet {
    if let Err(e) = opts.apply(&mut cmd) {
        return not_started(e);
    }
    if stdin.is_none() && timeout_ms.is_none() {
        return match cmd.output() {
            Ok(out) => proc_result_ret(out),
            Err(e) => not_started(e),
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
        Err(e) => return not_started(e),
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
    let status = wait_child(child, timeout_ms);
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

/// `std.process._run(command, stdin, env, extra_env, cwd, timeout_ms)` — the byte seam behind `run`.
/// The sentinel controls (`b""`, an empty map, `b""`, `0`) mean "unset".
fn run(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_run", 6)?;
    let line = h.arg_str(0)?;
    let stdin = nonempty(h.arg_bytes(1)?);
    let opts = child_opts(h, 2)?;
    let ms = h.arg_int(5)?;
    let timeout = (ms > 0).then_some(ms);
    Ok(run_controlled(shell_command(&line), stdin, &opts, timeout))
}

/// `std.process._run_args(command, args, stdin, env, extra_env, cwd, timeout_ms)` — the byte seam
/// behind `run_args`.
fn run_args(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_run_args", 7)?;
    let prog = h.arg_str(0)?;
    let args = h.arg_str_list(1)?;
    let stdin = nonempty(h.arg_bytes(2)?);
    let opts = child_opts(h, 3)?;
    let ms = h.arg_int(6)?;
    let timeout = (ms > 0).then_some(ms);
    let mut cmd = Command::new(&prog);
    cmd.args(&args);
    Ok(run_controlled(cmd, stdin, &opts, timeout))
}

/// `std.process._call(command, args, env, extra_env, cwd)` — run a child on the program's own
/// stdin, stdout and stderr, and return its exit code. Ctrl-C goes to the child
/// ([`super::signal::follow_child`]).
fn call(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_call", 5)?;
    let prog = h.arg_str(0)?;
    let args = h.arg_str_list(1)?;
    let opts = child_opts(h, 2)?;
    let mut cmd = Command::new(&prog);
    cmd.args(&args);
    if let Err(e) = opts.apply(&mut cmd) {
        return Ok(not_started(e));
    }
    h.drain_output();
    let status = cmd
        .spawn()
        .and_then(|mut child| super::signal::follow_child(&mut child, || h.drain_output()));
    Ok(match status {
        Ok(status) => NativeRet::Ok(Box::new(NativeRet::Int(exit_code(status)))),
        Err(e) => not_started(e),
    })
}

/// `std._fd.process_spawn(command, args, env, extra_env, cwd)`: the child, and our ends of its stdin,
/// stdout and stderr.
pub(super) fn spawn_piped(
    h: &mut dyn Host,
) -> Result<Result<(LiveChild, [StreamFd; 3]), NativeRet>, HostError> {
    let mut cmd = Command::new(h.arg_str(0)?);
    cmd.args(h.arg_str_list(1)?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Err(e) = child_opts(h, 2)?.apply(&mut cmd) {
        return Ok(Err(not_started(e)));
    }
    let started = std::io::pipe().and_then(|end| {
        let mut child = cmd.spawn()?;
        let pipes = [
            StreamFd::pipe(child.stdin.take().expect("a piped stdin"))?,
            StreamFd::pipe(child.stdout.take().expect("a piped stdout"))?,
            StreamFd::pipe(child.stderr.take().expect("a piped stderr"))?,
        ];
        Ok((LiveChild::new(child, end), pipes))
    });
    Ok(started.map_err(not_started))
}

/// The arguments `env`, `extra_env`, `cwd` of a seam, from index `at`, with the program's changes.
fn child_opts(h: &mut dyn Host, at: usize) -> Result<ChildOpts, HostError> {
    Ok(ChildOpts {
        env: h.arg_str_map(at)?,
        extra_env: h.arg_str_map(at + 1)?,
        cwd: h.arg_bytes(at + 2)?,
        ..ChildOpts::inherited(h)
    })
}

/// The sentinel `b""` means "no bytes".
fn nonempty(b: Vec<u8>) -> Option<Vec<u8>> {
    (!b.is_empty()).then_some(b)
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("cmd", cmd, Kind::Blocking),
    ("_run", run, Kind::Blocking),
    ("_run_args", run_args, Kind::Blocking),
    ("_call", call, Kind::Blocking),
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
        let ok = run_controlled(shell_command("echo hi"), None, &ChildOpts::default(), None);
        assert_eq!(as_bytes(proc_field(&ok, "stdout")), b"hi\n");
        assert_eq!(as_bytes(proc_field(&ok, "stderr")), b"");
        assert_eq!(as_int(proc_field(&ok, "code")), 0);

        // Non-zero exit is Ok WITH the code + stderr, stdout NOT discarded.
        let nz = run_controlled(
            shell_command("echo out; echo err 1>&2; exit 3"),
            None,
            &ChildOpts::default(),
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
        let ret = run_controlled(cmd, None, &ChildOpts::default(), None);
        let _ = std::fs::remove_file(&p);
        assert_eq!(as_bytes(proc_field(&ret, "stdout")), b"A\xffB");
    }

    #[test]
    fn do_run_args_no_shell_interpretation() {
        // Injection-safety proof: shell metacharacters are passed LITERALLY, never evaluated.
        let args: Vec<String> = vec!["$(echo PWNED)".into(), ";".into(), "&&".into()];
        let mut cmd = Command::new("echo");
        cmd.args(&args);
        let ret = run_controlled(cmd, None, &ChildOpts::default(), None);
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
        let ret = run_controlled(cmd, None, &ChildOpts::default(), None);
        assert_eq!(as_int(proc_field(&ret, "code")), 7);
    }

    #[test]
    fn do_run_args_spawn_failure_is_err() {
        let ret = run_controlled(
            Command::new("definitely-no-such-prog-xyz"),
            None,
            &ChildOpts::default(),
            None,
        );
        assert!(matches!(ret, NativeRet::Err(_)), "got: {ret:?}");
    }

    #[test]
    fn stdin_is_written_then_closed() {
        let ret = run_controlled(
            shell_command("cat"),
            Some(b"hi\n".to_vec()),
            &ChildOpts::default(),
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
            &ChildOpts {
                env,
                ..Default::default()
            },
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
            &ChildOpts {
                env: vec![("CHZ_A".into(), "1".into())],
                ..Default::default()
            },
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
            &ChildOpts {
                cwd: crate::native::fs::path_bytes(&dir),
                ..Default::default()
            },
            None,
        );
        let got = String::from_utf8_lossy(as_bytes(proc_field(&ret, "stdout"))).into_owned();
        assert_eq!(got.trim_end(), dir.to_string_lossy());
    }

    #[test]
    fn timeout_kills_and_reports() {
        // `sleep 5` outlives the 50 ms budget, so reaching `Err("timeout")` proves the deadline
        // fired and the child was killed + reaped (a child that exited in budget yields `Ok`).
        let ret = run_controlled(
            shell_command("sleep 5"),
            None,
            &ChildOpts::default(),
            Some(50),
        );
        assert!(
            matches!(&ret, NativeRet::Err(e) if e == "timeout"),
            "got: {ret:?}"
        );
    }
}
