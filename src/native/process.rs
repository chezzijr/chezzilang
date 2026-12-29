//! The native half of `std.process`: the start of a child and the wait for its end, for the `Fd`s of
//! `std._fd`. The functions of the module are Chezzi code (`std/process.chz`).
//!
//! A child starts with the real environment and the `os.setenv` changes of the injected `HostConfig`
//! on top. [`ChildOpts`] owns how those, `env` and `extra_env` combine.

use super::signal::Followed;
use super::socket_fd::StreamFd;
use super::{Host, HostError, NativeRet};
use std::io::{PipeReader, PipeWriter};
use std::os::fd::{AsRawFd, RawFd};
use std::process::{Child, Command, ExitStatus, Stdio};
#[cfg(target_os = "linux")]
use std::sync::OnceLock;
use std::sync::{Arc, Mutex, MutexGuard};

/// The settings a child process starts with: its environment and its working directory.
struct ChildOpts {
    /// What `std.os.setenv`/`unsetenv` changed ([`super::EnvChanges`]).
    changes: Vec<(String, Option<String>)>,
    /// The whole environment. Empty: the inherited one with `changes` on top.
    env: Vec<(String, String)>,
    /// Variables added last.
    extra_env: Vec<(String, String)>,
    /// The working directory as raw bytes. Empty: the parent's.
    cwd: Vec<u8>,
}

