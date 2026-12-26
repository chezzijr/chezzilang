//! `std.io` — native I/O (M6c): line output, stdin, whole-string file read/write.
//!
//! Whole-file I/O reads/writes files whole — as `str` (`read_file`/`write_file`, UTF-8) or raw `bytes`
//! (`read_bytes`/`write_bytes`, R1). R2 adds the `File` handle for line/chunk streaming:
//! the openers `create`/`append`/`open`/`open_rw` and the console streams `stdout`/`stderr`. They allocate a
//! heap handle over an `Arc`'d core, so they are ENGINE-INTERCEPTED in `Vm::invoke_native` (their
//! registry entry carries [`super::Kind::InterceptIo`] — note the `_append` opener collides with
//! `fs._append`'s bare NAME, which is exactly why the kind lives on the entry) and their
//! `intercepted` placeholder below never runs. Errors come back as `Result` values (the engine lowers
//! `NativeRet::Err` to `Err(msg)`), never panics.

use super::{Host, HostError, IoOp, Kind, NativeFn, NativeRet, expect_args};
use std::io::Read;

/// Upper bound on `read_file` input, so a huge or unbounded file (`/dev/zero`, a multi-GB log)
/// returns a clean error instead of exhausting memory — mirroring `range`'s length cap.
const MAX_READ_FILE_BYTES: u64 = 64 * 1024 * 1024;

fn print(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "print", 1)?;
    let s = h.arg_str(0)?;
    // ONE host write (body + newline): under the streaming CLI that is one locked write → the line
    // is atomic across tasks. Byte-identical under the buffered sink.
    h.write_stdout(&format!("{s}\n"));
    Ok(NativeRet::Nil)
}

fn eprint(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "eprint", 1)?;
    let s = h.arg_str(0)?;
    h.write_stderr(&format!("{s}\n"));
    Ok(NativeRet::Nil)
}

fn read_line(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read_line", 0)?;
    match h.read_line()? {
        Some(line) => Ok(NativeRet::Some(Box::new(NativeRet::Str(line)))),
        None => Ok(NativeRet::None),
    }
}

/// `read_all()` — drain ALL remaining stdin to EOF as one `str` (Python's `sys.stdin.read()`); `""`
/// at a clean EOF. Shares the ONE stdin source with `read_line`, so it inherits shared-stdin task
/// behavior. Non-UTF-8 stdin is a fault, not a `Result`; `io.stdin()` reads any byte.
fn read_all(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read_all", 0)?;
    Ok(NativeRet::Str(h.read_all()?))
}

/// `read_char()` — read one Unicode scalar as a 1-char `str` (Chezzi has no `char` scalar); `None` at
/// a clean EOF, a fault on a partial/invalid UTF-8 sequence. Sibling of `read_line` (same source).
fn read_char(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read_char", 0)?;
    match h.read_char()? {
        Some(c) => Ok(NativeRet::Some(Box::new(NativeRet::Str(c)))),
        None => Ok(NativeRet::None),
    }
}

/// `_read_stdin(n)` — the `read_bytes` of `io.stdin()`: up to `n` raw bytes of the source `read_line`
/// reads, empty at EOF. A read error is an `Err`: the caller is a `Reader`.
fn read_stdin(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_read_stdin", 1)?;
    let n = h.arg_int(0)?.max(0) as usize;
    Ok(match h.read_bytes(n) {
        Ok(b) => NativeRet::Ok(Box::new(NativeRet::Bytes(b))),
        Err(e) => NativeRet::Err(e.message),
    })
}

/// `_buffered_line()` — a line of stdin that is in the buffer already, or `None`: what lets
/// `io.stdin().lines()` skip the wait of `read_line` (a hand-over of the worker) for most lines.
fn buffered_line(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_buffered_line", 0)?;
    Ok(match h.buffered_line() {
        Some(line) => NativeRet::Some(Box::new(NativeRet::Str(line))),
        None => NativeRet::None,
    })
}

