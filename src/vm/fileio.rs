// vm::fileio — R2 `std.io.File` methods + openers. `super::*` == the `vm` module.
// Mirrors vm::netio's Socket handle dispatch, but blocking-classified with NO netpoller/park
// (file writes are synchronous blocking syscalls; one on a FIFO, a pipe or a device runs in the
// `HostFd` row's wait, which hands its runner slot over). The stdout/stderr backings route through `Vm::emit_out`/`emit_err` (`Vm.out`, what the golden test
// suite captures), never a raw fd.

use super::file_fd::{FileFd, is_closed};
use super::*;
use crate::base::builtin_method::FileMethod;
use crate::native::strip_eol;
use std::io::Seek;

/// R2 — the outcome of a low-level write to a [`FileCore`].
enum WriteErr {
    /// The backing was `close()`d (its `Option` is `None`) — a clean use-after-close fault.
    Closed,
    /// A real I/O error (ENOSPC, a broken pipe, …), rendered for the `Result::Err` payload.
    Io(String),
    /// The wait could not demote the worker: the op faults.
    Fault(RuntimeError),
}

impl WriteErr {
    fn of(e: std::io::Error) -> WriteErr {
        if is_closed(&e) {
            WriteErr::Closed
        } else {
            WriteErr::Io(e.to_string())
        }
    }
}

/// What a write to a writer core leaves to do once its lock is released.
enum Wrote {
    Done,
    Stdout,
    Stderr,
}

/// What a FIFO, pipe or device wait names in the OS-thread-limit fault.
const FD_WAIT: &str = "a FIFO or pipe syscall";

