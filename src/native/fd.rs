//! `std._fd` — an open file, a FIFO, a device, a console stream or a UDP socket, as an opaque handle
//! with free functions. This module makes the syscalls and nothing else: lines, buffers and texts are Chezzi
//! code (`std/io.chz`, `std/net.chz`). A new primitive is a declaration in `std/_fd.chz`, a function here and a
//! [`MEMBERS`] row.

use super::file_fd::{FileFd, closed};
use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args, fs, result_of};
use std::io::{self, Error, ErrorKind, PipeWriter, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::{AsRawFd, RawFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

/// The most bytes one read of a stream that can wait allocates and returns. `n` licenses "up to n",
/// so a bigger request is answered with this many rather than a hostile allocation.
pub const MAX_ONE_READ: usize = 64 * 1024 * 1024;

/// The largest datagram there is, so a bigger `n` gets no more bytes.
const MAX_DATAGRAM: i64 = 1 << 16;

static NEXT_POLL_KEY: AtomicUsize = AtomicUsize::new(1);

/// The next unique netpoller key: a stable identity for a pollable handle, never reused, unlike an fd
/// number. The registry files a parked task under it. `0` is reserved (never a real key).
pub fn next_poll_key() -> usize {
    NEXT_POLL_KEY.fetch_add(1, Ordering::Relaxed)
}

/// What the netpoller needs to park a task on an fd that does not block, fixed at the open.
#[derive(Debug)]
pub struct Pollable {
    pub key: usize,
    /// Read only while the fd is open: a park on a closed fd is refused by [`FdCore::closed`].
    pub fd: RawFd,
    /// A task is parked on the fd. The fd takes one registration, so it takes one parked task.
    pub in_flight: Arc<AtomicBool>,
}

/// What an [`FdCore`] reads and writes.
#[derive(Debug)]
pub enum Backing {
    File(FileFd),
    /// A write goes to the program's stdout ([`Host::write_stdout_bytes`]), never to a raw fd: else a
    /// captured or a streamed run would lose it.
    Stdout,
    Stderr,
    /// A bound UDP socket that does not block.
    Datagram(UdpSocket),
}

/// The shared half of an `Fd` value: an `Arc`'d core outside every heap, so every task that holds the
/// handle has the same fd. It closes with [`close`] or when the last handle is collected.
#[derive(Debug)]
pub struct FdCore {
    /// `None` once closed. A read, a seek and a write each hold it for the whole call.
    pub inner: Mutex<Option<Backing>>,
    /// The fd is a FIFO, a pipe or a device: a read or a write can wait without end for the other
    /// side, and a read gives what is there. `false` for a console, which this module never reads.
    pub waits: bool,
    /// Can `seek` move the fd (a disk file, `/dev/zero`; not a FIFO, a terminal, a console)?
    has_position: bool,
    /// The write end of an fd with no position: its two directions are independent, so a write takes
    /// this lock only and never queues behind a read that waits.
    writer: Option<Mutex<Option<FileFd>>>,
    /// What ends a read or a write that waits on the fd: [`close`] drops it BEFORE it takes the locks
    /// that call holds. `None` when no syscall can wait, and once closed.
    closing: Mutex<Option<PipeWriter>>,
    /// Set first by [`close`], so a call that the close ended finds the fd closed.
    pub closed: Arc<AtomicBool>,
    /// `Some`: a call that finds the fd not ready answers [`NativeRet::Park`].
    pub poll: Option<Pollable>,
}

/// The same fd, not the same file.
impl PartialEq for FdCore {
    fn eq(&self, other: &FdCore) -> bool {
        std::ptr::eq(self, other)
    }
}

impl FdCore {
    /// `closing`: what ends a wait of `backing`, when its syscalls can wait.
    fn new(backing: Backing, has_position: bool, closing: Option<PipeWriter>) -> FdCore {
        let writer = match &backing {
            Backing::File(fd) if !has_position => Some(Mutex::new(Some(fd.clone()))),
            Backing::File(_) | Backing::Stdout | Backing::Stderr | Backing::Datagram(_) => None,
        };
        let poll = match &backing {
            Backing::Datagram(socket) => Some(Pollable {
                key: next_poll_key(),
                fd: socket.as_raw_fd(),
                in_flight: Arc::default(),
            }),
            Backing::File(_) | Backing::Stdout | Backing::Stderr => None,
        };
        FdCore {
            inner: Mutex::new(Some(backing)),
            waits: closing.is_some(),
            has_position,
            writer,
            closing: Mutex::new(closing),
            closed: Arc::default(),
            poll,
        }
    }

    /// Is it a console? Its calls make no syscall here: a write goes to the program's sink.
    pub fn is_console(&self) -> bool {
        !self.waits && !self.has_position && self.poll.is_none()
    }

    fn open(path: &Path, options: &std::fs::OpenOptions) -> io::Result<FdCore> {
        let f = options.open(path)?;
        let kind = f.metadata()?.file_type();
        // A read-only open SUCCEEDS on a directory (Linux). Refuse it here with the error of a real
        // read, so the text is the OS's own (Python `open(dir)`: IsADirectoryError).
        if kind.is_dir() {
            Read::read(&mut &f, &mut [0u8; 1])?;
            return Err(ErrorKind::IsADirectory.into());
        }
        if kind.is_file() {
            return Ok(FdCore::new(Backing::File(FileFd::regular(f)), true, None));
        }
        let (fd, closing) = FileFd::waiting(f)?;
        let has_position = !fd.is_stream();
        Ok(FdCore::new(Backing::File(fd), has_position, Some(closing)))
    }

    fn bind_udp(addr: &str) -> io::Result<FdCore> {
        let socket = UdpSocket::bind(addr)?;
        socket.set_nonblocking(true)?;
        Ok(FdCore::new(Backing::Datagram(socket), false, None))
    }
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Close an I/O handle's slot: take its backing out under the lock, then drop it (a file closes)
/// after the lock is released. M3.0a C7 — so a thread holds the lock for long only for an op on an
/// OPEN slot, which is what a render that cannot wait reads (`io_state_now`, `vm/display.rs`): a
/// drop's close can block on a FIFO.
pub fn close_slot<T>(inner: &Mutex<Option<T>>) {
    let backing = locked(inner).take();
    drop(backing);
}

/// One `read` of up to `take` bytes from `r`: what is there, empty at the end.
pub fn read_some(r: &mut impl Read, take: usize) -> io::Result<Vec<u8>> {
    let mut buf = vec![0u8; take];
    loop {
        match r.read(&mut buf) {
            Ok(got) => {
                buf.truncate(got);
                return Ok(buf);
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Can a syscall on the file at `path` wait without end: is it a FIFO, a socket or a device? A
/// regular file, a directory and a path that does not exist yet answer at once.
pub fn path_waits(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| !m.is_file() && !m.is_dir())
}

/// Like [`result_of`], with an OS error's text.
fn io_ret<T>(r: io::Result<T>, ok: impl FnOnce(T) -> NativeRet) -> NativeRet {
    result_of(r.map_err(|e| e.to_string()), ok)
}

/// The OS's own error for `errno`: what a console stream, which has no fd here, answers for an op its
/// fd would refuse.
fn os_error<T>(errno: i32) -> io::Result<T> {
    Err(Error::from_raw_os_error(errno))
}

/// `open(path, mode)`: the modes are the constants of `std/_fd.chz`.
fn open(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "open", 2)?;
    let path = fs::arg_path(h, 0)?;
    let mut options = std::fs::OpenOptions::new();
    match h.arg_int(1)? {
        0 => options.read(true),
        1 => options.write(true).create(true).truncate(true),
        2 => options.append(true).create(true),
        3 => options.read(true).write(true),
        m => {
            return Err(HostError {
                message: format!("open: no mode {m}"),
            });
        }
    };
    let core = FdCore::open(&path, &options).map_err(|e| format!("{}: {e}", path.display()));
    Ok(result_of(core, |c| NativeRet::Fd(Arc::new(c))))
}

/// `console(which)`: a FRESH handle per call on stdout (1) or stderr (2).
fn console(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "console", 1)?;
    let backing = match h.arg_int(0)? {
        1 => Backing::Stdout,
        2 => Backing::Stderr,
        n => {
            return Err(HostError {
                message: format!("console: no stream {n}"),
            });
        }
    };
    Ok(NativeRet::Fd(Arc::new(FdCore::new(backing, false, None))))
}

/// `read(fd, n)`: a file on disk gives `n` bytes unless it ends first; an fd that waits gives what is
/// there, as a socket and a child's pipe do.
fn read(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read", 2)?;
    let core = h.arg_fd(0)?;
    let n = h.arg_int(1)?.max(0) as u64;
    let bytes = match locked(&core.inner).as_mut() {
        None => closed(),
        Some(Backing::Stdout | Backing::Stderr) => os_error(libc::EBADF),
        Some(Backing::Datagram(_)) => os_error(libc::EOPNOTSUPP),
        Some(Backing::File(_)) if n == 0 => Ok(Vec::new()),
        Some(Backing::File(fd)) if core.waits => read_some(fd, n.min(MAX_ONE_READ as u64) as usize),
        Some(Backing::File(fd)) => {
            // Room for a whole block, so a block is one syscall.
            let mut buf = Vec::with_capacity(n.min(1 << 16) as usize);
            fd.take(n).read_to_end(&mut buf).map(|_| buf)
        }
    };
    Ok(io_ret(bytes, NativeRet::Bytes))
}

/// `write(fd, data)`: all of `data`, unbuffered (Go `os.File`), so an unclosed file holds no bytes to
/// lose. The console sinks take the bytes as they are, after the lock is released.
fn write(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "write", 2)?;
    let core = h.arg_fd(0)?;
    let data = h.arg_bytes(1)?;
    let done = if let Some(writer) = &core.writer {
        match locked(writer).as_mut() {
            None => closed(),
            Some(fd) => fd.write_all(&data).map(|()| None),
        }
    } else {
        match locked(&core.inner).as_mut() {
            None => closed(),
            Some(Backing::File(fd)) => fd.write_all(&data).map(|()| None),
            Some(Backing::Stdout) => Ok(Some(true)),
            Some(Backing::Stderr) => Ok(Some(false)),
            Some(Backing::Datagram(_)) => os_error(libc::EOPNOTSUPP),
        }
    };
    if let Ok(Some(stdout)) = done {
        if stdout {
            h.write_stdout_bytes(&data);
        } else {
            h.write_stderr_bytes(&data);
        }
    }
    Ok(io_ret(done, |_| NativeRet::Int(data.len() as i64)))
}

/// `seek(fd, offset, whence)`: the new absolute position.
fn seek(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "seek", 3)?;
    let core = h.arg_fd(0)?;
    let (offset, whence) = (h.arg_int(1)?, h.arg_int(2)?);
    let pos = match locked(&core.inner).as_mut() {
        None => closed(),
        Some(Backing::Stdout | Backing::Stderr | Backing::Datagram(_)) => os_error(libc::ESPIPE),
        Some(Backing::File(fd)) => match whence {
            0 if offset < 0 => Err(Error::other("offset from the start must be >= 0")),
            0 => fd.seek(SeekFrom::Start(offset as u64)),
            1 => fd.seek(SeekFrom::Current(offset)),
            2 => fd.seek(SeekFrom::End(offset)),
            _ => Err(Error::other(format!(
                "whence must be 0, 1 or 2, got {whence}"
            ))),
        },
    };
    Ok(io_ret(pos, |p| NativeRet::Int(p as i64)))
}

/// `close(fd)`: idempotent.
fn close(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "close", 1)?;
    let core = h.arg_fd(0)?;
    core.closed.store(true, Ordering::Release);
    // A read or a write that waits on the fd holds a lock: end it first (Go `os.File.Close`).
    drop(locked(&core.closing).take());
    let backing = locked(&core.inner).take();
    // The netpoller drops its registration while the fd is still open.
    if let Some(poll) = &core.poll {
        h.end_parks(poll.key);
    }
    drop(backing);
    if let Some(writer) = &core.writer {
        close_slot(writer);
    }
    Ok(NativeRet::Nil)
}

/// `is_open(fd)`: no lock, so it never waits for a read or a write.
fn is_open(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "is_open", 1)?;
    let core = h.arg_fd(0)?;
    Ok(NativeRet::Bool(!core.closed.load(Ordering::Acquire)))
}

