//! `chezzi test --jobs`: several test files at the same time, each in a process of its own, so no file
//! changes the environment, the current directory or the worker budget of another.
//!
//! The parent starts `chezzi test <the same options> --report-fd=<fd> <file>`. `<fd>` is the child's end
//! of a socket pair, the only link between the two:
//! - The child sends its [`FilePart`] over it as one message. fd 1 and 2 stay the parent's: a subprocess
//!   and C code of a test write there directly.
//! - The end of the parent's side tells the child to end: the parent closed it (`--fail-fast`), or it
//!   died, by whatever signal. The child ends its running test, runs its cleanups, and is gone after
//!   [`END_WAIT`] at the latest.

use super::{Counts, FileError, FilePart, RunOpts, Verbosity};
use crate::vm::TestStop;
use std::collections::BTreeMap;
use std::io::{Read, Result, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, MutexGuard, mpsc};
use std::time::Duration;

/// How long the cleanups of a child that has to end may take.
const END_WAIT: Duration = Duration::from_secs(2);

/// The hidden flag that makes a `chezzi test` the child of another one.
pub const REPORT_FD: &str = "--report-fd=";

/// `--jobs` when it is not given. Each file has as many workers as the machine has cores, so more files
/// than half of them gain little; the cap bounds the memory on a big machine (measured:
/// `docs/contributing/dev-commands.md`).
pub fn default_jobs() -> usize {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    (cores / 2).clamp(1, 16)
}

/// Which files the parent's threads run.
struct Queue {
    /// The next file to start.
    next: usize,
    /// No file from here on is in the report: the end of the list, or under `--fail-fast` the place
    /// after the first file that is not ok.
    end: usize,
    /// The link to each child that runs, by its file's place.
    running: Vec<(usize, UnixStream)>,
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(|e| e.into_inner())
}

/// Run `files`, up to `opts.jobs` at a time, and hand each part to `add` in the order of `files`,
/// until `add` returns `false`. Every child has ended when this returns.
pub(super) fn run_files(files: &[PathBuf], opts: &RunOpts, add: &mut dyn FnMut(FilePart) -> bool) {
    let queue = Mutex::new(Queue {
        next: 0,
        end: files.len(),
        running: Vec::new(),
    });
    let (done, parts) = mpsc::channel();
    std::thread::scope(|s| {
        for _ in 0..opts.jobs.min(files.len()) {
            let (done, queue) = (done.clone(), &queue);
            s.spawn(move || {
                while let Some(part) = run_next(files, opts, queue) {
                    let _ = done.send(part);
                }
            });
        }
        drop(done);
        // The parts that came before their turn.
        let mut early = BTreeMap::new();
        let (mut turn, mut more) = (0, true);
        for (at, part) in parts {
            early.insert(at, part);
            while more && let Some(part) = early.remove(&turn) {
                more = add(part);
                turn += 1;
            }
        }
    });
}

/// Run the next file to its end; `None` when there is none.
fn run_next(files: &[PathBuf], opts: &RunOpts, queue: &Mutex<Queue>) -> Option<(usize, FilePart)> {
    let at = {
        let mut q = lock(queue);
        if q.next >= q.end {
            return None;
        }
        q.next += 1;
        q.next - 1
    };
    let file = &files[at];
    let part = run_in_child(at, file, opts, queue).unwrap_or_else(|message| {
        FilePart::of_error(file, &FileError::of_file(file, message), opts)
    });
    let mut q = lock(queue);
    q.running.retain(|(i, _)| *i != at);
    if opts.fail_fast && !part.ok() && at < q.end {
        q.end = at + 1;
        for (_, link) in q.running.iter().filter(|(i, _)| *i > at) {
            let _ = link.shutdown(Shutdown::Write);
        }
    }
    Some((at, part))
}

/// Run one file in a child and wait for the child's end. `Err`: why there is no part.
fn run_in_child(
    at: usize,
    file: &Path,
    opts: &RunOpts,
    queue: &Mutex<Queue>,
) -> std::result::Result<FilePart, String> {
    let start = || {
        let (link, theirs) = UnixStream::pair()?;
        let fd = theirs.as_raw_fd();
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.arg("test")
            .args(opts.to_args())
            .arg(format!("{REPORT_FD}{fd}"))
            .arg(file);
        // SAFETY: `restore_open_files` and `fcntl` are one system call each and allocate nothing.
        unsafe {
            cmd.pre_exec(move || {
                crate::native::process::restore_open_files();
                // Here and not in the parent, where another thread's child would get the fd too.
                match libc::fcntl(fd, libc::F_SETFD, 0) {
                    -1 => Err(std::io::Error::last_os_error()),
                    _ => Ok(()),
                }
            })
        };
        let kept = link.try_clone()?;
        Ok((cmd.spawn()?, link, kept))
    };
    let (mut child, mut link, kept) =
        start().map_err(|e: std::io::Error| format!("cannot start the test process: {e}"))?;
    {
        let mut q = lock(queue);
        if at >= q.end {
            let _ = kept.shutdown(Shutdown::Write);
        }
        q.running.push((at, kept));
    }
    let part = receive(&mut link);
    let status = child
        .wait()
        .map_err(|e| format!("cannot wait for the test process: {e}"))?;
    part.map_err(|_| format!("the test process ended without a report: {status}"))
}

