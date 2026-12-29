//! `std._fd` — an open file, a FIFO, a device, a console stream, a socket, an end of a pipe, a
//! child process, the answer to a request or an fd that C owns, as an opaque handle with free functions. This module makes the syscalls and nothing else: lines, buffers and texts are Chezzi
//! code (`std/io.chz`, `std/net.chz`, `std/process.chz`). A new primitive is a declaration in `std/_fd.chz`, a function here and a
//! [`MEMBERS`] row.

use super::file_fd::{self, FileFd, closed};
use super::socket_fd::{ListenFd, StreamFd};
use super::{
    Host, HostError, Kind, NativeFn, NativeRet, exchange, expect_args, fs, net, process, result_of,
    signal,
};
use std::io::{self, Error, ErrorKind, PipeWriter, Read, Seek, SeekFrom, Write};
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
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

/// The direction of readiness that a call waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interest {
    Read,
    Write,
}

/// What the netpoller needs to park a task on an fd that does not block, fixed at the open.
#[derive(Debug)]
pub struct Pollable {
    pub key: usize,
    /// Read only while the fd is open: a park on a closed fd is refused by [`FdCore::closed`].
    pub fd: RawFd,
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
    /// A stream that does not block: a socket, connected or still connecting, or an end of a pipe.
    Stream(StreamFd),
    /// A listening socket that does not block.
    Listener(ListenFd),
    /// Our own duplicate of an fd that C owns: it is only waited on.
    Borrowed(OwnedFd),
    /// A child process. Its lock is its own, so a call takes it out of [`FdCore::inner`] first.
    Process(Arc<process::LiveChild>),
    /// The answer to a held request, which a thread waits for.
    Reply(exchange::HeldReply),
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
            Backing::File(_)
            | Backing::Stdout
            | Backing::Stderr
            | Backing::Datagram(_)
            | Backing::Stream(_)
            | Backing::Listener(_)
            | Backing::Borrowed(_)
            | Backing::Process(_)
            | Backing::Reply(_) => None,
        };
        let raw = match &backing {
            Backing::Datagram(s) => Some(s.as_raw_fd()),
            Backing::Stream(s) => Some(s.as_raw_fd()),
            Backing::Listener(l) => Some(l.as_raw_fd()),
            Backing::Borrowed(fd) => Some(fd.as_raw_fd()),
            Backing::Process(child) => Some(child.end_fd()),
            Backing::Reply(reply) => Some(reply.end_fd()),
            Backing::File(_) | Backing::Stdout | Backing::Stderr => None,
        };
        let waits = closing.is_some();
        let poll = raw.map(|fd| Pollable {
            key: next_poll_key(),
            fd,
        });
        FdCore {
            inner: Mutex::new(Some(backing)),
            waits,
            has_position,
            writer,
            closing: Mutex::new(closing),
            closed: Arc::default(),
            poll,
        }
    }

    /// An fd that is closed from the start.
    fn closed() -> FdCore {
        FdCore {
            inner: Mutex::new(None),
            waits: false,
            has_position: false,
            writer: None,
            closing: Mutex::new(None),
            closed: Arc::new(AtomicBool::new(true)),
            poll: None,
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

pub(super) fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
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
pub(super) fn io_ret<T>(r: io::Result<T>, ok: impl FnOnce(T) -> NativeRet) -> NativeRet {
    result_of(r.map_err(|e| e.to_string()), ok)
}

/// The OS's own error for `errno`: what a console stream, which has no fd here, answers for an op its
/// fd would refuse.
pub(super) fn os_error<T>(errno: i32) -> io::Result<T> {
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
        Some(
            Backing::Datagram(_)
            | Backing::Stream(_)
            | Backing::Listener(_)
            | Backing::Borrowed(_)
            | Backing::Process(_)
            | Backing::Reply(_),
        ) => os_error(libc::EOPNOTSUPP),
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
            Some(
                Backing::Datagram(_)
                | Backing::Stream(_)
                | Backing::Listener(_)
                | Backing::Borrowed(_)
                | Backing::Process(_)
                | Backing::Reply(_),
            ) => os_error(libc::EOPNOTSUPP),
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
        Some(
            Backing::Stdout
            | Backing::Stderr
            | Backing::Datagram(_)
            | Backing::Stream(_)
            | Backing::Listener(_)
            | Backing::Borrowed(_)
            | Backing::Process(_)
            | Backing::Reply(_),
        ) => os_error(libc::ESPIPE),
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

impl Backing {
    fn datagram(&mut self) -> Option<&mut UdpSocket> {
        match self {
            Backing::Datagram(s) => Some(s),
            Backing::File(_)
            | Backing::Stdout
            | Backing::Stderr
            | Backing::Stream(_)
            | Backing::Listener(_)
            | Backing::Borrowed(_)
            | Backing::Process(_)
            | Backing::Reply(_) => None,
        }
    }

    fn stream(&mut self) -> Option<&mut StreamFd> {
        match self {
            Backing::Stream(s) => Some(s),
            Backing::File(_)
            | Backing::Stdout
            | Backing::Stderr
            | Backing::Datagram(_)
            | Backing::Listener(_)
            | Backing::Borrowed(_)
            | Backing::Process(_)
            | Backing::Reply(_) => None,
        }
    }

    fn listener(&mut self) -> Option<&mut ListenFd> {
        match self {
            Backing::Listener(l) => Some(l),
            Backing::File(_)
            | Backing::Stdout
            | Backing::Stderr
            | Backing::Datagram(_)
            | Backing::Stream(_)
            | Backing::Borrowed(_)
            | Backing::Process(_)
            | Backing::Reply(_) => None,
        }
    }
}

/// Run `f` on the socket of `args[0]`, which `kind` picks: an fd of another kind is no such socket.
/// `op` names the call in the error of a closed one.
fn with_socket<S, T>(
    h: &mut dyn Host,
    op: &str,
    kind: fn(&mut Backing) -> Option<&mut S>,
    f: impl FnOnce(&mut S) -> io::Result<T>,
) -> Result<io::Result<T>, HostError> {
    let core = h.arg_fd(0)?;
    Ok(match locked(&core.inner).as_mut() {
        None => Err(Error::other(format!("{op} on a closed socket"))),
        Some(backing) => match kind(backing) {
            Some(socket) => f(socket),
            None => os_error(libc::ENOTSOCK),
        },
    })
}

/// [`io_ret`], or a park when the fd was not ready. `wait_ms < 0` waits without end.
fn ready_ret<T>(
    r: io::Result<T>,
    interest: Interest,
    wait_ms: i64,
    ok: impl FnOnce(T) -> NativeRet,
) -> NativeRet {
    if r.as_ref().is_err_and(|e| e.kind() == ErrorKind::WouldBlock) {
        return NativeRet::Park {
            interest,
            limit_ms: (wait_ms >= 0).then_some(wait_ms),
        };
    }
    io_ret(r, ok)
}

/// A new fd over `backing`, which has no position.
pub(super) fn socket_ret(backing: Backing) -> NativeRet {
    NativeRet::Fd(Arc::new(FdCore::new(backing, false, None)))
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
    let got = with_socket(h, "recv_from", Backing::datagram, |s| s.recv_from(&mut buf))?;
    Ok(ready_ret(got, Interest::Read, wait_ms, |(len, peer)| {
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
    let sent = with_socket(h, "send_to", Backing::datagram, |s| {
        match addr.parse::<SocketAddr>() {
            Ok(to) => s.send_to(&data, to).map(|n| n as i64),
            Err(_) => Ok(-1),
        }
    })?;
    Ok(io_ret(sent, NativeRet::Int))
}

/// `recv(fd, n, wait_ms)`: what one read gives, or a park until there is something.
fn recv(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "recv", 3)?;
    let (n, wait_ms) = (h.arg_int(1)?, h.arg_int(2)?);
    let take = n.clamp(0, MAX_ONE_READ as i64) as usize;
    let got = with_socket(h, "recv", Backing::stream, |s| match take {
        0 => Ok(Vec::new()),
        _ => read_some(s, take),
    })?;
    Ok(ready_ret(got, Interest::Read, wait_ms, NativeRet::Bytes))
}

/// `send(fd, data, wait_ms)`: what one write took, or a park until there is room.
fn send(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "send", 3)?;
    let (data, wait_ms) = (h.arg_bytes(1)?, h.arg_int(2)?);
    let sent = with_socket(h, "send", Backing::stream, |s| {
        if data.is_empty() {
            return Ok(0);
        }
        loop {
            match s.write(&data) {
                Err(e) if e.kind() == ErrorKind::Interrupted => {}
                sent => return sent,
            }
        }
    })?;
    Ok(ready_ret(sent, Interest::Write, wait_ms, |n| {
        NativeRet::Int(n as i64)
    }))
}

/// `accept(fd, wait_ms)`: the next connection, or a park until there is one.
fn accept(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "accept", 2)?;
    let wait_ms = h.arg_int(1)?;
    let got = with_socket(h, "accept", Backing::listener, |l| {
        let stream = l.accept()?;
        stream.set_nonblocking(true)?;
        Ok(stream)
    })?;
    Ok(ready_ret(got, Interest::Read, wait_ms, |s| {
        socket_ret(Backing::Stream(s))
    }))
}

/// `connect(addr)`: starts the handshake; [`connect_done`] waits for its end.
fn connect(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "connect", 1)?;
    let addr = h.arg_str(0)?.parse::<SocketAddr>();
    let started = addr
        .map_err(|e| e.to_string())
        .and_then(|to| net::connect_nonblocking(to).map_err(|e| e.to_string()));
    Ok(result_of(started, |s| {
        socket_ret(Backing::Stream(StreamFd::Tcp(s)))
    }))
}

/// `connect_done(fd)`: how the handshake ended, or a park until it has. No error and no peer yet: it
/// goes on.
fn connect_done(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "connect_done", 1)?;
    let done = with_socket(h, "connect_done", Backing::stream, |s| match s {
        StreamFd::Tcp(s) => {
            net::finish_connect(s)?;
            match s.peer_addr() {
                Ok(_) => Ok(()),
                Err(_) => Err(ErrorKind::WouldBlock.into()),
            }
        }
        StreamFd::Unix(_) => Ok(()),
        StreamFd::Pipe(..) => os_error(libc::ENOTSOCK),
    })?;
    Ok(ready_ret(done, Interest::Write, -1, |()| NativeRet::Nil))
}

/// `connect_unix(path)`: connected when it returns.
fn connect_unix(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "connect_unix", 1)?;
    let path = h.arg_bytes(0)?;
    let made = net::connect_unix_nonblocking(&path)
        .map_err(|e| format!("{}: {e}", String::from_utf8_lossy(&path)));
    Ok(result_of(made, |s| {
        socket_ret(Backing::Stream(StreamFd::Unix(s)))
    }))
}