/// `waits(fd)`: [`FdCore::waits`].
fn waits(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "waits", 1)?;
    Ok(NativeRet::Bool(h.arg_fd(0)?.waits))
}

/// `has_position(fd)`: [`FdCore::has_position`].
fn has_position(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "has_position", 1)?;
    Ok(NativeRet::Bool(h.arg_fd(0)?.has_position))
}

/// Run `f` on the UDP socket of `args[0]`; `op` names the call in the error of a closed one.
fn with_datagram<T>(
    h: &mut dyn Host,
    op: &str,
    f: impl FnOnce(&UdpSocket) -> io::Result<T>,
) -> Result<io::Result<T>, HostError> {
    let core = h.arg_fd(0)?;
    Ok(match locked(&core.inner).as_ref() {
        None => Err(Error::other(format!("{op} on a closed socket"))),
        Some(Backing::Datagram(socket)) => f(socket),
        Some(Backing::File(_) | Backing::Stdout | Backing::Stderr) => os_error(libc::ENOTSOCK),
    })
}

/// `udp_bind(addr)`: a name in `addr` is looked up, so it can wait.
fn udp_bind(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "udp_bind", 1)?;
    let addr = h.arg_str(0)?;
    let core = FdCore::bind_udp(&addr).map_err(|e| format!("{addr}: {e}"));
    Ok(result_of(core, |c| NativeRet::Fd(Arc::new(c))))
}