/// The child: run `file`, send its part over `fd`, and end.
pub fn run_child(fd: RawFd, file: &Path, opts: &RunOpts) -> ! {
    // SAFETY: `fcntl` only reads its arguments. First of all: a subprocess that a test leaves behind
    // must not hold the link.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } == -1 {
        crate::errln!("chezzi test: {REPORT_FD}{fd} is not an open file");
        std::process::exit(1);
    }
    // SAFETY: the parent opened `fd` for this process alone, and nothing else here owns it.
    let link = unsafe { UnixStream::from_raw_fd(fd) };
    let stop = TestStop::default();
    let watched = link.try_clone().map(|mut end_of_parent| {
        let stop = stop.clone();
        std::thread::spawn(move || {
            // The parent sends nothing, so this returns at the end of its side.
            let _ = end_of_parent.read_to_end(&mut Vec::new());
            stop.stop();
            std::thread::sleep(END_WAIT);
            // SAFETY: `_exit` ends the process at once, whatever its other threads do.
            unsafe { libc::_exit(1) }
        })
    });
    if let Err(e) = watched {
        crate::errln!("chezzi test: cannot watch the parent process: {e}");
        std::process::exit(1);
    }
    let part = FilePart::run(file, opts, &stop);
    if !stop.stopped() {
        // A failed write: the parent is gone, and nobody reads the part.
        let _ = (&link).write_all(&message(part));
    }
    std::process::exit(0)
}

/// A part and this process's scheduler counts as one message: each number in 8 bytes, each text after
/// its length. The two ends are the same binary, so there is no version.
fn message(mut part: FilePart) -> Vec<u8> {
    fn number(out: &mut Vec<u8>, n: usize) {
        out.extend((n as u64).to_le_bytes());
    }
    fn text(out: &mut Vec<u8>, t: &[u8]) {
        number(out, t.len());
        out.extend(t);
    }
    let mut out = Vec::new();
    number(&mut out, part.file_error.into());
    for n in part.counts.all() {
        number(&mut out, *n);
    }
    text(&mut out, &part.text);
    text(&mut out, &part.stderr);
    number(&mut out, part.warnings.len());
    for (key, warning) in &part.warnings {
        text(&mut out, key.as_bytes());
        text(&mut out, warning.as_bytes());
    }
    for n in crate::vm::counts() {
        number(&mut out, n);
    }
    out
}

/// Read a [`message`], and nothing after it. The child's counts go to this process's.
fn receive(from: &mut impl Read) -> Result<FilePart> {
    fn number(from: &mut impl Read) -> Result<usize> {
        let mut n = [0; 8];
        from.read_exact(&mut n)?;
        Ok(u64::from_le_bytes(n) as usize)
    }
    fn text(from: &mut impl Read) -> Result<Vec<u8>> {
        let len = number(from)?;
        let mut t = Vec::new();
        from.take(len as u64).read_to_end(&mut t)?;
        if t.len() < len {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        Ok(t)
    }
    let string = |t: Vec<u8>| String::from_utf8_lossy(&t).into_owned();
    let file_error = number(from)? != 0;
    let mut counts = Counts::default();
    for n in counts.all() {
        *n = number(from)?;
    }
    let mut part = FilePart {
        file_error,
        counts,
        text: text(from)?,
        stderr: text(from)?,
        warnings: Vec::new(),
    };
    for _ in 0..number(from)? {
        let (key, warning) = (text(from)?, text(from)?);
        part.warnings.push((string(key), string(warning)));
    }
    let mut counts = [0; 4];
    for n in &mut counts {
        *n = number(from)?;
    }
    crate::vm::add_counts(counts);
    Ok(part)
}

impl RunOpts {
    /// The flags that give a child these options. `jobs` is the parent's.
    fn to_args(&self) -> Vec<String> {
        let RunOpts {
            max_heap,
            timeout_ms,
            filter,
            fail_fast,
            show_output,
            json,
            verbosity,
            color,
            jobs: _,
        } = self;
        let mut args = vec![
            format!("--max-heap={max_heap}"),
            format!("--timeout={timeout_ms}"),
            format!("--color={}", if *color { "always" } else { "never" }),
        ];
        if let Some(pat) = filter {
            args.extend(["--filter".to_string(), pat.clone()]);
        }
        let verbosity = match verbosity {
            Verbosity::Normal => None,
            Verbosity::Quiet => Some("--quiet"),
            Verbosity::Verbose => Some("--verbose"),
        };
        args.extend(verbosity.map(str::to_string));
        for (on, flag) in [
            (*fail_fast, "--fail-fast"),
            (*show_output, "--show-output"),
            (*json, "--errors=json"),
        ] {
            if on {
                args.push(flag.to_string());
            }
        }
        args
    }
}