/// `listen(addr, reuseaddr)`: a name in `addr` is looked up, so it can wait.
fn listen(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "listen", 2)?;
    let (addr, reuseaddr) = (h.arg_str(0)?, h.arg_bool(1)?);
    let made = net::listen_nonblocking(&addr, reuseaddr).map_err(|e| format!("{addr}: {e}"));
    Ok(result_of(made, |l| {
        socket_ret(Backing::Listener(ListenFd::Tcp(l)))
    }))
}

/// `listen_unix(path)`: the file at `path` is the caller's.
fn listen_unix(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "listen_unix", 1)?;
    let path = h.arg_bytes(0)?;
    let made = net::listen_unix_nonblocking(&path)
        .map_err(|e| format!("{}: {e}", String::from_utf8_lossy(&path)));
    Ok(result_of(made, |l| {
        socket_ret(Backing::Listener(ListenFd::Unix(l)))
    }))
}

/// `set_nodelay(fd, on)`.
fn set_nodelay(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "set_nodelay", 2)?;
    let on = h.arg_bool(1)?;
    let done = with_socket(h, "set_nodelay", Backing::stream, |s| s.set_nodelay(on))?;
    Ok(io_ret(done, |()| NativeRet::Nil))
}

/// `set_keepalive(fd, on)`.
fn set_keepalive(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "set_keepalive", 2)?;
    let on = h.arg_bool(1)?;
    let done = with_socket(h, "set_keepalive", Backing::stream, |s| s.set_keepalive(on))?;
    Ok(io_ret(done, |()| NativeRet::Nil))
}