/// `_index_byte(data, byte, start)` — the index of the first `byte` in `data` at or after `start`, or
/// -1: the line search of `io.BufReader`.
fn index_byte(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_index_byte", 3)?;
    let data = h.arg_bytes(0)?;
    let byte = h.arg_int(1)?;
    let start = h.arg_int(2)?.max(0) as usize;
    let at = data
        .iter()
        .skip(start)
        .position(|b| i64::from(*b) == byte)
        .map_or(-1, |i| (start + i) as i64);
    Ok(NativeRet::Int(at))
}

/// Flush this process's stdout. Effectively a no-op in both sinks — the captured sink has nothing to
/// flush, and the streaming CLI's stdout is UNBUFFERED (its writer thread flushes every message, see
/// `vm::stream`). It stays because it is the portable idiom, and it must NEVER wait on stdout's
/// consumer: a fiber blocked on a stalled reader pins a core worker (the D5 invariant).
fn flush(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "flush", 0)?;
    h.flush_stdout();
    Ok(NativeRet::Nil)
}

/// TTY detection (gaps §6) — query the REAL process fd via `std::io::IsTerminal`, so a CLI can
/// colorize only when its output is a terminal (not piped/redirected). Environment queries, not VM
/// sink queries, so the result doesn't depend on worker count. `is_terminal()` reads the REAL OS fd (libtest's
/// capture only redirects the print macros thread-locally, not fd 0/1/2), so the value reflects how
/// this process's fds were wired at launch — a pipe/redirect → false, an attached terminal → true.
fn isatty(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "isatty", 0)?;
    use std::io::IsTerminal;
    Ok(NativeRet::Bool(std::io::stdout().is_terminal()))
}

fn isatty_stdin(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "isatty_stdin", 0)?;
    use std::io::IsTerminal;
    Ok(NativeRet::Bool(std::io::stdin().is_terminal()))
}

fn isatty_stderr(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "isatty_stderr", 0)?;
    use std::io::IsTerminal;
    Ok(NativeRet::Bool(std::io::stderr().is_terminal()))
}

/// `input(prompt)` — write the prompt with NO trailing newline, flush, then read one line. Returns
/// exactly what `read_line` returns: `Some(line)` (newline stripped), `None` at EOF.
fn input(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "input", 1)?;
    let prompt = h.arg_str(0)?;
    h.write_stdout(&prompt);
    h.flush_stdout();
    match h.read_line()? {
        Some(line) => Ok(NativeRet::Some(Box::new(NativeRet::Str(line)))),
        None => Ok(NativeRet::None),
    }
}

fn read_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read_file", 1)?;
    // W7-8 — the path is RAW OS bytes; only the error TEXT is lossily rendered (`Path::display()`).
    let path = crate::native::fs::arg_path(h, 0)?;
    let shown = path.display();
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => return Ok(NativeRet::Err(format!("{shown}: {e}"))),
    };
    // Read at most the cap + 1 byte: if we got more than the cap, the file is over-limit.
    let mut buf = String::new();
    match file.take(MAX_READ_FILE_BYTES + 1).read_to_string(&mut buf) {
        Ok(_) if buf.len() as u64 > MAX_READ_FILE_BYTES => Ok(NativeRet::Err(format!(
            "{shown}: file exceeds the {MAX_READ_FILE_BYTES}-byte read limit"
        ))),
        Ok(_) => Ok(NativeRet::Ok(Box::new(NativeRet::Str(buf)))),
        // R1 — a non-UTF-8 file is not a mystery I/O error: point at the binary reader.
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Ok(NativeRet::Err(format!(
            "{shown}: {e} — use io.read_bytes for binary files"
        ))),
        Err(e) => Ok(NativeRet::Err(format!("{shown}: {e}"))),
    }
}