/// `recv_from(fd, n, wait_ms)`: one datagram and its sender, or a park until there is one.
fn recv_from(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "recv_from", 3)?;
    let (n, wait_ms) = (h.arg_int(1)?, h.arg_int(2)?);
    let mut buf = vec![0u8; n.clamp(0, MAX_DATAGRAM) as usize];
    let got = with_datagram(h, "recv_from", |s| s.recv_from(&mut buf))?;
    if got
        .as_ref()
        .is_err_and(|e| e.kind() == ErrorKind::WouldBlock)
    {
        let limit_ms = (wait_ms >= 0).then_some(wait_ms);
        return Ok(NativeRet::Park { limit_ms });
    }
    Ok(io_ret(got, |(len, peer)| {
        buf.truncate(len);
        NativeRet::Tuple(vec![
            NativeRet::Bytes(buf),
            NativeRet::Str(peer.to_string()),
        ])
    }))
}

/// `send_to(fd, data, addr)`: the byte count, or -1 with nothing sent when `addr` holds a name. A
/// lookup can wait, so it is a call of its own ([`resolve`]).
fn send_to(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "send_to", 3)?;
    let (data, addr) = (h.arg_bytes(1)?, h.arg_str(2)?);
    let sent = with_datagram(h, "send_to", |s| match addr.parse::<SocketAddr>() {
        Ok(to) => s.send_to(&data, to).map(|n| n as i64),
        Err(_) => Ok(-1),
    })?;
    Ok(io_ret(sent, NativeRet::Int))
}

