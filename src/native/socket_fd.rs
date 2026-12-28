//! The fd of a stream (a TCP or unix socket, an end of a pipe) and of a listener: one type each for
//! `std._fd`.

use super::file_fd;
use std::fs::File;
use std::net::{TcpListener, TcpStream};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;

/// P2 — ONE stream abstraction: a TCP stream, a Unix-domain stream or a pipe end. An fd is an
/// fd, so every `read`/`write`/`close`/poll/option path routes through this enum.
/// `local_addr_bytes`/`peer_addr_bytes` give the raw address (`host:port` for TCP, the
/// socket path for Unix) so the caller can build a `path.Path` without a lossy `str` round-trip.
#[derive(Debug)]
pub enum StreamFd {
    Tcp(TcpStream),
    Unix(UnixStream),
    /// Our end of a pipe to a child, or to the thread of a request. The other end is another open
    /// file, so it still blocks.
    Pipe(File, OnClose),
}

/// What runs when a pipe end closes, by `close` or by the garbage collector.
pub struct OnClose(Option<Box<dyn FnOnce() + Send>>);

impl std::fmt::Debug for OnClose {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OnClose({})", self.0.is_some())
    }
}

impl Drop for OnClose {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

impl StreamFd {
    /// A pipe end that does not block.
    pub fn pipe(end: impl Into<OwnedFd>) -> std::io::Result<StreamFd> {
        StreamFd::pipe_with(end, OnClose(None))
    }

    /// [`StreamFd::pipe`], which runs `f` when it closes.
    pub fn pipe_then(
        end: impl Into<OwnedFd>,
        f: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<StreamFd> {
        StreamFd::pipe_with(end, OnClose(Some(Box::new(f))))
    }

    fn pipe_with(end: impl Into<OwnedFd>, on_close: OnClose) -> std::io::Result<StreamFd> {
        let end = StreamFd::Pipe(File::from(end.into()), on_close);
        end.set_nonblocking(true)?;
        Ok(end)
    }

    pub fn as_raw_fd(&self) -> RawFd {
        match self {
            StreamFd::Tcp(s) => s.as_raw_fd(),
            StreamFd::Unix(s) => s.as_raw_fd(),
            StreamFd::Pipe(f, _) => f.as_raw_fd(),
        }
    }

    pub fn set_nonblocking(&self, on: bool) -> std::io::Result<()> {
        match self {
            StreamFd::Tcp(s) => s.set_nonblocking(on),
            StreamFd::Unix(s) => s.set_nonblocking(on),
            StreamFd::Pipe(f, _) => file_fd::set_nonblocking(f, on),
        }
    }

    pub fn local_addr_bytes(&self) -> std::io::Result<Vec<u8>> {
        match self {
            StreamFd::Tcp(s) => s.local_addr().map(|a| a.to_string().into_bytes()),
            StreamFd::Unix(s) => unix_path_bytes(s.local_addr()?.as_pathname()),
            StreamFd::Pipe(..) => Err(std::io::Error::from_raw_os_error(libc::ENOTSOCK)),
        }
    }

    pub fn peer_addr_bytes(&self) -> std::io::Result<Vec<u8>> {
        match self {
            StreamFd::Tcp(s) => s.peer_addr().map(|a| a.to_string().into_bytes()),
            StreamFd::Unix(s) => unix_path_bytes(s.peer_addr()?.as_pathname()),
            StreamFd::Pipe(..) => Err(std::io::Error::from_raw_os_error(libc::ENOTSOCK)),
        }
    }

    pub fn set_nodelay(&self, on: bool) -> std::io::Result<()> {
        setsockopt_bool(self.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_NODELAY, on)
    }

    pub fn set_keepalive(&self, on: bool) -> std::io::Result<()> {
        setsockopt_bool(self.as_raw_fd(), libc::SOL_SOCKET, libc::SO_KEEPALIVE, on)
    }

    /// End our direction only: the peer reads the end, and its bytes still arrive.
    pub fn close_write(&self) -> std::io::Result<()> {
        // SAFETY: `shutdown` takes an fd and a constant, and `self` keeps the fd open.
        match unsafe { libc::shutdown(self.as_raw_fd(), libc::SHUT_WR) } {
            0 => Ok(()),
            _ => Err(std::io::Error::last_os_error()),
        }
    }
}

/// P2 — set a boolean socket option on `fd` (SO_REUSEADDR-style). One helper so `set_nodelay` and
/// `set_keepalive` cannot drift; the crate already links libc and needs no `socket2` dependency.
fn setsockopt_bool(
    fd: RawFd,
    level: libc::c_int,
    opt: libc::c_int,
    on: bool,
) -> std::io::Result<()> {
    let val: libc::c_int = if on { 1 } else { 0 };
    // SAFETY: `val` outlives the call and `fd` is a live socket fd owned by the caller's core.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            opt,
            &val as *const libc::c_int as *const libc::c_void,
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

impl AsFd for StreamFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        match self {
            StreamFd::Tcp(s) => s.as_fd(),
            StreamFd::Unix(s) => s.as_fd(),
            StreamFd::Pipe(f, _) => f.as_fd(),
        }
    }
}

impl std::io::Read for StreamFd {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        match self {
            StreamFd::Tcp(s) => s.read(buf),
            StreamFd::Unix(s) => s.read(buf),
            StreamFd::Pipe(f, _) => f.read(buf),
        }
    }
}

impl std::io::Write for StreamFd {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        match self {
            StreamFd::Tcp(s) => s.write(buf),
            StreamFd::Unix(s) => s.write(buf),
            StreamFd::Pipe(f, _) => f.write(buf),
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        // None of the three holds a user-space buffer: std's own `flush` for each is
        // `Ok(())` with no syscall, so this is not a blocking call and takes no GC door.
        Ok(())
    }
}

/// P2 — the raw bytes of a Unix address. `None` (an unnamed peer) is a clean error; the acceptance
/// surface names paths only.
fn unix_path_bytes(p: Option<&Path>) -> std::io::Result<Vec<u8>> {
    p.map(|p| p.as_os_str().as_bytes().to_vec())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "unnamed unix socket"))
}

/// P2 — ONE listener abstraction: a TCP listener or a Unix-domain listener.
#[derive(Debug)]
pub enum ListenFd {
    Tcp(TcpListener),
    Unix(UnixListener),
}

impl ListenFd {
    pub fn as_raw_fd(&self) -> RawFd {
        match self {
            ListenFd::Tcp(l) => l.as_raw_fd(),
            ListenFd::Unix(l) => l.as_raw_fd(),
        }
    }

    pub fn set_nonblocking(&self, on: bool) -> std::io::Result<()> {
        match self {
            ListenFd::Tcp(l) => l.set_nonblocking(on),
            ListenFd::Unix(l) => l.set_nonblocking(on),
        }
    }

    pub fn accept(&self) -> std::io::Result<StreamFd> {
        match self {
            ListenFd::Tcp(l) => l.accept().map(|(s, _)| StreamFd::Tcp(s)),
            ListenFd::Unix(l) => l.accept().map(|(s, _)| StreamFd::Unix(s)),
        }
    }

    pub fn local_addr_bytes(&self) -> std::io::Result<Vec<u8>> {
        match self {
            ListenFd::Tcp(l) => l.local_addr().map(|a| a.to_string().into_bytes()),
            ListenFd::Unix(l) => unix_path_bytes(l.local_addr()?.as_pathname()),
        }
    }
}