impl ChildOpts {
    /// The arguments `env`, `extra_env`, `cwd` of a spawn, with the program's changes.
    fn from_args(h: &mut dyn Host) -> Result<ChildOpts, HostError> {
        Ok(ChildOpts {
            changes: h.os_env_changes(),
            env: h.arg_str_map(2)?,
            extra_env: h.arg_str_map(3)?,
            cwd: h.arg_bytes(4)?,
        })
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

/// The exit code a program sees: -1 when a signal ended the child.
pub(super) fn exit_code(status: ExitStatus) -> i64 {
    status.code().unwrap_or(-1) as i64
}

/// A live `Child` of `std._fd`. Its end is no fd that a task could park on (`pidfd_open` is Linux
/// only), so a thread waits for it and then closes a pipe: `ended` hangs up.
#[derive(Debug)]
pub struct LiveChild {
    child: Mutex<Child>,
    ended: PipeReader,
    /// The other end of `ended`, until the child has ended, and is the thread started?
    notice: Mutex<(Option<PipeWriter>, bool)>,
    /// The Ctrl-C rule of a child on the program's terminal, until its end is seen.
    followed: Mutex<Option<Followed>>,
}

impl LiveChild {
    /// `end`: a new pipe. The caller makes it before the child, so a full fd table starts none.
    fn new(child: Child, end: (PipeReader, PipeWriter), followed: Option<Followed>) -> LiveChild {
        LiveChild {
            child: Mutex::new(child),
            ended: end.0,
            notice: Mutex::new((Some(end.1), false)),
            followed: Mutex::new(followed),
        }
    }

    pub(super) fn lock(&self) -> MutexGuard<'_, Child> {
        self.child.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The fd that is ready to read once the child has ended, when [`Self::poll_end`] said `WouldBlock`.
    pub(super) fn end_fd(&self) -> RawFd {
        self.ended.as_raw_fd()
    }

    /// [`Self::poll_end`] for the program: the end of a child on its terminal ends the Ctrl-C rule.
    pub(super) fn follow_end(self: &Arc<Self>, h: &mut dyn Host) -> std::io::Result<ExitStatus> {
        let status = self.poll_end()?;
        let followed = super::fd::locked(&self.followed).take();
        if let Some(followed) = followed {
            followed.end(status, || h.drain_output());
        }
        Ok(status)
    }

    /// The status of an ended child, which this reaps, or a `WouldBlock` error. The first such answer
    /// starts the thread.
    fn poll_end(self: &Arc<Self>) -> std::io::Result<ExitStatus> {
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

impl Drop for LiveChild {
    /// Reap a child that has ended and that nobody waits for any more. The thread of [`Self::poll_end`]
    /// is a holder until the end.
    fn drop(&mut self) {
        let _ = self.lock().try_wait();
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

/// The limits on open files that the program was started with, and those that [`raise_open_files`] set.
#[cfg(target_os = "linux")]
static OPEN_FILES: OnceLock<(libc::rlimit, libc::rlimit)> = OnceLock::new();

#[cfg(target_os = "linux")]
fn open_files() -> Option<libc::rlimit> {
    let mut lim = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: `lim` is a valid `rlimit`.
    (unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } == 0).then_some(lim)
}

/// Raise the soft limit on open files to the hard one, at the start of a program as Go does
/// (`os/rlimit.go`). The usual 1024 is there for programs that use `select`, and a few hundred requests
/// or children at once reach it. A later raise would miss calls that wait in the kernel while the fd
/// table grows: they keep the limit they began with. A limit that cannot be raised stays. Only where
/// [`start`] can give a child the old limit back (`prlimit`).
pub fn raise_open_files() {
    #[cfg(target_os = "linux")]
    if let Some(old) = open_files().filter(|l| l.rlim_cur < l.rlim_max) {
        let new = libc::rlimit {
            rlim_cur: old.rlim_max,
            ..old
        };
        // SAFETY: `new` is a valid `rlimit`.
        if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &new) } == 0 {
            let _ = OPEN_FILES.set((old, new));
        }
    }
}

/// Undo [`raise_open_files`] in the child of a `chezzi` that starts another one, between `fork` and
/// `exec` (`Command::pre_exec`): that one raises the limit itself and has to see the old one.
pub fn restore_open_files() {
    #[cfg(target_os = "linux")]
    if let Some((old, _)) = OPEN_FILES.get() {
        // SAFETY: `old` is a valid `rlimit`; `setrlimit` is one system call and allocates nothing.
        unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, old) };
    }
}

/// Start `cmd`, and give the child the limit on open files that the program was started with. A limit
/// that the program changed since (through C) goes to the child as it is.
///
/// The child has the raised limit for the moment until `prlimit`. `Command::pre_exec` has no such moment, but
/// it makes `Command` use a plain `fork`: 1 ms more for a small program and 10 ms with 600 MB of memory.
fn start(cmd: &mut Command) -> std::io::Result<Child> {
    let child = cmd.spawn()?;
    #[cfg(target_os = "linux")]
    if let Some((old, new)) = OPEN_FILES.get()
        && open_files().is_some_and(|l| l.rlim_cur == new.rlim_cur && l.rlim_max == new.rlim_max)
    {
        // A setuid child refuses it and keeps the raised limit. It runs already, so that is no error.
        // SAFETY: `old` is a valid `rlimit`, and the child is not reaped, so the pid is its own.
        unsafe {
            libc::prlimit(
                child.id() as i32,
                libc::RLIMIT_NOFILE,
                old,
                std::ptr::null_mut(),
            )
        };
    }
    Ok(child)
}

/// The command of a spawn whose arguments start `command, args, env, extra_env, cwd`.
fn command(h: &mut dyn Host) -> Result<Result<Command, NativeRet>, HostError> {
    let mut cmd = Command::new(h.arg_str(0)?);
    cmd.args(h.arg_str_list(1)?);
    let applied = ChildOpts::from_args(h)?.apply(&mut cmd);
    Ok(applied.map(|()| cmd).map_err(not_started))
}

/// Our ends of a child's stdin, stdout and stderr.
type Pipes = [Option<StreamFd>; 3];

/// `std._fd.process_spawn(command, args, env, extra_env, cwd, stdin)`: the child, and our ends of its
/// stdin, stdout and stderr. Without `stdin` the child reads `/dev/null`, and there is no end of it.
pub(super) fn spawn_piped(
    h: &mut dyn Host,
) -> Result<Result<(LiveChild, Pipes), NativeRet>, HostError> {
    let mut cmd = match command(h)? {
        Ok(cmd) => cmd,
        Err(e) => return Ok(Err(e)),
    };
    let stdin = if h.arg_bool(5)? {
        Stdio::piped()
    } else {
        Stdio::null()
    };
    cmd.stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let started = std::io::pipe().and_then(|end| {
        let mut child = start(&mut cmd)?;
        let pipes = [
            child.stdin.take().map(StreamFd::pipe).transpose()?,
            child.stdout.take().map(StreamFd::pipe).transpose()?,
            child.stderr.take().map(StreamFd::pipe).transpose()?,
        ];
        Ok((LiveChild::new(child, end, None), pipes))
    });
    Ok(started.map_err(not_started))
}

/// `std._fd.process_spawn_shared(command, args, env, extra_env, cwd)`: a child on the program's own
/// stdin, stdout and stderr. What the program printed goes out first. Ctrl-C goes to the child
/// ([`Followed`]).
pub(super) fn spawn_shared(h: &mut dyn Host) -> Result<Result<LiveChild, NativeRet>, HostError> {
    let mut cmd = match command(h)? {
        Ok(cmd) => cmd,
        Err(e) => return Ok(Err(e)),
    };
    h.drain_output();
    let started = std::io::pipe().and_then(|end| {
        let child = start(&mut cmd)?;
        Ok(LiveChild::new(child, end, Some(Followed::begin())))
    });
    Ok(started.map_err(not_started))
}