/// `close_write(fd)`.
fn close_write(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "close_write", 1)?;
    let done = with_socket(h, "close_write", Backing::stream, |s| s.close_write())?;
    Ok(io_ret(done, |()| NativeRet::Nil))
}

/// `local_addr(fd)`: `host:port`, or the path of a unix socket.
fn local_addr(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "local_addr", 1)?;
    let addr = with_socket(
        h,
        "local_addr",
        |b| Some(b),
        |b| match b {
            Backing::Datagram(s) => s.local_addr().map(|a| a.to_string().into_bytes()),
            Backing::Stream(s) => s.local_addr_bytes(),
            Backing::Listener(l) => l.local_addr_bytes(),
            Backing::File(_)
            | Backing::Stdout
            | Backing::Stderr
            | Backing::Borrowed(_)
            | Backing::Process(_)
            | Backing::Reply(_) => os_error(libc::ENOTSOCK),
        },
    )?;
    Ok(io_ret(addr, NativeRet::Bytes))
}

/// `peer_addr(fd)`: as [`local_addr`], of the other end.
fn peer_addr(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "peer_addr", 1)?;
    let addr = with_socket(h, "peer_addr", Backing::stream, |s| s.peer_addr_bytes())?;
    Ok(io_ret(addr, NativeRet::Bytes))
}