impl Vm {
    /// R2 — clone out the shared `Arc<FileCore>` behind a `File` handle (refcount bump), mirroring
    /// [`Vm::socket_core`]. Held only for the calling method, so locking the backing does not borrow
    /// the heap.
    pub(super) fn file_core(&self, h: GcRef) -> Arc<FileCore> {
        match self.heap.get(h) {
            Obj::File(core) => Arc::clone(core),
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
            | Obj::Struct { .. }
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Func { .. }
            | Obj::Closure { .. }
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Channel(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Socket(_)
            | Obj::Udp(_)
            | Obj::Listener(_)
            | Obj::Child(_)
            | Obj::Generator(_) => unreachable!("file_core on a non-file"),
        }
    }

    /// M1.5 — run `op` under a file core's two locks. With both locks free and `local` true no
    /// syscall can happen, and `op` runs attached; else the locks and the syscall run through
    /// [`Vm::wait_once`] with the fd's row (Go `entersyscall` only around a real syscall).
    fn with_file_locks<R>(
        &mut self,
        core: &FileCore,
        span: Span,
        local: impl FnOnce(&core::FileCarry, &Option<Backing>) -> bool,
        op: impl FnOnce(&mut core::FileCarry, &mut Option<Backing>) -> R,
    ) -> Result<R, RuntimeError> {
        // LOCK ORDER: `carry` OUTER, `inner` INNER (see `FileCore::carry`). A `try_lock` never
        // waits, so the fast path cannot block attached.
        if let Ok(mut carry) = core.carry.try_lock()
            && let Ok(mut guard) = core.inner.try_lock()
            && local(&carry, &guard)
        {
            return Ok(op(&mut carry, &mut guard));
        }
        self.wait_once(WaitSpec::of_fd(core.waits), FD_WAIT, span, &[], |_| {
            let mut carry = core.carry.lock().unwrap_or_else(|e| e.into_inner());
            let mut guard = core.inner.lock().unwrap_or_else(|e| e.into_inner());
            op(&mut carry, &mut guard)
        })
    }

    /// R2 — write `data` to a file core. `File` → `write_all` on the fd (M5c: unbuffered, Go
    /// `os.File`); `Stdout`/`Stderr` →
    /// hand the RAW bytes to the [`Vm::emit_out_bytes`]/[`Vm::emit_err_bytes`] sink (`Vm.out` —
    /// NEVER a raw fd), which is byte-typed end to end, so `write_bytes(b"\xff\xfe")` is byte-exact
    /// on the console exactly as it already was on a file (W6-9). Returns the byte count on success —
    /// no backing can short-write (`write_all` / an unbounded queue).
    fn write_to_core(
        &mut self,
        core: &FileCore,
        data: &[u8],
        span: Span,
    ) -> Result<usize, WriteErr> {
        // M1.5 — a file write reaches the fd (a FIFO or a pipe blocks), so it runs with the lock
        // through the GC door. The console sinks need `&mut self`: they are written after the lock is
        // released.
        let next = match &core.stream {
            Some(tx) => self.wait_once(WaitSpec::of_fd(core.waits), FD_WAIT, span, &[], |_| {
                let guard = tx.lock().unwrap_or_else(|e| e.into_inner());
                let mut fd = guard.as_ref().ok_or(WriteErr::Closed)?.clone();
                std::io::Write::write_all(&mut fd, data)
                    .map(|()| Wrote::Done)
                    .map_err(WriteErr::of)
            }),
            None => self.with_file_locks(
                core,
                span,
                |_, g| writes_are_buffered(g),
                |carry, g| write_locked(carry, g, data),
            ),
        }
        .map_err(WriteErr::Fault)??;
        match next {
            Wrote::Done => {}
            Wrote::Stdout => self.emit_out_bytes(data),
            Wrote::Stderr => self.emit_err_bytes(data),
        }
        Ok(data.len())
    }

    /// R2 — `File` methods. A method on a closed file is a clean `Result::Err` (`read_line`: a clean
    /// fault), never a panic (the `Mutex<Option>` guarantee, mirroring `Socket`); one that the open
    /// mode does not allow gives the OS's own error.
    /// * `write(s) -> Result[int]` / `write_bytes(b) -> Result[int]` — the bytes written. The write
    ///   lands where the program has read up to, not where the fd is after a read-ahead.
    /// * `flush() -> Result[nil]`.
    /// * `read_line() -> Option[str]` — one line, trailing `\n` (and a preceding `\r`) stripped; `None`
    ///   at EOF. Matches the existing module-level `io.read_line()` shape (anti-drift). An IO error or a
    ///   non-UTF-8 file is a clean runtime FAULT pointing at `read_bytes` (Option can't carry an Err —
    ///   mirrors `read_file`'s non-UTF-8 fault).
    ///   W7-9: the non-UTF-8 fault is NON-DESTRUCTIVE — the refused line's raw bytes stay in
    ///   [`FileCore::carry`], so it is STICKY (a re-read re-faults, never skips) until `read_bytes`
    ///   drains it or `close` discards it.
    /// * `read_bytes(n) -> Result[bytes]` — at-most-`n` bytes (exactly-`n` until a short final chunk);
    ///   empty bytes = EOF; `Err` on closed/IO. `n <= 0` clamps to `Ok(b"")`. The binary + error-
    ///   distinguishing escape hatch — and the carry drain: a pending carry is served first, without
    ///   touching the fd (a carry-only short read, the `socket_read_bytes` shape).
    /// * `close() -> Result[nil]` — idempotent: take + drop the backing (the fd closes on drop),
    ///   and discard any carry. Every read arm checks `inner.is_none()` BEFORE serving the carry, so
    ///   a carry can neither leak past `close` nor resurrect after EOF.
    /// * `seek(offset, whence) -> Result[int]` / `tell() -> Result[int]` — move / report the absolute
    ///   position. A SUCCESSFUL seek discards any undecoded carry (the fd position changed, so the
    ///   carried line would name the wrong bytes); a rejected or failed seek leaves the carry alone.
    ///   `tell` reports the position of the next byte this File will serve, so a pending carry is
    ///   subtracted from the fd position.
    ///
    /// The other read path, `lines()`, is a BODIED pure-Chezzi generator over `read_line`
    /// (`std/io.chz`) — it inherits the carry and the stickiness for free.
    ///
    /// No netpoller park — file I/O blocks synchronously. M1.5 — an op that can make a syscall runs
    /// detached through [`Vm::wait_once`] (`with_file_locks`), so a slow FIFO or pipe stalls no stop
    /// of the world, and it hands its runner slot over, so the FIFO's other end runs.
    pub(super) fn file_method(
        &mut self,
        h: GcRef,
        which: FileMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let method = which.name();
        match which {
            FileMethod::Write | FileMethod::WriteBytes => {
                self.arity_err(method, args, 1, span)?;
                let data = if which == FileMethod::WriteBytes
                    && let Some(v) = args.first()
                {
                    self.collect_bytes_arg("write_bytes", *v, span)?
                } else if let Some(v) = args.first()
                    && let Some(sh) = v.as_obj()
                    && let Obj::Str(s) = self.heap.get(sh)
                {
                    s.as_bytes().to_vec()
                } else {
                    return Err(self.err("write expects a str".into(), span));
                };
                let core = self.file_core(h);
                match self.write_to_core(&core, &data, span) {
                    Ok(n) => Ok(self.sock_ok(Value::int(n as i64))),
                    Err(WriteErr::Closed) => Ok(self.sock_err("write on a closed writer")),
                    Err(WriteErr::Io(e)) => Ok(self.sock_err(e)),
                    Err(WriteErr::Fault(e)) => Err(e),
                }
            }
            FileMethod::Flush => {
                self.arity_err("flush", args, 0, span)?;
                let core = self.file_core(h);
                // An honest no-op: no backing holds bytes back (M5c: a file's writes are unbuffered,
                // Go `os.File`; a flush is not `File.Sync`).
                if self.with_file_locks(&core, span, |_, _| true, |_, g| g.is_some())? {
                    Ok(self.sock_ok(Value::nil()))
                } else {
                    Ok(self.sock_err("flush on a closed writer"))
                }
            }
            FileMethod::ReadLine => {
                self.arity_err("read_line", args, 0, span)?;
                let core = self.file_core(h);
                let outcome =
                    self.with_file_locks(&core, span, line_is_buffered, read_line_locked)?;
                match outcome {
                    Ok(Some(line)) => {
                        let sv = self.alloc_str(line);
                        Ok(self.alloc_enum("Option", "Some", &[sv]))
                    }
                    Ok(None) => Ok(self.alloc_enum("Option", "None", &[])),
                    Err(None) => Err(self.err("read_line on a closed reader".into(), span)),
                    Err(Some(e)) => Err(self.err(e, span)),
                }
            }
            FileMethod::ReadBytes => {
                self.arity_err("read_bytes", args, 1, span)?;
                let n = match args.first() {
                    Some(v) if self.is_integral(*v) => self.int_of(*v).max(0) as u64,
                    _ => return Err(self.err("read_bytes expects an int byte count".into(), span)),
                };
                let core = self.file_core(h);
                let outcome = self.with_file_locks(
                    &core,
                    span,
                    |carry, guard| bytes_are_buffered(carry, guard, n, core.waits),
                    |carry, guard| read_bytes_locked(carry, guard, n, core.waits),
                )?;
                match outcome {
                    Ok(buf) => {
                        let bv = Value::obj(self.heap.alloc(Obj::Bytes(buf.into_boxed_slice())));
                        Ok(self.sock_ok(bv))
                    }
                    Err(None) => Ok(self.sock_err("read_bytes on a closed reader")),
                    Err(Some(e)) => Ok(self.sock_err(e)),
                }
            }
            FileMethod::Seek => {
                // `whence` is a decl default (`= 0`): the binder fills it, so the arm takes both.
                self.arity_err("seek", args, 2, span)?;
                let offset = match args.first() {
                    Some(v) if self.is_integral(*v) => self.int_of(*v),
                    _ => return Err(self.err("seek expects an int offset".into(), span)),
                };
                let whence = match args.get(1) {
                    Some(v) if self.is_integral(*v) => self.int_of(*v),
                    _ => return Err(self.err("seek expects an int whence".into(), span)),
                };
                let core = self.file_core(h);
                let outcome = self.with_file_locks(
                    &core,
                    span,
                    |_, _| true,
                    move |carry, guard| match guard {
                        Some(Backing::File(reader)) => {
                            let from = match whence {
                                0 if offset >= 0 => std::io::SeekFrom::Start(offset as u64),
                                0 => return Err("seek: offset from the start must be >= 0".into()),
                                1 => std::io::SeekFrom::Current(offset),
                                2 => std::io::SeekFrom::End(offset),
                                _ => {
                                    return Err(format!(
                                        "seek: whence must be 0, 1 or 2, got {whence}"
                                    ));
                                }
                            };
                            match reader.seek(from) {
                                Ok(pos) => {
                                    // The fd position moved: a retained undecoded line would
                                    // belong to the old position and must not be served after the
                                    // seek. Only a SUCCESSFUL seek discards it; a rejected or failed
                                    // one leaves the stream (and the carry) where it was.
                                    carry.reset();
                                    Ok(pos as i64)
                                }
                                Err(e) => Err(format!("seek: {e}")),
                            }
                        }
                        Some(Backing::Stdout | Backing::Stderr) => {
                            Err(format!("seek: {}", os_error(libc::ESPIPE)))
                        }
                        None => Err("seek on a closed reader".into()),
                    },
                )?;
                match outcome {
                    Ok(pos) => Ok(self.sock_ok(Value::int(pos))),
                    Err(e) => Ok(self.sock_err(e)),
                }
            }
            FileMethod::Tell => {
                self.arity_err("tell", args, 0, span)?;
                let core = self.file_core(h);
                let outcome = self.with_file_locks(
                    &core,
                    span,
                    |_, _| true,
                    |carry, guard| match guard {
                        // A retained undecoded line was already pulled off the fd, so the next byte
                        // this File serves lies `carry.len()` bytes BEFORE `stream_position()`.
                        Some(Backing::File(reader)) => reader
                            .stream_position()
                            .map(|p| p.saturating_sub(carry.bytes.len() as u64) as i64)
                            .map_err(|e| format!("tell: {e}")),
                        Some(Backing::Stdout | Backing::Stderr) => {
                            Err(format!("tell: {}", os_error(libc::ESPIPE)))
                        }
                        None => Err("tell on a closed reader".into()),
                    },
                )?;
                match outcome {
                    Ok(pos) => Ok(self.sock_ok(Value::int(pos))),
                    Err(e) => Ok(self.sock_err(e)),
                }
            }
            FileMethod::Close => {
                self.arity_err("close", args, 0, span)?;
                let core = self.file_core(h);
                // Take + drop the backing (closing the fd). Closed is closed: the carry is discarded
                // with the fd (W7-9).
                // A read or a write that waits on the fd holds the locks: end it first (Go `os.File.Close`).
                drop(
                    core.closing
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .take(),
                );
                // M1.5 — the locks can wait for a read or a write in progress, and the drop closes the
                // fd: through the door (a FIFO close can wait on its lock). LOCK ORDER: carry first.
                self.wait_once(WaitSpec::of_fd(core.waits), FD_WAIT, span, &[], |_| {
                    let mut carry = core.carry.lock().unwrap_or_else(|e| e.into_inner());
                    close_slot(&core.inner);
                    carry.reset();
                    if let Some(tx) = &core.stream {
                        close_slot(tx);
                    }
                })?;
                Ok(self.sock_ok(Value::nil()))
            }
        }
    }

    /// R2 — dispatch the `std.io` openers/handles `invoke_native` intercepts on their
    /// [`crate::native::Kind::InterceptIo`] registry entry. Each
    /// allocates a heap `File` handle over an `Arc`'d core (a pure off-heap native cannot), mirroring
    /// `std.net`'s `connect`/`listen`.
    pub(super) fn io_native(
        &mut self,
        op: crate::native::IoOp,
        args: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        use crate::native::IoOp;
        // W7-8 — the path-taking openers are the `_`-prefixed INTERNAL byte seam (`_create`/`_append`/
        // `_open`/`_open_rw`); the public names are `PathLike` wrappers in `std/io.chz`.
        match op {
            IoOp::Create => self.io_open(
                "create",
                |m| m.write(true).create(true).truncate(true),
                false,
                &args,
                span,
            ),
            IoOp::Append => self.io_open(
                "append",
                |m| m.append(true).create(true),
                false,
                &args,
                span,
            ),
            IoOp::Open => self.io_open("open", |m| m.read(true), false, &args, span),
            IoOp::OpenRw => {
                self.io_open("open_rw", |m| m.read(true).write(true), true, &args, span)
            }
            // A FRESH handle per call, routing through the `Vm::emit_out`/`emit_err` sinks. NOT a
            // `Result` (opening a stream can't fail).
            IoOp::Stdout => Ok(self.alloc_file(Backing::Stdout, None, None)),
            IoOp::Stderr => Ok(self.alloc_file(Backing::Stderr, None, None)),
        }
    }

    /// R2 — the file openers: `io.<verb>(path)` opens the raw path bytes with `mode`. Returns
    /// `Ok(File)` or a clean `Err` (perms, missing file or dir). `rw`: `mode` allows both directions.
    fn io_open(
        &mut self,
        verb: &str,
        mode: fn(&mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions,
        rw: bool,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        // W7-8 — the opener's path arg is RAW `bytes` now (the public `PathLike` wrapper in
        // `std/io.chz` calls `p.as_path()` first), so a non-UTF-8 filename opens byte-exactly.
        let path = if let Some(v) = args.first()
            && let Some(sh) = v.as_obj()
            && let Obj::Bytes(b) = self.heap.get(sh)
        {
            crate::native::fs::bytes_path(b)
        } else {
            return Err(self.err(format!("io.{verb} expects a path"), span));
        };
        // M1.5 — an open blocks (a FIFO waits for its other end): it and the directory probe run
        // through the door; the handle is allocated after it.
        let waits = self.wait_door(&[], |_| path_waits(&path));
        let opened = self.wait_once(
            WaitSpec::of_fd(waits),
            FD_WAIT,
            span,
            &[],
            |_| -> std::io::Result<(FileFd, Option<std::io::PipeWriter>)> {
                let f = mode(&mut std::fs::OpenOptions::new()).open(&path)?;
                // A read-only open SUCCEEDS on a directory (Linux), which deferred the real failure to
                // every subsequent read. Reject at the call like `io.read_file` does (Python
                // `open(dir)` → IsADirectoryError). The error comes from a real 1-byte read, so it is
                // the OS's own wording — the same string `io.read_file(dir)` already produces
                // ("Is a directory (os error 21)"), not a second spelling of the same condition.
                if f.metadata().is_ok_and(|m| m.is_dir()) {
                    std::io::Read::read(&mut &f, &mut [0u8; 1])?;
                    return Err(std::io::ErrorKind::IsADirectory.into());
                }
                Ok(if waits {
                    let (fd, closing) = FileFd::waiting(f)?;
                    (fd, Some(closing))
                } else {
                    (FileFd::regular(f), None)
                })
            },
        )?;
        match opened {
            Ok((fd, closing)) => {
                let stream = (rw && fd.is_stream()).then(|| Mutex::new(Some(fd.clone())));
                let backing = Backing::File(std::io::BufReader::new(fd));
                let v = self.alloc_file(backing, closing, stream);
                Ok(self.sock_ok(v))
            }
            Err(e) => Ok(self.sock_err(format!("{}: {e}", path.display()))),
        }
    }

    /// A new `File` handle over `backing`.
    fn alloc_file(
        &mut self,
        backing: Backing,
        closing: Option<std::io::PipeWriter>,
        stream: Option<Mutex<Option<FileFd>>>,
    ) -> Value {
        let core = Arc::new(FileCore {
            inner: Mutex::new(Some(backing)),
            key: core::next_poll_key(),
            waits: closing.is_some(),
            stream,
            closing: Mutex::new(closing),
            carry: Mutex::new(core::FileCarry::default()),
        });
        Value::obj(self.heap.alloc(Obj::File(core)))
    }
}

/// Can a syscall on the file at `path` wait without end: is it a FIFO, a socket or a device? A
/// regular file, a directory and a path that does not exist yet answer at once.
fn path_waits(path: &std::path::Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| !m.is_file() && !m.is_dir())
}

/// Close an I/O handle's `inner` slot: take its backing out under the lock, then drop it (a file
/// closes) after the lock is released. M3.0a C7 — so a thread holds the
/// lock for long only for an op on an OPEN slot, which is what a render that cannot wait reads
/// (`io_state_now`, `vm/display.rs`): a drop's close can block on a FIFO.
pub(super) fn close_slot<T>(inner: &std::sync::Mutex<Option<T>>) {
    let backing = inner.lock().unwrap_or_else(|e| e.into_inner()).take();
    drop(backing);
}

/// Is `read_line` served with no syscall: a closed reader, a carry, or a whole line in the buffer?
fn line_is_buffered(carry: &core::FileCarry, guard: &Option<Backing>) -> bool {
    match guard {
        Some(Backing::Stdout | Backing::Stderr) | None => true,
        Some(Backing::File(br)) => {
            carry.io_err.is_some() || !carry.bytes.is_empty() || br.buffer().contains(&b'\n')
        }
    }
}

/// Is `read_bytes(n)` served with no syscall: a closed reader, a carry, or `n` buffered bytes?
/// Any buffered byte is enough on a file that can wait (`waits`), which gives what is there.
fn bytes_are_buffered(
    carry: &core::FileCarry,
    guard: &Option<Backing>,
    n: u64,
    waits: bool,
) -> bool {
    match guard {
        Some(Backing::Stdout | Backing::Stderr) | None => true,
        Some(Backing::File(br)) => {
            let held = br.buffer().len() as u64;
            !carry.bytes.is_empty() || held >= n || (waits && held > 0)
        }
    }
}

const NOT_UTF8: &str = "stream did not contain valid UTF-8";

/// The text of a `read_line` fault that kept the line's bytes in the carry.
fn retained(e: &str) -> String {
    format!("{e} — read binary files with File.read_bytes")
}

/// The OS's own text for `errno`: what a console stream, which has no fd here, answers for an op its
/// fd would refuse.
fn os_error(errno: i32) -> String {
    std::io::Error::from_raw_os_error(errno).to_string()
}

/// `File.read_line` under the core's two locks. `Err(None)`: the file is closed.
fn read_line_locked(
    carry: &mut core::FileCarry,
    guard: &mut Option<Backing>,
) -> Result<Option<String>, Option<String>> {
    use std::io::BufRead;
    match guard.as_mut() {
        None => Err(None), // closed (checked BEFORE the carry is served)
        // W7-9: the carry left by a failed READ is the truncated head of a line, so
        // it re-faults until drained. Decoding it into a line would present a
        // fragment as a whole record — a silent lie in place of the silent loss.
        Some(_) if let Some(e) = &carry.io_err => Err(Some(retained(e))),
        // A carry left by a failed DECODE is re-decoded IN PLACE — moving it out to
        // a `Vec` would memmove the whole (file-sized) buffer on every probe of the
        // documented drain-and-retry loop. `make_contiguous` pays that once.
        Some(_) if !carry.bytes.is_empty() => {
            match std::str::from_utf8(carry.bytes.make_contiguous()) {
                Ok(s) => {
                    let line = strip_eol(s).to_string();
                    carry.reset();
                    Ok(Some(line))
                }
                Err(_) => Err(Some(retained(NOT_UTF8))),
            }
        }
        Some(Backing::Stdout | Backing::Stderr) => Err(Some(os_error(libc::EBADF))),
        Some(Backing::File(br)) => {
            // W7-9: read RAW. `BufRead::read_line(&mut String)` consumes the line off
            // the reader and then errs with the bytes already dropped — the decode has
            // to happen where the bytes can still be retained.
            let mut buf: Vec<u8> = Vec::new();
            match br.read_until(b'\n', &mut buf) {
                Ok(0) => Ok(None), // EOF
                Ok(_) => match String::from_utf8(buf) {
                    Ok(line) => Ok(Some(strip_eol(&line).to_string())),
                    Err(e) => {
                        // Retain the raw line, terminator included: `read_bytes`
                        // hands it back byte-exactly.
                        carry.bytes = e.into_bytes().into();
                        Err(Some(retained(NOT_UTF8)))
                    }
                },
                Err(e) if is_closed(&e) => Err(None),
                Err(e) => {
                    // An IO error mid-line is NOT empty-handed: `read_until`
                    // documents that everything it read before the error is left in
                    // `buf`, and those bytes are already off the `BufReader`.
                    // Dropping them is the same silent loss W7-9 exists to kill, so
                    // they go in the carry too — flagged, so the truncated head is
                    // recoverable via `read_bytes` but never served as a line. With no bytes there is
                    // nothing to recover: the next call asks the fd again.
                    let e = e.to_string();
                    if buf.is_empty() {
                        return Err(Some(e));
                    }
                    carry.bytes = buf.into();
                    let text = retained(&e);
                    carry.io_err = Some(e);
                    Err(Some(text))
                }
            }
        }
    }
}

/// `File.read_bytes(n)` under the core's two locks. `Err(None)`: the file is closed. A file on disk
/// gives `n` bytes unless it ends first; a FIFO or a device (`waits`, [`FileCore::waits`]) gives what
/// is there, as a socket and a child's pipe do.
fn read_bytes_locked(
    carry: &mut core::FileCarry,
    guard: &mut Option<Backing>,
    n: u64,
    waits: bool,
) -> Result<Vec<u8>, Option<String>> {
    use std::io::Read;
    match guard.as_mut() {
        None => Err(None), // closed (checked BEFORE the carry is served)
        // W7-9: a pending carry is drained FIRST and the fd is not touched — a
        // carry-only SHORT read ("at most n" licenses it), byte-identical to
        // `socket_read_bytes`. `n <= 0` still clamps to `Ok(b"")` here, exactly as it
        // does off the fd — that is the documented clamp, not an EOF claim.
        Some(_) if !carry.bytes.is_empty() => {
            let take = (n as usize).min(carry.bytes.len());
            let out = carry.bytes.drain(..take).collect::<Vec<u8>>();
            if carry.bytes.is_empty() {
                carry.reset(); // release the (file-sized) buffer, clear the IO flag
            }
            Ok(out)
        }
        Some(Backing::Stdout | Backing::Stderr) => Err(Some(os_error(libc::EBADF))),
        Some(Backing::File(br)) if waits => {
            let take = n.min(child::MAX_ONE_READ as u64) as usize;
            child::read_some(br, take).map_err(|e| (!is_closed(&e)).then(|| e.to_string()))
        }
        Some(Backing::File(br)) => {
            let mut buf = Vec::new();
            match br.take(n).read_to_end(&mut buf) {
                Ok(_) => Ok(buf),
                Err(e) => Err(Some(e.to_string())),
            }
        }
    }
}

/// A write of `data` to a file core under its locks: what is left to do once they are released.
fn write_locked(
    carry: &mut core::FileCarry,
    guard: &mut Option<Backing>,
    data: &[u8],
) -> Result<Wrote, WriteErr> {
    let Some(backing) = guard.as_mut() else {
        return Err(WriteErr::Closed);
    };
    Ok(match backing {
        Backing::File(br) => {
            use std::io::Write;
            // The fd is ahead of the program by what the reads buffered and a refused line kept: move
            // it back to the position `tell` reports, so the write lands there (Go's `os.File`, which
            // reads nothing ahead).
            let kept = carry.bytes.len() as i64;
            if kept > 0 || !br.buffer().is_empty() {
                br.seek(std::io::SeekFrom::Current(-kept))
                    .map_err(|e| WriteErr::Io(e.to_string()))?;
                carry.reset();
            }
            br.get_mut().write_all(data).map_err(WriteErr::of)?;
            Wrote::Done
        }
        Backing::Stdout => Wrote::Stdout,
        Backing::Stderr => Wrote::Stderr,
    })
}

/// Does a write stay off the fd: a closed core, or a console sink? A file write always
/// reaches the fd.
fn writes_are_buffered(guard: &Option<Backing>) -> bool {
    match guard {
        Some(Backing::File(_)) => false,
        Some(Backing::Stdout | Backing::Stderr) | None => true,
    }
}
