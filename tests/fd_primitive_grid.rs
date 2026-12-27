//! `std._fd`, the native part of a file: an opaque `Fd` and the free functions on it. One cell is one
//! program at one worker count. The behaviour is Go's `os.File` over the same syscalls: a disk file
//! gives all of `n`, a FIFO gives what is there, a `Close` ends a `Read` that waits, and an fd that
//! nobody holds is closed by a collection. A UDP `recv_from` with no datagram parks its task on the
//! netpoller from every kind of call site, and waits in place under a host frame.
//!
//! Each run is its own process and must exit 0 with its golden stdout within [`LIMIT`]. A run that
//! outlives the bound is killed and FAILS. It is never retried.

#[path = "support/grid_tests.rs"]
#[macro_use]
mod grid_tests;

use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The bound on one run. A fixed run ends in well under 1 s in a debug build.
const LIMIT: Duration = Duration::from_secs(60);

const PRELUDE: &str = "import std._fd
import std.fs
import std.io
import std.time

fn text(r: bytes!) -> str {
    match r {
        ?b { return \"{b}\" }
        !e { return \"!\" + e.error() }
    }
}

fn num(r: int!) -> str {
    match r {
        ?n { return \"{n}\" }
        !e { return \"!\" + e.error() }
    }
}

fn read_into(fd: _fd.Fd, out: Channel[str]) {
    out.send(text(_fd.read(fd, 10)))
}

fn msg(r: (bytes, str)!) -> str {
    match r {
        ?(data, _) { return \"{data}\" }
        !e { return \"!\" + e.error() }
    }
}

fn port(fd: _fd.Fd) -> str { return _fd.local_addr(fd).unwrap() }

fn send_after(ms: int, fd: _fd.Fd, text: str) {
    time.sleep_ms(ms)
    _fd.send_to(fd, text.encode(), port(fd)).unwrap()
}

fn write_into(fd: _fd.Fd, out: Channel[str]) {
    out.send(num(_fd.write(fd, \"x\".repeat(1000000).encode())))
}
";

/// The program of `kind` and its golden stdout.
fn source(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "disk" => (
            "fd := _fd.open(b\"@FILE@\", _fd.CREATE).unwrap()
print(num(_fd.write(fd, b\"hello world\")), text(_fd.read(fd, 1)))
_fd.close(fd)
fd = _fd.open(b\"@FILE@\", _fd.APPEND).unwrap()
print(num(_fd.write(fd, b\"!\")))
_fd.close(fd)
fd = _fd.open(b\"@FILE@\", _fd.READ_WRITE).unwrap()
print(text(_fd.read(fd, 5)), num(_fd.write(fd, b\"XX\")), num(_fd.seek(fd, 0, 1)))
print(text(_fd.read(fd, 100)), text(_fd.read(fd, 100)), num(_fd.seek(fd, -4, 2)))
print(text(_fd.read(fd, 100)), num(_fd.seek(fd, 0, 7)), num(_fd.seek(fd, -1, 0)))
_fd.close(fd)
fd = _fd.open(b\"@FILE@\", _fd.READ).unwrap()
print(text(_fd.read(fd, 100)), num(_fd.write(fd, b\"no\")))
_fd.close(fd)
",
            "11 !Bad file descriptor (os error 9)\n\
             1\n\
             b'hello' 2 7\n\
             b'orld!' b'' 8\n\
             b'rld!' !whence must be 0, 1 or 2, got 7 !offset from the start must be >= 0\n\
             b'helloXXorld!' !Bad file descriptor (os error 9)\n",
        ),
        "closed" => (
            "fd := _fd.open(b\"@FILE@\", _fd.CREATE).unwrap()
other := _fd.open(b\"@FILE@\", _fd.READ).unwrap()
print(fd, _fd.is_open(fd), fd == fd, fd == other)
_fd.close(fd)
_fd.close(fd)
print(fd, _fd.is_open(fd), _fd.is_open(other))
print(text(_fd.read(fd, 1)), num(_fd.write(fd, b\"x\")), num(_fd.seek(fd, 0, 0)))
",
            "Fd(open) true true false\n\
             Fd(closed) false true\n\
             !file already closed !file already closed !file already closed\n",
        ),
        "no_open" => (
            "match _fd.open(b\"@DIR@/none\", _fd.READ) {
    ?_ { print(\"opened\") }
    !e { print(e.error()) }
}
match _fd.open(b\"@DIR@\", _fd.READ) {
    ?_ { print(\"opened\") }
    !e { print(e.error()) }
}
",
            "@DIR@/none: No such file or directory (os error 2)\n\
             @DIR@: Is a directory (os error 21)\n",
        ),
        // The two facts of an fd, fixed at the open.
        "facts" => (
            "fn facts(fd: _fd.Fd) -> str { return \"{_fd.waits(fd)} {_fd.has_position(fd)}\" }
print(\"disk\", facts(_fd.open(b\"@FILE@\", _fd.CREATE).unwrap()))
print(\"fifo\", facts(_fd.open(b\"@FIFO@\", _fd.READ_WRITE).unwrap()))
print(\"device\", facts(_fd.open(b\"/dev/null\", _fd.READ).unwrap()))
print(\"console\", facts(_fd.console(1)), num(_fd.seek(_fd.console(2), 0, 1)))
",
            "disk false true\n\
             fifo true false\n\
             device true true\n\
             console false false !Illegal seek (os error 29)\n",
        ),
        // A console fd writes through the program's own stdout, so its order with `print` holds.
        "console" => (
            "out := _fd.console(1)
print(\"one\")
print(num(_fd.write(out, b\"two\\n\")), text(_fd.read(out, 1)))
_fd.close(out)
print(num(_fd.write(out, b\"never\\n\")))
",
            "one\ntwo\n4 !Bad file descriptor (os error 9)\n!file already closed\n",
        ),
        // The read waits for the byte that the sibling sends after it ran.
        "sibling" => (
            "fd := _fd.open(b\"@FIFO@\", _fd.READ_WRITE).unwrap()
out := Channel[str](1)
parallel {
    spawn read_into(fd, out)
    spawn {
        time.sleep_ms(50)
        print(\"sibling runs\", num(_fd.write(fd, b\"ping\")))
    }
}
print(out.recv())
",
            "sibling runs 4\nb'ping'\n",
        ),
        "close_ends" => (
            "keep := _fd.open(b\"@FIFO@\", _fd.READ_WRITE).unwrap()
for op in [read_into, write_into] {
    fd := _fd.open(b\"@FIFO@\", _fd.READ_WRITE).unwrap()
    out := Channel[str](1)
    parallel {
        spawn op(fd, out)
        spawn {
            time.sleep_ms(50)
            _fd.close(fd)
        }
    }
    print(out.recv())
}
_fd.close(keep)
",
            "!file already closed\n!file already closed\n",
        ),
        // Runs under `CHEZZI_GC_STRESS=1`.
        "dropped" => (
            "fn count() -> int { return fs.list_dir(\"/proc/self/fd\").unwrap().len() }
fn leave() { _ := _fd.open(b\"@FILE@\", _fd.CREATE).unwrap() }
kept := _fd.open(b\"@FILE@\", _fd.CREATE).unwrap()
before := count()
for _ in 0..20 { leave() }
junk := 0
for i in 0..200 { junk += [i, i].len() }
print(count() - before < 3, kept)
",
            "true Fd(open)\n",
        ),
        // `File` is a plain struct: it satisfies what the native handle did.
        "file_protocols" => (
            "import Eq from std.cmp
import StructuralEq from std.concurrency
import Reader, Writer from std.io
import Stringable from std.string
fn eq[T: Eq](a: T, b: T) -> bool { return a.eq(b) }
fn same[T: Eq + StructuralEq](a: T, b: T) -> bool { return a == b }
fn shown[T: Stringable](a: T) -> str { return a.str() }
fn rw[T: Reader + Writer](a: T) -> T { return a }
fn any(a: Any) -> str { return \"{a}\" }
f := io.create(\"@FILE@\").unwrap()
g := io.create(\"@FILE@\").unwrap()
print(eq(f, f), eq(f, g), same(f, f), same(f, g), shown(rw(f)), any(f))
",
            "true false true false File(open) File(open)\n",
        ),
        "udp" => (
            "a := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
b := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
print(a, a == a, a == b, _fd.waits(a), _fd.has_position(a), port(a).starts_with(\"127.0.0.1:\"))
print(num(_fd.send_to(a, b\"hello\", port(b))), num(_fd.send_to(a, b\"x\", \"localhost:1\")))
data, peer := _fd.recv_from(b, 3, -1).unwrap()
print(data, peer == port(a), msg(_fd.recv_from(b, 9, 0)))
print(text(_fd.read(a, 1)), num(_fd.write(a, b\"x\")), num(_fd.seek(a, 0, 0)))
_fd.close(a)
_fd.close(a)
print(a, msg(_fd.recv_from(a, 1, -1)), num(_fd.send_to(a, b\"x\", \"localhost:1\")), _fd.local_addr(a))
print(msg(_fd.recv_from(_fd.console(1), 1, 0)))
match _fd.udp_bind(\"nope\") {
    ?_ { print(\"bound\") }
    !e { print(e.error()) }
}
",
            "Fd(open) true false false false true\n\
             5 -1\n\
             b'hel' true !timeout\n\
             !Operation not supported (os error 95) !Operation not supported (os error 95) \
             !Illegal seek (os error 29)\n\
             Fd(closed) !recv_from on a closed socket !send_to on a closed socket \
             !local_addr on a closed socket\n\
             !Socket operation on non-socket (os error 88)\n\
             nope: invalid socket address\n",
        ),
        // The receiver parks: at one worker the sender runs only then. One cell per call site.
        "udp_sites" => (
            "import Iterator from std.iter
s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
fn direct(s: _fd.Fd) -> str { return msg(_fd.recv_from(s, 10, -1)) }
fn value(s: _fd.Fd) -> str {
    f := _fd.recv_from
    left := \"kept\"
    return left + msg(f(s, 10, -1)) + left
}
fn mapped(s: _fd.Fd) -> str { return \"{[1, 2].map(fn(i): msg(_fd.recv_from(s, 10, -1)) + i.str())}\" }
fn deferred(s: _fd.Fd) -> str {
    out := Channel[str](1)
    fn body() {
        defer { out.send(msg(_fd.recv_from(s, 10, -1))) }
    }
    body()
    return out.recv().unwrap()
}
fn gen(s: _fd.Fd) -> Iterator[str] {
    yield \"first\"
    yield msg(_fd.recv_from(s, 10, -1))
}
fn generated(s: _fd.Fd) -> str { return \"{[x for x in gen(s)]}\" }
fn twice(s: _fd.Fd) -> str {
    return msg(_fd.recv_from(s, 10, -1)) + msg(_fd.recv_from(s, 10, 5000))
}
for f in [direct, value, mapped, deferred, generated, twice] {
    parallel {
        spawn { print(f(s)) }
        spawn {
            send_after(30, s, \"a\")
            send_after(30, s, \"b\")
        }
    }
    _ := _fd.recv_from(s, 10, 0)
}
",
            "b'a'\nkeptb'a'kept\n[\"b'a'1\", \"b'b'2\"]\nb'a'\n['first', \"b'a'\"]\nb'a'b'b'\n",
        ),
        // The sibling takes each datagram before the parked task runs again: a wake with no data must
        // not start the limit again.
        "udp_timeout" => (
            "s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
start := time.monotonic()
print(msg(_fd.recv_from(s, 10, 60)), time.monotonic() - start >= 0.055)
took := Channel[int](1)
stop := Channel[()]()
parallel {
    spawn {
        t := time.monotonic()
        r := msg(_fd.recv_from(s, 10, 400))
        while r != \"!timeout\" {
            t = time.monotonic()
            r = msg(_fd.recv_from(s, 10, 400))
        }
        took.send(((time.monotonic() - t) * 1000.0).to_int() ?? -1)
        stop.trip()
    }
    spawn {
        while stop.try_recv() == None {
            send_after(20, s, \"x\")
            _ := _fd.recv_from(s, 10, 0)
        }
    }
}
ms := took.recv().unwrap()
print(if ms >= 395 and ms < 5000: \"one limit\" else: \"{ms} ms\")
",
            "!timeout true\none limit\n",
        ),
        "udp_ends" => (
            "s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
r := recover {
    parallel {
        spawn { print(\"got\", msg(_fd.recv_from(s, 10, -1))) }
        spawn {
            time.sleep_ms(30)
            panic(\"boom\")
        }
    }
}
match r {
    ?_ { print(\"no fault\") }
    !e { print(e.error()) }
}
parallel {
    spawn { print(msg(_fd.recv_from(s, 10, -1))) }
    spawn {
        time.sleep_ms(30)
        _fd.close(s)
    }
}
",
            "boom\n!recv_from on a closed socket\n",
        ),
        // Inside a C callback the task cannot park: it waits in place, and a sibling still runs.
        "udp_callback" => (
            "import std.ffi
extern \"libc.so.6\" {
    fn qsort(base: ffi.ptr, n: int, size: int, cmp: fn(ffi.ptr, ffi.ptr) -> int)
}
s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
fn cmp(_a: ffi.ptr, _b: ffi.ptr) -> int {
    print(msg(_fd.recv_from(s, 10, -1)), msg(_fd.recv_from(s, 10, 30)))
    return 0
}
parallel {
    spawn {
        buf := ffi.alloc(16)
        ffi.store_int64_at(buf, 0, 9)
        ffi.store_int64_at(buf, 8, 4)
        qsort(buf, 2, 8, cmp)
        ffi.free(buf)
    }
    spawn send_after(30, s, \"a\")
}
",
            "b'a' !timeout\n",
        ),
        // A hot loop, compiled from its first entry and interpreted only.
        "udp_hot" | "udp_cold" => (
            "a := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
b := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
fn sum(s: _fd.Fd, to: _fd.Fd, n: int) -> int {
    total := 0
    for i in 0..n {
        _fd.send_to(s, b\"12345\", port(to)).unwrap()
        data, _ := _fd.recv_from(s, 10, -1).unwrap()
        total += i * data.len()
    }
    return total
}
parallel {
    spawn { print(sum(a, b, 2000)) }
    spawn { _ := sum(b, a, 2000) }
}
",
            "9995000\n",
        ),
        other => panic!("unknown kind {other}"),
    }
}

fn assert_cell(kind: &str, threads: &str) {
    let name = format!("{kind}-{threads}");
    let dir = std::env::temp_dir().join(format!("chz-fd-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let (fifo, file) = (dir.join("fifo"), dir.join("file"));
    let made = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo {}", fifo.display());
    let fill = |s: &str| {
        s.replace("@FIFO@", &fifo.to_string_lossy())
            .replace("@FILE@", &file.to_string_lossy())
            .replace("@DIR@", &dir.to_string_lossy())
    };
    let (src, want) = source(kind);
    let path = dir.join("main.chz");
    std::fs::write(&path, fill(&format!("{PRELUDE}\n{src}"))).expect("write program");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg("run")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("CHEZZI_THREADS", threads.trim_start_matches('t'))
        .env_remove("CHEZZI_GC_STRESS");
    if kind == "dropped" {
        cmd.env("CHEZZI_GC_STRESS", "1");
    }
    match kind {
        "udp_hot" => cmd.env("CHEZZI_JIT_HOT", "0"),
        "udp_cold" => cmd.env("CHEZZI_JIT", "0"),
        _ => &mut cmd,
    };
    let mut child = cmd.spawn().expect("spawn chezzi");
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        if let Some(st) = child.try_wait().expect("try_wait") {
            break Some(st);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    let (mut out, mut err) = (String::new(), String::new());
    if let Some(mut o) = child.stdout.take() {
        let _ = o.read_to_string(&mut out);
    }
    if let Some(mut e) = child.stderr.take() {
        let _ = e.read_to_string(&mut err);
    }
    let want = fill(want);
    let _ = std::fs::remove_dir_all(&dir);
    let Some(status) = status else {
        panic!("{name}: no exit within {LIMIT:?}\nstdout:\n{out}\nstderr:\n{err}");
    };
    assert_eq!(
        status.code(),
        Some(0),
        "{name}: exit code\nstdout:\n{out}\nstderr:\n{err}"
    );
    assert_eq!(out, want, "{name}: stdout\nstderr:\n{err}");
}

grid_tests!(KINDS x THREADS: [disk, closed, no_open, facts, console, sibling, close_ends, dropped, file_protocols, udp, udp_sites, udp_timeout, udp_ends, udp_callback, udp_hot, udp_cold] x [t1, t4] => crate::assert_cell);

/// `chezzi test --timeout` ends a `recv_from` that waits without end, parked or in place.
#[test]
fn a_test_timeout_ends_a_parked_recv() {
    let dir = std::env::temp_dir().join(format!("chz-fd-timeout-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("main_test.chz");
    std::fs::write(
        &path,
        "import std._fd\ntest fn waits() {\n    s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()\n    _ := _fd.recv_from(s, 1, -1)\n    print(\"on\")\n}\n",
    )
    .expect("write program");
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["test", "--timeout=200"])
        .arg(&path)
        .output()
        .expect("run chezzi");
    let _ = std::fs::remove_dir_all(&dir);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.contains("test exceeded --timeout (200ms)"), "{text}");
}