/// `resolve(addr)`: every numeric `host:port` of `addr`, in resolution order.
fn resolve(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "resolve", 1)?;
    let addr = h.arg_str(0)?;
    let found = net::resolve_addrs(&addr).map_err(|e| format!("{addr}: {e}"));
    Ok(result_of(found, |xs| {
        NativeRet::List(xs.iter().map(|a| NativeRet::Str(a.to_string())).collect())
    }))
}

/// `process_spawn(command, args, env, extra_env, cwd, stdin)`: a running child, and our ends of its pipes
/// (a closed fd in place of the stdin end without `stdin`).
fn process_spawn(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "process_spawn", 6)?;
    Ok(match process::spawn_piped(h)? {
        Ok((child, pipes)) => {
            let ends = pipes.into_iter().map(|end| match end {
                Some(end) => socket_ret(Backing::Stream(end)),
                None => NativeRet::Fd(Arc::new(FdCore::closed())),
            });
            let child = socket_ret(Backing::Process(Arc::new(child)));
            NativeRet::Ok(Box::new(NativeRet::Tuple(
                std::iter::once(child).chain(ends).collect(),
            )))
        }
        Err(e) => e,
    })
}

/// `process_spawn_shared(command, args, env, extra_env, cwd)`: a running child on the program's own
/// stdin, stdout and stderr.
fn process_spawn_shared(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "process_spawn_shared", 5)?;
    Ok(match process::spawn_shared(h)? {
        Ok(child) => NativeRet::Ok(Box::new(socket_ret(Backing::Process(Arc::new(child))))),
        Err(e) => e,
    })
}

/// The child of `args[0]`.
fn arg_process(h: &mut dyn Host) -> Result<io::Result<Arc<process::LiveChild>>, HostError> {
    let core = h.arg_fd(0)?;
    Ok(match locked(&core.inner).as_ref() {
        None => closed(),
        Some(Backing::Process(child)) => Ok(Arc::clone(child)),
        Some(
            Backing::File(_)
            | Backing::Stdout
            | Backing::Stderr
            | Backing::Datagram(_)
            | Backing::Stream(_)
            | Backing::Listener(_)
            | Backing::Borrowed(_)
            | Backing::Reply(_),
        ) => os_error(libc::EBADF),
    })
}

/// `process_id(fd)`: it has no error value, so an fd of another kind is a fault.
fn process_id(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "process_id", 1)?;
    let child = arg_process(h)?.map_err(|e| HostError {
        message: format!("process_id: {e}"),
    })?;
    Ok(NativeRet::Int(child.lock().id() as i64))
}

/// `process_ended(fd, wait_ms)`: the exit code, or a park until the child has ended.
fn process_ended(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "process_ended", 2)?;
    let wait_ms = h.arg_int(1)?;
    let ended = arg_process(h)?.and_then(|c| c.follow_end(h));
    Ok(ready_ret(ended, Interest::Read, wait_ms, |status| {
        NativeRet::Int(process::exit_code(status))
    }))
}