/// `local_addr(fd)`: `host:port`.
fn local_addr(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "local_addr", 1)?;
    let addr = with_datagram(h, "local_addr", UdpSocket::local_addr)?;
    Ok(io_ret(addr, |a| NativeRet::Str(a.to_string())))
}

/// `resolve(addr)`: every numeric `host:port` of `addr`, in resolution order.
fn resolve(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "resolve", 1)?;
    let addr = h.arg_str(0)?;
    let found = super::net::resolve_addrs(&addr).map_err(|e| format!("{addr}: {e}"));
    Ok(result_of(found, |xs| {
        NativeRet::List(xs.iter().map(|a| NativeRet::Str(a.to_string())).collect())
    }))
}

/// Callable members. `(name, fn, kind)`.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("open", open, Kind::Fd),
    ("console", console, Kind::Inline),
    ("read", read, Kind::Fd),
    ("write", write, Kind::Fd),
    ("seek", seek, Kind::Fd),
    ("close", close, Kind::Fd),
    ("is_open", is_open, Kind::Inline),
    ("waits", waits, Kind::Inline),
    ("has_position", has_position, Kind::Inline),
    ("udp_bind", udp_bind, Kind::Blocking),
    ("recv_from", recv_from, Kind::Fd),
    ("send_to", send_to, Kind::Fd),
    ("local_addr", local_addr, Kind::Inline),
    ("resolve", resolve, Kind::Blocking),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// P2 — `bind_udp("127.0.0.1:0")` picks a real ephemeral port and leaves the socket non-blocking
    /// (an empty `recv_from` would-block).
    #[test]
    fn udp_bind_picks_an_ephemeral_port() {
        let core = FdCore::bind_udp("127.0.0.1:0").unwrap();
        let guard = locked(&core.inner);
        let Some(Backing::Datagram(socket)) = guard.as_ref() else {
            panic!("expected a datagram fd, got {guard:?}");
        };
        assert_ne!(socket.local_addr().unwrap().port(), 0);
        let mut buf = [0u8; 8];
        match socket.recv_from(&mut buf) {
            Err(e) if e.kind() == ErrorKind::WouldBlock => {}
            other => panic!("expected WouldBlock reading an empty udp socket, got {other:?}"),
        }
    }
}
