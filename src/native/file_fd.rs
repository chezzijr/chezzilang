//! The fd of an open file (`std._fd`), whose waiting reads and writes end when the file is closed.

use std::fs::File;
use std::io::{Error, PipeReader, PipeWriter, Read, Result, Seek, SeekFrom, Write};
use std::sync::Arc;

/// The error of a read or a write that a `close` of the same file ended.
#[derive(Debug)]
struct Closed;

impl std::fmt::Display for Closed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("file already closed")
    }
}

impl std::error::Error for Closed {}

/// The answer of a call on a closed file, or of one that a `close` ended.
pub(super) fn closed<T>() -> Result<T> {
    Err(Error::other(Closed))
}

/// An open file. On a FIFO, a pipe or a device a syscall can wait without end while it holds the
/// core's locks, which `close` needs. So there the fd does not block, and a call that finds nothing to
/// do waits for the fd OR for `closing`: the read end of a pipe that hangs up when `close` drops the
/// write end. (A regular file answers at once, and has no such pipe.)
#[derive(Clone, Debug)]
pub struct FileFd {
    file: Arc<File>,
    closing: Option<Arc<PipeReader>>,
}

impl FileFd {
    /// A file whose syscalls answer at once.
    pub(super) fn regular(file: File) -> FileFd {
        FileFd {
            file: Arc::new(file),
            closing: None,
        }
    }

    /// A file whose syscalls can wait, and what ends such a wait when it is dropped. `file` was opened
    /// by path, so no other process shares its flags.
    pub(super) fn waiting(file: File) -> Result<(FileFd, PipeWriter)> {
        #[cfg(unix)]
        set_nonblocking(&file, true)?;
        let (closing, close) = std::io::pipe()?;
        let fd = FileFd {
            file: Arc::new(file),
            closing: Some(Arc::new(closing)),
        };
        Ok((fd, close))
    }

    /// Has the fd no position (a FIFO, a terminal)?
    pub(super) fn is_stream(&self) -> bool {
        (&*self.file).stream_position().is_err()
    }

    /// Run `op`, a read (`POLLIN`) or a write (`POLLOUT`), once the fd is ready, or give [`Closed`].
    #[cfg(unix)]
    fn run<T>(&self, events: libc::c_short, mut op: impl FnMut(&File) -> Result<T>) -> Result<T> {
        use std::os::fd::AsRawFd;
        let Some(closing) = &self.closing else {
            return op(&self.file);
        };
        let row = |fd, events| libc::pollfd {
            fd,
            events,
            revents: 0,
        };
        let closing = row(closing.as_raw_fd(), libc::POLLIN);
        let file = row(self.file.as_raw_fd(), events);
        loop {
            poll_open(&mut [closing, file], -1)?;
            match op(&self.file) {
                // Another reader took the bytes, or a terminal has room but not enough. The second
                // stays "ready", so pause: a wait on the fd alone would spin.
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    poll_open(&mut [closing], 1)?
                }
                r => return r,
            }
        }
    }

    #[cfg(not(unix))]
    fn run<T>(&self, _events: i16, mut op: impl FnMut(&File) -> Result<T>) -> Result<T> {
        op(&self.file)
    }
}

/// Do the syscalls on `file` answer at once (`on`), or do they wait?
#[cfg(unix)]
pub(super) fn set_nonblocking(file: &File, on: bool) -> Result<()> {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    // SAFETY: `file` owns the open `fd`; both calls only read and set its status flags.
    let set = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        let other = flags & !libc::O_NONBLOCK;
        let new = if on { other | libc::O_NONBLOCK } else { other };
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, new) >= 0
    };
    if set {
        Ok(())
    } else {
        Err(Error::last_os_error())
    }
}

/// `poll(2)` for at most `ms` (-1: no limit). The answers are in the rows of `fds`.
#[cfg(unix)]
pub(super) fn poll(fds: &mut [libc::pollfd], ms: libc::c_int) -> Result<()> {
    // SAFETY: `fds` is a live array of `fds.len()` rows, whose fds the caller keeps open.
    while unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) } < 0 {
        let e = Error::last_os_error();
        if e.kind() != std::io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(())
}

/// [`poll`], where `fds[0]` is the `closing` pipe: any answer on it is [`Closed`]. An answer on the
/// file (an error, a hang-up too) is for the syscall to report.
#[cfg(unix)]
fn poll_open(fds: &mut [libc::pollfd], ms: libc::c_int) -> Result<()> {
    poll(fds, ms)?;
    if fds[0].revents != 0 {
        return closed();
    }
    Ok(())
}

impl Read for FileFd {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.run(libc::POLLIN, |mut f| f.read(buf))
    }
}

impl Write for FileFd {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.run(libc::POLLOUT, |mut f| f.write(buf))
    }

    fn flush(&mut self) -> Result<()> {
        (&*self.file).flush()
    }
}

impl Seek for FileFd {
    fn seek(&mut self, pos: SeekFrom) -> Result<u64> {
        (&*self.file).seek(pos)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::fd::{FromRawFd, OwnedFd};

    /// A terminal nobody reads: it says "ready" with less room than the write needs, so a write that
    /// blocks there would never see the close.
    #[test]
    fn a_close_ends_a_write_that_waits_on_a_terminal() {
        // SAFETY: plain libc calls on an fd this test owns; `ptsname` gives a NUL-terminated name
        // that is copied before any other pty call of this test.
        let (_master, path) = unsafe {
            let m = libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY);
            assert!(m >= 0, "posix_openpt: {}", Error::last_os_error());
            assert_eq!(libc::grantpt(m), 0);
            assert_eq!(libc::unlockpt(m), 0);
            let name = std::ffi::CStr::from_ptr(libc::ptsname(m))
                .to_str()
                .unwrap()
                .to_string();
            (OwnedFd::from_raw_fd(m), name)
        };
        let tty = {
            use std::os::unix::fs::OpenOptionsExt;
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .custom_flags(libc::O_NOCTTY)
                .open(path)
                .unwrap()
        };
        let (mut fd, close) = FileFd::waiting(tty).unwrap();
        let (done, wait) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(fd.write_all(&b"x\n".repeat(500_000))));
        let long = std::time::Duration::from_millis(200);
        assert!(wait.recv_timeout(long).is_err(), "the terminal took it all");
        drop(close);
        let r = wait
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("the close did not end the write");
        assert!(r.unwrap_err().get_ref().is_some_and(|x| x.is::<Closed>()));
    }
}