/// `process_signal(fd, name)`: a child that has ended gets nothing, as its pid may be another
/// process's by now.
fn process_signal(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "process_signal", 2)?;
    let sig = signal::number(&h.arg_str(1)?).map_err(|message| HostError { message })?;
    let sent = arg_process(h)?.and_then(|c| {
        let mut child = c.lock();
        match child.try_wait()? {
            Some(_) => Ok(()),
            None => signal::kill(child.id() as i32, sig),
        }
    });
    Ok(io_ret(sent, |()| NativeRet::Nil))
}

/// `borrow(number)`: a duplicate, so any number of tasks may wait on one number, and the netpoller
/// never holds an fd that C closes and the OS gives out again.
fn borrow(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "borrow", 1)?;
    let number = libc::c_int::try_from(h.arg_int(0)?).unwrap_or(-1);
    // SAFETY: `fcntl` takes any number; one that is not open is `EBADF`.
    let made = match unsafe { libc::fcntl(number, libc::F_DUPFD_CLOEXEC, 0) } {
        -1 => Err(Error::last_os_error()),
        // SAFETY: the new fd is ours alone.
        fd => Ok(unsafe { OwnedFd::from_raw_fd(fd) }),
    };
    Ok(io_ret(made, |fd| socket_ret(Backing::Borrowed(fd))))
}

/// `ready(fd, write, wait_ms)`: nothing, once a read (or a write) would not wait, or a park until
/// then. An error and a hang-up count, as the syscall reports them at once.
fn ready(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "ready", 3)?;
    let core = h.arg_fd(0)?;
    // `POLLPRI`, as the netpoller wakes on it too: else the call would park again at once.
    let (interest, events) = match h.arg_bool(1)? {
        false => (Interest::Read, libc::POLLIN | libc::POLLPRI),
        true => (Interest::Write, libc::POLLOUT),
    };
    let wait_ms = h.arg_int(2)?;
    // The lock keeps the fd open for the syscall.
    let now = match (locked(&core.inner).as_ref(), &core.poll) {
        (None, _) => closed(),
        (Some(_), None) => os_error(libc::EOPNOTSUPP),
        (Some(_), Some(poll)) => {
            let mut row = [libc::pollfd {
                fd: poll.fd,
                events,
                revents: 0,
            }];
            file_fd::poll(&mut row, 0).and_then(|()| match row[0].revents {
                0 => Err(ErrorKind::WouldBlock.into()),
                _ => Ok(()),
            })
        }
    };
    Ok(ready_ret(now, interest, wait_ms, |()| NativeRet::Nil))
}

/// `utf8_prefix(data)`: the length of the longest valid prefix, and is the rest one cut character?
fn utf8_prefix(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "utf8_prefix", 1)?;
    let data = h.arg_bytes(0)?;
    let (len, cut) = match std::str::from_utf8(&data) {
        Ok(_) => (data.len(), false),
        Err(e) => (e.valid_up_to(), e.error_len().is_none()),
    };
    Ok(NativeRet::Tuple(vec![
        NativeRet::Int(len as i64),
        NativeRet::Bool(cut),
    ]))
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
    ("recv", recv, Kind::Fd),
    ("send", send, Kind::Fd),
    ("accept", accept, Kind::Fd),
    ("connect", connect, Kind::Fd),
    ("connect_done", connect_done, Kind::Fd),
    ("connect_unix", connect_unix, Kind::Blocking),
    ("listen", listen, Kind::Blocking),
    ("listen_unix", listen_unix, Kind::Blocking),
    ("set_nodelay", set_nodelay, Kind::Inline),
    ("set_keepalive", set_keepalive, Kind::Inline),
    ("close_write", close_write, Kind::Inline),
    ("local_addr", local_addr, Kind::Inline),
    ("peer_addr", peer_addr, Kind::Inline),
    ("resolve", resolve, Kind::Blocking),
    // No halt drops their answer, so no child is lost (`Vm::run_fd_native`).
    ("process_spawn", process_spawn, Kind::Fd),
    ("process_spawn_shared", process_spawn_shared, Kind::Fd),
    ("process_id", process_id, Kind::Inline),
    ("process_ended", process_ended, Kind::Fd),
    ("process_signal", process_signal, Kind::Fd),
    ("borrow", borrow, Kind::Inline),
    ("ready", ready, Kind::Fd),
    ("utf8_prefix", utf8_prefix, Kind::Inline),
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
