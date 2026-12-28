//! `std._fd`, the native part of a file: an opaque `Fd` and the free functions on it. One cell is one
//! program at one worker count. The behaviour is Go's `os.File` over the same syscalls: a disk file
//! gives all of `n`, a FIFO gives what is there, a `Close` ends a `Read` that waits, and an fd that
//! nobody holds is closed by a collection. A UDP `recv_from` with no datagram parks its task on the
//! netpoller from every kind of call site, and waits in place under a host frame. So do the `recv`,
//! `send`, `accept` and `connect_done` of a stream socket, and the `recv` and `send` of a child's pipe.
//! Any number of tasks may wait on one fd, as in Go. `std.ffi` waits so for the fd of a C library.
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
import std._fdio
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

fn port(fd: _fd.Fd) -> str { return _fd.local_addr(fd).unwrap().decode().unwrap() }

fn send_after(ms: int, fd: _fd.Fd, text: str) {
    time.sleep_ms(ms)
    _fd.send_to(fd, text.encode(), port(fd)).unwrap()
}

fn wait_msg(fd: _fd.Fd, ms: int, ready: Channel[int], out: Channel[str]) {
    ready.send(1)
    out.send(msg(_fd.recv_from(fd, 10, ms)))
}

fn write_into(fd: _fd.Fd, out: Channel[str]) {
    out.send(num(_fd.write(fd, \"x\".repeat(1000000).encode())))
}

fn done(r: !) -> str {
    match r {
        ?_ { return \"ok\" }
        !e { return \"!\" + e.error() }
    }
}

fn opened(r: _fd.Fd!) -> str {
    match r {
        ?fd { return \"{fd}\" }
        !e { return \"!\" + e.error() }
    }
}

fn listener() -> _fd.Fd { return _fd.listen(\"127.0.0.1:0\", false).unwrap() }

fn dial(l: _fd.Fd) -> _fd.Fd {
    c := _fd.connect(port(l)).unwrap()
    _fd.connect_done(c).unwrap()
    return c
}

# the two ends of one TCP connection
fn pair() -> (_fd.Fd, _fd.Fd) {
    l := listener()
    c := dial(l)
    return (c, _fd.accept(l, -1).unwrap())
}

fn recv(fd: _fd.Fd, ms: int) -> str { return text(_fd.recv(fd, 10, ms)) }

fn accept(fd: _fd.Fd, ms: int) -> str { return opened(_fd.accept(fd, ms)) }

# Send 20 MB, or until an error. The buffers of the two ends hold less, so it waits for the reader.
fn send(fd: _fd.Fd, ms: int) -> str {
    block := \"x\".repeat(1000000).encode()
    sent := 0
    while sent < 20000000 {
        match _fd.send(fd, block, ms) {
            ?n {
                if n < 1 { return \"sent {n}\" }
                sent += n
            }
            !e { return \"!\" + e.error() }
        }
    }
    return \"sent\"
}

# What ends the wait of `recv`, `accept` and `send`.
fn feed(p: _fd.Fd) { _fd.send(p, b\"a\", -1).unwrap() }

fn call(l: _fd.Fd) { _ := dial(l) }

fn drain(p: _fd.Fd) {
    got := 0
    while got < 20000000 { got += _fd.recv(p, 1000000, -1).unwrap().len() }
}
";

/// The start of a program whose fds C makes.
macro_rules! ffi_fds {
    () => {
        "import std.ffi
import ptr, int32 from std.ffi
extern \"libc\" {
    fn pipe(fds: ptr) -> int32
    fn socketpair(domain: int32, kind: int32, proto: int32, fds: ptr) -> int32
    fn read(fd: int32, buf: ptr, n: int) -> int
    fn write(fd: int32, buf: ptr, n: int) -> int
    fn fcntl(fd: int32, cmd: int32, ...) -> int32
    fn qsort(base: ptr, n: int, size: int, cmp: fn(ptr, ptr) -> int32)
    fn epoll_create1(flags: int32) -> int32
    fn epoll_ctl(ep: int32, op: int32, fd: int32, ev: ptr) -> int32
}
fds := ffi.alloc(8)
fn ends() -> (int, int) {
    _ := pipe(fds)
    return (ffi.load_int32(fds), ffi.load_int32_at(fds, 4))
}
fn put(fd: int, n: int) {
    p := ffi.alloc(n)
    if write(fd, p, n) != n { print(\"short\") }
    ffi.free(p)
}
fn take(fd: int, n: int) -> int {
    p := ffi.alloc(n)
    defer ffi.free(p)
    return read(fd, p, n)
}
fn open_fds() -> int { return fs.list_dir(\"/proc/self/fd\").unwrap().len() }
"
    };
}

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
        "tcp" => (
            "l := listener()
c := dial(l)
p := _fd.accept(l, -1).unwrap()
print(l, c, p, c == c, c == p, _fd.waits(c), _fd.has_position(c), _fd.has_position(l))
print(num(_fd.send(c, b\"hello\", -1)), text(_fd.recv(p, 3, -1)), text(_fd.recv(p, 9, -1)))
print(text(_fd.recv(p, 9, 0)), text(_fd.recv(p, 0, -1)), text(_fd.recv(p, -1, -1)), num(_fd.send(c, b\"\", -1)))
print(_fd.local_addr(c).unwrap() == _fd.peer_addr(p).unwrap(), _fd.peer_addr(c).unwrap() == _fd.local_addr(l).unwrap())
print(done(_fd.set_nodelay(c, true)), done(_fd.set_nodelay(c, false)), done(_fd.set_keepalive(c, true)))
for fd in [c, l] { print(text(_fd.read(fd, 1)), num(_fd.write(fd, b\"x\")), num(_fd.seek(fd, 0, 0))) }
_fd.send(c, b\"end\", -1).unwrap()
_fd.close(c)
print(text(_fd.recv(p, 9, -1)), text(_fd.recv(p, 9, -1)), text(_fd.recv(p, 9, 0)))
_fd.close(l)
print(c, text(_fd.recv(c, 1, -1)), text(_fd.recv(c, 0, -1)), num(_fd.send(c, b\"\", -1)), opened(_fd.accept(l, -1)))
print(done(_fd.connect_done(c)), done(_fd.set_nodelay(c, true)), done(_fd.set_keepalive(c, true)))
print(text(_fd.local_addr(l)), text(_fd.peer_addr(c)))
",
            "Fd(open) Fd(open) Fd(open) true false false false false\n\
             5 b'hel' b'lo'\n\
             !timeout b'' b'' 0\n\
             true true\n\
             ok ok ok\n\
             !Operation not supported (os error 95) !Operation not supported (os error 95) \
             !Illegal seek (os error 29)\n\
             !Operation not supported (os error 95) !Operation not supported (os error 95) \
             !Illegal seek (os error 29)\n\
             b'end' b'' b''\n\
             Fd(closed) !recv on a closed socket !recv on a closed socket \
             !send on a closed socket !accept on a closed socket\n\
             !connect_done on a closed socket !set_nodelay on a closed socket \
             !set_keepalive on a closed socket\n\
             !local_addr on a closed socket !peer_addr on a closed socket\n",
        ),
        "unix" => (
            "path := b\"@DIR@/s\"
l := _fd.listen_unix(path).unwrap()
c := _fd.connect_unix(path).unwrap()
p := _fd.accept(l, -1).unwrap()
print(l, c, p, done(_fd.connect_done(c)), done(_fd.set_keepalive(c, true)))
print(num(_fd.send(c, b\"hello\", -1)), text(_fd.recv(p, 9, -1)), text(_fd.recv(p, 9, 0)))
for a in [_fd.local_addr(l), _fd.peer_addr(c), _fd.peer_addr(p)] { print(text(a)) }
_fd.close(c)
print(text(_fd.recv(p, 9, -1)))
print(opened(_fd.listen_unix(path)))
print(opened(_fd.connect_unix(b\"@DIR@/none\")))
",
            "Fd(open) Fd(open) Fd(open) ok ok\n\
             5 b'hello' !timeout\n\
             b'@DIR@/s'\n\
             b'@DIR@/s'\n\
             !unnamed unix socket\n\
             b''\n\
             !@DIR@/s: Address already in use (os error 98)\n\
             !@DIR@/none: No such file or directory (os error 2)\n",
        ),
        "wrong_kind" => (
            "file := _fd.open(b\"@FILE@\", _fd.CREATE).unwrap()
udp := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
c, _ := pair()
l := listener()
errors := [
    text(_fd.recv(l, 1, -1)),
    num(_fd.send(udp, b\"x\", -1)),
    opened(_fd.accept(c, -1)),
    done(_fd.connect_done(l)),
    done(_fd.set_nodelay(udp, true)),
    done(_fd.set_keepalive(l, true)),
    text(_fd.peer_addr(l)),
    msg(_fd.recv_from(c, 1, -1)),
    text(_fd.local_addr(file)),
    text(_fd.local_addr(_fd.console(1))),
]
for e in errors { print(e) }
",
            "!Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n",
        ),
        // At one worker the sibling reads only when the full send parks.
        "full_send" => (
            "c, p := pair()
sent := Channel[int](1)
got := Channel[int](1)
parallel {
    spawn {
        block := \"x\".repeat(1000000).encode()
        total := 0
        while total < 20000000 { total += _fd.send(c, block, -1).unwrap() }
        _fd.close(c)
        sent.send(total)
    }
    spawn {
        total := 0
        block := _fd.recv(p, 1000000, -1).unwrap()
        while block.len() > 0 {
            total += block.len()
            block = _fd.recv(p, 1000000, -1).unwrap()
        }
        got.send(total)
    }
}
a := sent.recv().unwrap()
print(a >= 20000000, a == got.recv().unwrap())
",
            "true true\n",
        ),
        "connect" => (
            "for addr in [\"127.0.0.1:1\", \"localhost:1\"] {
    match _fd.connect(addr) {
        ?fd { print(done(_fd.connect_done(fd))) }
        !e { print(\"!\" + e.error()) }
    }
}
l := listener()
c := _fd.connect(port(l)).unwrap()
print(done(_fd.connect_done(c)), opened(_fd.accept(l, -1)), done(_fd.connect_done(c)))
print(opened(_fd.listen(\"nope\", false)), opened(_fd.listen(port(l), false)) == \"!{port(l)}: Address already in use (os error 98)\")
print(opened(_fd.listen(\"127.0.0.1:0\", true)))
",
            "!Connection refused (os error 111)\n\
             !invalid socket address syntax\n\
             ok Fd(open) ok\n\
             !nope: invalid socket address true\n\
             Fd(open)\n",
        ),
        // The listener queues 129 connections. The handshake of the last one goes on only after an
        // `accept`, and at one worker the sibling accepts only when `connect_done` parks.
        "connect_waits" => (
            "l := listener()
fds := [_fd.connect(port(l)).unwrap() for _ in 0..130]
parallel {
    spawn { print(done(_fd.connect_done(fds[129]))) }
    spawn { for _ in 0..130 { _ := _fd.accept(l, -1).unwrap() } }
}
",
            "ok\n",
        ),
        "stream_limits" => (
            "c, p := pair()
for op, fd in [(recv, c), (accept, listener()), (send, p)] {
    now := op(fd, 0)
    start := time.monotonic()
    print(now, op(fd, 60), time.monotonic() - start >= 0.055)
}
",
            "!timeout !timeout true\n!timeout !timeout true\n!timeout !timeout true\n",
        ),
        "stream_ends" => (
            "c, _c_peer := pair()
s, _s_peer := pair()
for op, fd in [(recv, c), (accept, listener()), (send, s)] {
    ready := Channel[int](1)
    r := recover {
        parallel {
            spawn {
                ready.send(1)
                print(\"got\", op(fd, -1))
            }
            spawn {
                _ := ready.recv()
                panic(\"boom\")
            }
        }
    }
    match r {
        ?_ { print(\"no fault\") }
        !e { print(e.error()) }
    }
    parallel {
        spawn {
            ready.send(1)
            print(op(fd, -1))
        }
        spawn {
            _ := ready.recv()
            _fd.close(fd)
        }
    }
}
",
            "boom\n!recv on a closed socket\nboom\n!accept on a closed socket\n\
             boom\n!send on a closed socket\n",
        ),
        "stream_defer" => (
            "c, p := pair()
l := listener()
for op, fd, other, sibling in [(recv, c, p, feed), (accept, l, l, call), (send, c, p, drain)] {
    out := Channel[str](1)
    fn body() {
        defer { out.send(op(fd, -1)) }
    }
    parallel {
        spawn body()
        spawn sibling(other)
    }
    print(out.recv())
}
",
            "b'a'\nFd(open)\nsent\n",
        ),
        // As `udp_callback`: each call waits in place, and the sibling still runs.
        "stream_callback" => (
            "import std.ffi
extern \"libc.so.6\" {
    fn qsort(base: ffi.ptr, n: int, size: int, cmp: fn(ffi.ptr, ffi.ptr) -> int)
}
c, p := pair()
l := listener()
idle, _keep := pair()
quiet := listener()
fn cmp(_a: ffi.ptr, _b: ffi.ptr) -> int {
    print(recv(idle, 30), recv(c, -1), accept(quiet, 30), accept(l, -1), send(c, -1), send(c, 30))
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
    spawn {
        feed(p)
        call(l)
        drain(p)
    }
}
",
            "!timeout b'a' !timeout Fd(open) sent !timeout\n",
        ),
        "stream_hot" | "stream_cold" => (
            "fn sum(s: _fd.Fd, n: int) -> int {
    total := 0
    for i in 0..n {
        _fd.send(s, b\"12345\", -1).unwrap()
        total += i * _fd.recv(s, 5, -1).unwrap().len()
    }
    return total
}
c, p := pair()
parallel {
    spawn { print(sum(c, 2000)) }
    spawn { _ := sum(p, 2000) }
}
",
            "9995000\n",
        ),
        "utf8_prefix" => (
            "for data in [b\"\", b\"ok\", \"é€😀\".encode()] { print(_fd.utf8_prefix(data)) }
for whole in [\"é\", \"€\", \"😀\"] {
    data := (\"a\" + whole).encode()
    print([_fd.utf8_prefix(data[..n]) for n in 1..data.len() + 1])
}
print([_fd.utf8_prefix(data) for data in [b\"ab\\xffcd\", b\"a\\xc3(\", b\"\\x80\"]])
",
            "(0, false)\n(2, false)\n(9, false)\n\
             [(1, false), (1, true), (3, false)]\n\
             [(1, false), (1, true), (1, true), (4, false)]\n\
             [(1, false), (1, true), (1, true), (1, true), (5, false)]\n\
             [(2, false), (1, false), (0, false)]\n",
        ),
        // Several tasks on one fd. No cell depends on which task parks first.
        "two_ways" => (
            "import std.net
l := net.listen(\"127.0.0.1:0\").unwrap()
c := net.connect(l.addr().unwrap()).unwrap()
p := l.accept().unwrap()
read := Channel[str](1)
wrote := Channel[int](1)
parallel {
    spawn { read.send(c.read(10).unwrap()) }
    spawn { wrote.send(c.write(\"x\".repeat(20000000)).unwrap()) }
    spawn {
        n := 0
        while n < 20000000 { n += p.read_bytes(1000000).unwrap().len() }
        p.write(\"done\").unwrap()
    }
}
print(read.recv(), wrote.recv())
",
            "done 20000000\n",
        ),
        "two_accepts" => (
            "import std.net
l := net.listen(\"127.0.0.1:0\").unwrap()
ready := Channel[int](2)
out := Channel[str](2)
fn take(l: net.Listener, ready: Channel[int], out: Channel[str]) {
    ready.send(1)
    out.send(l.accept().unwrap().read(1).unwrap())
}
parallel {
    spawn take(l, ready, out)
    spawn take(l, ready, out)
    spawn {
        for _ in 0..2 { _ := ready.recv() }
        for name in [\"a\", \"b\"] { net.connect(l.addr().unwrap()).unwrap().write(name).unwrap() }
    }
}
got := [out.recv().unwrap(), out.recv().unwrap()]
got.sort()
print(got)
",
            "['a', 'b']\n",
        ),
        "two_receivers" => (
            "s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
ready := Channel[int](2)
out := Channel[str](2)
parallel {
    spawn wait_msg(s, -1, ready, out)
    spawn wait_msg(s, -1, ready, out)
    spawn {
        for _ in 0..2 { _ := ready.recv() }
        for text in [b\"a\", b\"b\"] { _fd.send_to(s, text, port(s)).unwrap() }
    }
}
got := [out.recv().unwrap(), out.recv().unwrap()]
got.sort()
print(got)
",
            "[\"b'a'\", \"b'b'\"]\n",
        ),
        // The datagram is sent after the first waiter ended, so only the second can get it.
        "one_limit" => (
            "s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
ready := Channel[int](2)
short := Channel[str](1)
long := Channel[str](1)
parallel {
    spawn wait_msg(s, -1, ready, long)
    spawn {
        _ := ready.recv()
        wait_msg(s, 30, ready, short)
        print(short.recv())
        _fd.send_to(s, b\"late\", port(s)).unwrap()
    }
}
print(long.recv())
",
            "!timeout\nb'late'\n",
        ),
        "one_cancel" => (
            "s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
ready := Channel[int](2)
out := Channel[str](2)
parallel {
    spawn wait_msg(s, -1, ready, out)
    spawn {
        _ := ready.recv()
        r := recover {
            parallel {
                spawn wait_msg(s, -1, ready, out)
                spawn {
                    _ := ready.recv()
                    panic(\"boom\")
                }
            }
        }
        match r {
            ?_ { print(\"no fault\") }
            !e { print(e.error()) }
        }
        _fd.send_to(s, b\"late\", port(s)).unwrap()
    }
}
print(out.recv(), out.try_recv())
",
            "boom\nb'late' None\n",
        ),
        "close_three" => (
            "s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()
ready := Channel[int](3)
out := Channel[str](3)
parallel {
    for _ in 0..3 { spawn wait_msg(s, -1, ready, out) }
    spawn {
        for _ in 0..3 { _ := ready.recv() }
        _fd.close(s)
    }
}
for _ in 0..3 { print(out.recv()) }
",
            "!recv_from on a closed socket\n\
             !recv_from on a closed socket\n\
             !recv_from on a closed socket\n",
        ),
        // A child that is silent is `cat`: when the harness ends chezzi, its stdin ends, and so does it.
        "child_cancel" => (
            "import std.process
c := process.spawn_child(\"cat\").unwrap()
ready := Channel[int](1)
r := recover {
    parallel {
        spawn {
            ready.send(1)
            print(\"got\", text(c.stdout().read_bytes(1)))
        }
        spawn {
            _ := ready.recv()
            panic(\"boom\")
        }
    }
}
match r {
    ?_ { print(\"no fault\") }
    !e { print(e.error()) }
}
c.kill().unwrap()
print(c.wait_child().unwrap().code)
",
            "boom\n-1\n",
        ),
        // At one worker the sibling writes only when the read lets it run.
        "child_sibling" => (
            "import std.process
c := process.spawn_child(\"cat\").unwrap()
parallel {
    spawn { print(text(c.stdout().read_bytes(10))) }
    spawn { c.stdin().write_bytes(b\"hi\").unwrap() }
}
c.stdin().close().unwrap()
print(text(c.stdout().read_bytes(10)), text(c.stderr().read_bytes(0)), c.wait_child().unwrap().code)
",
            "b'hi'\nb'' b'' 0\n",
        ),
        "child_ends" => (
            "p, _in, out, err := _fd.process_spawn(\"cat\", [], {}, {}, b\"\").unwrap()
start := time.monotonic()
print(recv(out, 0), recv(out, 60), time.monotonic() - start >= 0.055)
ready := Channel[int](1)
parallel {
    spawn {
        ready.send(1)
        print(recv(err, -1))
    }
    spawn {
        _ := ready.recv()
        _fd.close(err)
    }
}
parallel {
    spawn {
        ready.send(1)
        print(recv(out, -1))
    }
    spawn {
        _ := ready.recv()
        _fd.process_signal(p, \"KILL\").unwrap()
    }
}
print(num(_fdio.process_wait(p, 0)))
",
            "!timeout !timeout true\n!recv on a closed socket\nb''\n-1\n",
        ),
        // The first child ends before the write, and the second one while the write waits.
        "child_broken_pipe" => (
            "import std.process
c := process.spawn_child(\"true\").unwrap()
_ := c.wait_child().unwrap()
print(num(c.stdin().write_bytes(b\"x\")))
c = process.spawn_child(\"sleep\", [\"100\"]).unwrap()
ready := Channel[int](1)
parallel {
    spawn {
        ready.send(1)
        print(num(c.stdin().write_bytes(\"x\".repeat(1000000).encode())))
    }
    spawn {
        _ := ready.recv()
        c.kill().unwrap()
    }
}
print(c.wait_child().unwrap().code)
",
            "!stdin: Broken pipe (os error 32)\n!stdin: Broken pipe (os error 32)\n-1\n",
        ),
        "child_big" => (
            "import std.process
fn size(r: process.ChildReader) -> int { return r.read_all().unwrap().len() }
both := \"head -c 1000000 /dev/zero & head -c 1000000 /dev/zero >&2; wait\"
c := process.spawn_child(\"sh\", [\"-c\", both]).unwrap()
out := Channel[int](2)
parallel {
    spawn { out.send(size(c.stdout())) }
    spawn { out.send(size(c.stderr())) }
}
print(out.recv(), out.recv(), c.wait_child().unwrap().code)
c = process.spawn_child(\"cat\").unwrap()
parallel {
    spawn {
        print(num(c.stdin().write_bytes(\"x\".repeat(1000000).encode())))
        c.stdin().close().unwrap()
    }
    spawn { out.send(size(c.stdout())) }
}
print(out.recv(), c.wait_child().unwrap().code)
",
            "1000000 1000000 0\n1000000\n1000000 0\n",
        ),
        "child_wait" => (
            "fn start(cmd: str, args: List[str]) -> (_fd.Fd, _fd.Fd, _fd.Fd, _fd.Fd) {
    return _fd.process_spawn(cmd, args, {}, {}, b\"\").unwrap()
}
p, _in, _out, _err := start(\"cat\", [])
print(p, num(_fdio.process_wait(p, 30)), num(_fdio.process_wait(p, 0)))
p, _in, _out, _err = start(\"sh\", [\"-c\", \"exit 7\"])
print(num(_fdio.process_wait(p, 60000)), num(_fdio.process_wait(p, 0)), done(_fd.process_signal(p, \"TERM\")))
for ms in [0, 60000] {
    p, _in, _out, _err = start(\"cat\", [])
    ready := Channel[int](1)
    parallel {
        spawn {
            ready.send(1)
            print(num(_fdio.process_wait(p, ms)))
        }
        spawn {
            _ := ready.recv()
            print(_fd.process_id(p) > 0, done(_fd.process_signal(p, \"TERM\")))
        }
    }
}
match _fd.process_spawn(\"@DIR@/none\", [], {}, {}, b\"\") {
    ?_ { print(\"started\") }
    !e { print(\"!\" + e.error()) }
}
",
            "Fd(open) !timeout -1\n7 7 ok\ntrue ok\n-1\ntrue ok\n-1\n\
             !failed to run command: No such file or directory (os error 2)\n",
        ),
        // The waits of two tasks park (a sibling runs at one worker), and a fault ends them: the child
        // lives on.
        "child_wait_ends" => (
            "import std.process
c := process.spawn_child(\"sleep\", [\"30\"]).unwrap()
start := time.monotonic()
ready := Channel[int](2)
r := recover {
    parallel {
        for _ in 0..2 {
            spawn {
                ready.send(1)
                print(\"got\", c.wait_child())
            }
        }
        spawn {
            for _ in 0..2 { _ := ready.recv() }
            time.sleep_ms(20)
            panic(\"boom\")
        }
    }
}
match r {
    ?_ { print(\"no fault\") }
    !e { print(e.error(), time.monotonic() - start < 20.0) }
}
codes := Channel[int](2)
parallel {
    for _ in 0..2 { spawn { codes.send(c.wait_child().unwrap().code) } }
    spawn {
        print(c.wait_child().unwrap().code)
    }
    c.kill().unwrap()
}
print(codes.recv(), codes.recv(), c.wait_child().unwrap().code)
slow := process.spawn_child(\"sleep\", [\"30\"]).unwrap()
match slow.wait_child(30) {
    ?_ { print(\"no limit\") }
    !e { print(e.error(), slow.wait_child().unwrap().code) }
}
",
            "boom true\n-1\n-1 -1 -1\ntimeout -1\n",
        ),
        // No thread may start, so the wait gives an error or the code (root has no such limit). `$PPID`
        // is this program. The first wait and the first print start threads of their own.
        "child_wait_no_thread" => (
            "import std.process
print(process.spawn_child(\"sleep\", [\"0.1\"]).unwrap().wait_child().unwrap().code)
c := process.spawn_child(\"sleep\", [\"1\"]).unwrap()
_ := process.call(\"sh\", [\"-c\", \"prlimit --pid $PPID --nproc=1:\"]).unwrap()
match c.wait_child() {
    ?r { print(\"ended\", r.code == 0) }
    !e { print(\"ended\", e.error().starts_with(\"wait_child: cannot start a thread: \")) }
}
",
            "0\nended true\n",
        ),
        "child_wrong_kind" => (
            "file := _fd.open(b\"@FILE@\", _fd.CREATE).unwrap()
p, sin, out, _err := _fd.process_spawn(\"cat\", [], {}, {}, b\"\").unwrap()
no_id := recover { print(_fd.process_id(file)) }
errors := [
    num(_fdio.process_wait(file, 0)),
    done(_fd.process_signal(out, \"TERM\")),
    done(no_id),
    text(_fd.recv(p, 1, -1)),
    num(_fd.send(p, b\"x\", -1)),
    text(_fd.read(p, 1)),
    num(_fd.write(p, b\"x\")),
    text(_fd.recv(sin, 1, -1)),
    num(_fd.send(out, b\"x\", -1)),
    text(_fd.local_addr(out)),
    text(_fd.peer_addr(out)),
    done(_fd.set_nodelay(out, true)),
    done(_fd.connect_done(out)),
]
for e in errors { print(e) }
_fd.close(sin)
print(num(_fdio.process_wait(p, 0)))
",
            "!Bad file descriptor (os error 9)\n\
             !Bad file descriptor (os error 9)\n\
             !process_id: Bad file descriptor (os error 9)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Operation not supported (os error 95)\n\
             !Operation not supported (os error 95)\n\
             !Bad file descriptor (os error 9)\n\
             !Bad file descriptor (os error 9)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             !Socket operation on non-socket (os error 88)\n\
             0\n",
        ),
        // `timeout` says 124 when its `cat` still had an open stdin, and 0 when a collection closed it.
        "child_kept" => (
            "import std.process
fn ends() -> (process.ChildWriter, process.ChildReader) {
    c := process.spawn_child(\"cat\").unwrap()
    return (c.stdin(), c.stdout())
}
fn reader() -> process.ChildReader {
    return process.spawn_child(\"sh\", [\"-c\", \"timeout 0.3 cat; echo $?\"]).unwrap().stdout()
}
w, r := ends()
print([\"{i}\" for i in 0..3])
print(num(w.write_bytes(b\"hi\")), text(r.read_bytes(9)))
w.close().unwrap()
print(text(r.read_bytes(9)))
r = reader()
print([\"{i}\" for i in 0..3])
print(text(r.read_bytes(9)))
",
            "['0', '1', '2']\n2 b'hi'\nb''\n['0', '1', '2']\nb'124\\n'\n",
        ),
        // Other tasks collect all the time, and a write that parks still has its own bytes.
        "parked_args" => (
            "import std.net
import Shared from std.concurrency
l := net.listen(\"127.0.0.1:0\").unwrap()
c := net.connect(l.addr().unwrap()).unwrap()
p := l.accept().unwrap()
over := Shared(false)
parallel {
    spawn {
        got := 0
        while got < 40000000 { got += p.read_bytes(1000000).unwrap().len() }
    }
    spawn {
        for _ in 0..5 { _ := c.write_bytes(\"x\".repeat(8000000).encode()).unwrap() }
        over.set(true)
    }
    for _ in 0..4 {
        spawn { while not over.get() { _ := \"{over.get()}a\" } }
    }
}
print(\"all\")
",
            "all\n",
        ),
        // The queue of the listener is full, so each dial waits until its sibling fails.
        "dial_cancel" => (
            "import std.net
fn open_fds() -> int { return fs.list_dir(\"/proc/self/fd\").unwrap().len() }
l := listener()
addr := port(l)
fds := [_fd.connect(addr).unwrap() for _ in 0..130]
start := open_fds()
r := recover {
    parallel {
        for _ in 0..50 { spawn { print(\"got\", net.connect(addr)) } }
        spawn {
            while open_fds() - start < 50 { time.sleep_ms(1) }
            panic(\"boom\")
        }
    }
}
match r {
    ?_ { print(\"no fault\") }
    !e { print(e.error()) }
}
print(fds.len(), open_fds() - start < 10)
",
            "boom\n130 true\n",
        ),
        // cgo: `r, err := C.f()` gives the errno of that call, which starts at 0.
        "errno" => (
            "import std.ffi
import ptr, int32, owned_str from std.ffi
extern \"libc\" {
    fn read(fd: int32, buf: ptr, n: int) -> int
    fn getpid() -> int32
    fn open(path: str, flags: int32, ...) -> int32
    fn realpath(path: str, out: ptr) -> owned_str?
    fn strdup(s: str) -> owned_str
    fn getenv(s: str) -> str
    fn div(a: int32, b: int32) -> Div
    fn qsort(base: ptr, n: int, size: int, cmp: fn(ptr, ptr) -> int32)
}
struct Div {
    q: int32
    r: int32
}
print(ffi.errno())
fn bad_fd() -> int {
    _ := read(999, ffi.null(), 1)
    return ffi.errno()
}
print(bad_fd(), ffi.errno())
_ := getpid()
print(ffi.errno())
# a variadic call
print(open(\"/nope\", 0), ffi.errno())
_ := strdup(\"a\")
print(ffi.errno())
print(realpath(\"/nope\", ffi.null()), ffi.errno())
# a struct by value
print(div(7, 2).r, ffi.errno())
# a call that ends in a fault keeps its value, and one that C never saw changes nothing
_ := bad_fd()
r := recover { getenv(\"NO_SUCH_NAME\") }
match r {
    ?_ { print(\"no fault\") }
    !_ { print(\"fault\", ffi.errno()) }
}
_ := bad_fd()
big := bad_fd() * 1099511627776
r2 := recover { read(big, ffi.null(), 1) }
match r2 {
    ?_ { print(\"no fault\") }
    !_ { print(\"fault\", ffi.errno()) }
}
# what a callback does is not seen by the C code around it
fn cmp(_a: ptr, _b: ptr) -> int {
    print(\"in\", bad_fd())
    time.sleep_ms(1)
    return 0
}
buf := ffi.alloc_zeroed(8)
qsort(buf, 2, 4, cmp)
print(\"out\", ffi.errno())
ffi.free(buf)
",
            "0\n9 9\n0\n-1 2\n0\nNone 2\n1 0\nfault 0\nfault 9\nin 9\nout 0\n",
        ),
        // The value stays with its task, on whatever thread that runs.
        "errno_tasks" => (
            "import std.ffi
import ptr, int32 from std.ffi
extern \"libc\" {
    fn read(fd: int32, buf: ptr, n: int) -> int
    fn open(path: str, flags: int32, ...) -> int32
}
fn many(nr: int, call: fn() -> int) -> int {
    right := 0
    for _ in 0..50 {
        _ := call()
        time.sleep_ms(1)
        if ffi.errno() == nr { right += 1 }
    }
    return right
}
out := Channel[int](8)
parallel {
    for _ in 0..4 {
        spawn { out.send(many(9, fn(): read(999, ffi.null(), 1))) }
        spawn { out.send(many(2, fn(): open(\"/nope\", 0))) }
    }
}
print([out.recv() for _ in 0..8])
parallel { spawn { print(ffi.errno()) } }
",
            "[50, 50, 50, 50, 50, 50, 50, 50]\n0\n",
        ),
        // `std.ffi`'s wait for an fd that C owns: it parks, as `recv` does, and leaves nothing behind.
        "ffi_wait" => (
            concat!(ffi_fds!(), "r, w := ends()
flags := fcntl(r, 3)
_ := ffi.wait_readable(r, ?1) # the first park opens the fds of the netpoller
start := open_fds()
late := Channel[int](4)
parallel {
    # two tasks on one number, and both see the one write
    for _ in 0..2 {
        spawn {
            ffi.wait_readable(r).unwrap()
            late.send(1)
        }
    }
    spawn {
        time.sleep_ms(20)
        print(late.len())
        put(w, 3)
    }
}
print(late.len(), take(r, 9), fcntl(r, 3) == flags, open_fds() - start)
# both directions of one socket at once: there is room at once, and data later
_ := socketpair(1, 1, 0, fds)
a, b := (ffi.load_int32(fds), ffi.load_int32_at(fds, 4))
parallel {
    spawn {
        ffi.wait_readable(a).unwrap()
        print(\"data\")
    }
    spawn {
        ffi.wait_writable(a).unwrap()
        print(\"room\")
        put(b, 1)
    }
}
"),
            "0\n2 3 true 0\nroom\ndata\n",
        ),
        // More waits than workers, on a silent pipe, and the sibling that ends them still runs.
        "ffi_wait_cancel" => (
            concat!(ffi_fds!(), "r, w := ends()
_ := ffi.wait_readable(r, ?1)
start := open_fds()
v := recover {
    parallel {
        for _ in 0..50 { spawn { print(\"got\", ffi.wait_readable(r)) } }
        spawn {
            while open_fds() - start < 50 { time.sleep_ms(1) }
            panic(\"boom\")
        }
    }
}
match v {
    ?_ { print(\"no fault\") }
    !e { print(e.error()) }
}
print(open_fds() - start)
put(w, 1)
print(done(ffi.wait_readable(r)), take(r, 5))
"),
            "boom\n0\nok 1\n",
        ),
        "ffi_wait_callback" => (
            concat!(ffi_fds!(), "r, w := ends()
idle, _keep := ends()
fn cmp(_a: ptr, _b: ptr) -> int {
    print(done(ffi.wait_readable(idle, ?30)), done(ffi.wait_readable(r)), done(ffi.wait_writable(w)))
    return 0
}
parallel {
    spawn {
        buf := ffi.alloc_zeroed(8)
        qsort(buf, 2, 4, cmp)
        ffi.free(buf)
    }
    spawn {
        time.sleep_ms(60)
        put(w, 1)
    }
}
"),
            "!timeout ok ok\n",
        ),
        // `epoll` refuses a chain of `epoll` fds that is too deep. The program gets the error.
        "ffi_wait_refused" => (
            concat!(ffi_fds!(), "last, _w := ends()
ev := ffi.alloc_zeroed(12)
ffi.store_uint32(ev, 1)
out: List[str] = []
for _ in 0..5 {
    ep := epoll_create1(0)
    _ := epoll_ctl(ep, 1, last, ev)
    out.push(done(ffi.wait_readable(ep, ?20)))
    last = ep
}
print(out[0], out[4])
print(done(ffi.wait_readable(last)))
"),
            "!timeout !Too many levels of symbolic links (os error 40)\n!Too many levels of symbolic links (os error 40)\n",
        ),
        "carry_once" => (
            "import std.net
import Shared from std.concurrency
l := net.listen(\"127.0.0.1:0\").unwrap()
s := net.connect(l.addr().unwrap()).unwrap()
p := l.accept().unwrap()
_ := p.write_bytes(b\"a\\xff\" + \"x\".repeat(5000).encode()).unwrap()
p.close()
print(s.read(100000))
seen := Shared(0)
parallel {
    for _ in 0..4 {
        spawn {
            while true {
                n := s.read_bytes(1).unwrap().len()
                if n == 0 { break }
                seen.update(fn(v: int) -> int: v + n)
            }
        }
    }
}
print(seen.get())
",
            "a\n5001\n",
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
    if matches!(kind, "dropped" | "child_kept" | "parked_args") {
        cmd.env("CHEZZI_GC_STRESS", "1");
    }
    match kind {
        "udp_hot" | "stream_hot" => cmd.env("CHEZZI_JIT_HOT", "0"),
        "udp_cold" | "stream_cold" => cmd.env("CHEZZI_JIT", "0"),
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

grid_tests!(KINDS x THREADS: [disk, closed, no_open, facts, console, sibling, close_ends, dropped, file_protocols, udp, udp_sites, udp_timeout, udp_ends, udp_callback, udp_hot, udp_cold, tcp, unix, wrong_kind, full_send, connect, connect_waits, stream_limits, stream_ends, stream_defer, stream_callback, stream_hot, stream_cold, utf8_prefix, two_ways, two_accepts, two_receivers, one_limit, one_cancel, close_three, child_cancel, child_sibling, child_ends, child_broken_pipe, child_big, child_wait, child_wait_ends, child_wait_no_thread, child_wrong_kind, child_kept, parked_args, dial_cancel, carry_once, errno, errno_tasks, ffi_wait, ffi_wait_cancel, ffi_wait_callback, ffi_wait_refused] x [t1, t4] => crate::assert_cell);

/// `chezzi test --timeout` ends a call that waits without end, parked or in place.
#[test]
fn a_test_timeout_ends_a_parked_recv() {
    let stream = "l := _fd.listen(\"127.0.0.1:0\", false).unwrap()
    c := _fd.connect(_fd.local_addr(l).unwrap().decode().unwrap()).unwrap()
    _fd.connect_done(c).unwrap()";
    let calls = [
        (
            "recv_from",
            "s := _fd.udp_bind(\"127.0.0.1:0\").unwrap()",
            "_ := _fd.recv_from(s, 1, -1)",
        ),
        ("recv", stream, "_ := _fd.recv(c, 1, -1)"),
        (
            "accept",
            "l := _fd.listen(\"127.0.0.1:0\", false).unwrap()",
            "_ := _fd.accept(l, -1)",
        ),
        (
            "recv of a child",
            "_p, _in, out, _err := _fd.process_spawn(\"cat\", [], {}, {}, b\"\").unwrap()",
            "_ := _fd.recv(out, 1, -1)",
        ),
        (
            "wait of a child",
            "p, _in, _out, _err := _fd.process_spawn(\"sleep\", [\"30\"], {}, {}, b\"\").unwrap()",
            "_ := _fdio.process_wait(p, 0)",
        ),
        (
            "send",
            stream,
            "for _ in 0..20 { _ := _fd.send(c, \"x\".repeat(1000000).encode(), -1) }",
        ),
        (
            "wait for the fd of a C library",
            "fd := eventfd(0, 0)",
            "_ := ffi.wait_readable(fd)",
        ),
    ];
    let dir = std::env::temp_dir().join(format!("chz-fd-timeout-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    for (name, setup, call) in calls {
        let path = dir.join("main_test.chz");
        std::fs::write(
            &path,
            format!("import std._fd\nimport std._fdio\nimport std.ffi\nextern \"libc\" {{ fn eventfd(v: ffi.int32, flags: ffi.int32) -> ffi.int32 }}\ntest fn waits() {{\n    {setup}\n    {call}\n    print(\"on\")\n}}\n"),
        )
        .expect("write program");
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["test", "--timeout=200"])
            .arg(&path)
            .output()
            .expect("run chezzi");
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(1), "{name}: {text}");
        assert!(
            text.contains("test exceeded --timeout (200ms)"),
            "{name}: {text}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}
