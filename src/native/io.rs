//! `std.io` — native I/O (M6c): line output and stdin.
//!
//! A `File` is Chezzi code (`std/io.chz`) over an fd ([`super::fd`]).
//! Errors come back as `Result` values (the engine lowers
//! `NativeRet::Err` to `Err(msg)`), never panics.

use super::{Host, HostError, Kind, NativeFn, NativeRet, expect_args};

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
    let byte = h.arg_int(1)?;
    let start = h.arg_int(2)?.max(0) as usize;
    let mut at = -1;
    h.with_bytes(0, &mut |data| {
        let found = data.iter().skip(start).position(|b| i64::from(*b) == byte);
        at = found.map_or(-1, |i| (start + i) as i64);
    })?;
    Ok(NativeRet::Int(at))
}

/// `_last_index_byte(data, byte, start, end)` — the index of the last `byte` in `data[start..end]`, or
/// -1: the end of the block of whole lines that `io.BufReader` decodes at once.
fn last_index_byte(h: &mut dyn Host) -> Result<NativeRet, HostError> {
    expect_args(h, "_last_index_byte", 4)?;
    let byte = h.arg_int(1)?;
    let start = h.arg_int(2)?.max(0) as usize;
    let end = h.arg_int(3)?.max(0) as usize;
    let mut at = -1;
    h.with_bytes(0, &mut |data| {
        let block = data.get(start..end.min(data.len())).unwrap_or(&[]);
        let found = block.iter().rposition(|b| i64::from(*b) == byte);
        at = found.map_or(-1, |i| (start + i) as i64);
    })?;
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

/// Callable members. `(name, fn, kind)`. The five stdin readers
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
    ("_last_index_byte", last_index_byte, Kind::Inline),
    ("flush", flush, Kind::Inline),
    ("isatty", isatty, Kind::Inline),
    ("isatty_stdin", isatty_stdin, Kind::Inline),
    ("isatty_stderr", isatty_stderr, Kind::Inline),
    ("input", input, Kind::HostWait),
];