/// R1 — read a file as raw `bytes` (the binary twin of `read_file`, which decodes UTF-8 and so hard-
/// fails on any binary file). Same `MAX_READ_FILE_BYTES` read cap.
fn read_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "read_bytes", 1)?;
    let path = crate::native::fs::arg_path(h, 0)?;
    let shown = path.display();
    let file = match std::fs::File::open(&path) {
        Ok(f) => f,
        Err(e) => return Ok(NativeRet::Err(format!("{shown}: {e}"))),
    };
    let mut buf = Vec::new();
    match file.take(MAX_READ_FILE_BYTES + 1).read_to_end(&mut buf) {
        Ok(_) if buf.len() as u64 > MAX_READ_FILE_BYTES => Ok(NativeRet::Err(format!(
            "{shown}: file exceeds the {MAX_READ_FILE_BYTES}-byte read limit"
        ))),
        Ok(_) => Ok(NativeRet::Ok(Box::new(NativeRet::Bytes(buf)))),
        Err(e) => Ok(NativeRet::Err(format!("{shown}: {e}"))),
    }
}

/// R1 — write raw `bytes` to a file. No size cap, matching `write_file` (the cap
/// is read-side only: the writer already holds the data in memory).
fn write_bytes(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "write_bytes", 2)?;
    let path = crate::native::fs::arg_path(h, 0)?;
    let data = h.arg_bytes(1)?;
    match std::fs::write(&path, &data) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", path.display()))),
    }
}

fn write_file(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "write_file", 2)?;
    let path = crate::native::fs::arg_path(h, 0)?;
    let contents = h.arg_str(1)?;
    match std::fs::write(&path, &contents) {
        Ok(()) => Ok(NativeRet::Ok(Box::new(NativeRet::Nil))),
        Err(e) => Ok(NativeRet::Err(format!("{}: {e}", path.display()))),
    }
}

/// R2/R2b — placeholder for an engine-intercepted File opener/handle (`create`/`append`/
/// `open`/`open_rw`/`stdout`/`stderr`): `Vm::invoke_native` handles these directly (they allocate a
/// heap `File` handle over an `Arc`'d core), keying on their [`Kind::InterceptIo`] registry
/// entry, so the body must never run.
pub fn intercepted(_h: &mut dyn Host) -> Result<NativeRet, HostError> {
    Err(HostError {
        message:
            "std.io File openers are handled by the engine and must not run as off-heap natives"
                .into(),
    })
}

/// Callable members. `(name, fn, kind)`. The four file seams are [`Kind::Blocking`] (dirty-pool
/// offload); the seven File openers/handles are [`Kind::InterceptIo`] — the engine runs them
/// itself and their shared `intercepted` placeholder never executes; the five stdin readers
/// (`read_line`/`read_all`/`read_char`/`_read_stdin`/`input`) are [`Kind::HostWait`] (TICKET-151 — they touch host
/// stdio so they run inline, and the engine demotes the worker around the wait); the rest touch host
/// stdio and run inline.
pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[
    ("print", print, Kind::Inline),
    ("eprint", eprint, Kind::Inline),
    ("read_line", read_line, Kind::HostWait),
    ("read_all", read_all, Kind::HostWait),
    ("read_char", read_char, Kind::HostWait),
    ("_read_stdin", read_stdin, Kind::HostWait),
    ("_buffered_line", buffered_line, Kind::Inline),
    ("_index_byte", index_byte, Kind::Inline),
    ("flush", flush, Kind::Inline),
    ("isatty", isatty, Kind::Inline),
    ("isatty_stdin", isatty_stdin, Kind::Inline),
    ("isatty_stderr", isatty_stderr, Kind::Inline),
    ("input", input, Kind::HostWait),
    ("_read_file", read_file, Kind::Blocking),
    ("_write_file", write_file, Kind::Blocking),
    ("_read_bytes", read_bytes, Kind::Blocking),
    ("_write_bytes", write_bytes, Kind::Blocking),
    ("_create", intercepted, Kind::InterceptIo(IoOp::Create)),
    ("_append", intercepted, Kind::InterceptIo(IoOp::Append)),
    ("stdout", intercepted, Kind::InterceptIo(IoOp::Stdout)),
    ("stderr", intercepted, Kind::InterceptIo(IoOp::Stderr)),
    ("_open", intercepted, Kind::InterceptIo(IoOp::Open)),
    ("_open_rw", intercepted, Kind::InterceptIo(IoOp::OpenRw)),
];
