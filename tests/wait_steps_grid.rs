//! The steps a wait on a VM host thread takes (detach from the GC, release the run permit, demote)
//! come from the wait's kind and the block context. One cell is one wait kind in one context at one
//! worker count. Each cell checks liveness: a sibling task makes progress while the wait is held.
//!
//! - `print`: task A writes 200000 bytes into a FIFO and blocks with the File's lock held; the
//!   printer renders the same File after 50 ms; the reader drains the FIFO after 200 ms. Go (a
//!   `sync.Mutex` held across the write, `GOMAXPROCS=1`) prints both lines: a goroutine blocked
//!   on a mutex holds no P.
//!
//! Contexts: `fiber` (a `spawn` task), `fiber_cb` (the same inside a `[0].map` callback), `main`
//! (the `parallel` body or top-level `main`), `job` (an `Executor` job).
//!
//! Each run is its own process and must exit 0 with its golden stdout within [`LIMIT`]. A run that
//! outlives the bound is killed and FAILS. It is never retried.

#[path = "support/child_end.rs"]
mod child_end;
#[path = "support/grid_tests.rs"]
#[macro_use]
mod grid_tests;

use child_end::end_within;
use std::process::{Command, Stdio};
use std::time::Duration;

/// The bound on one run. A live run ends in about 0.3 s.
const LIMIT: Duration = Duration::from_secs(30);

const PRINT_PRELUDE: &str = "import std.io as io
import std.time as time
import Executor from std.concurrency.executor

fn must[T](r: T!) -> T {
    match r {
        ?v { return v }
        !e: panic(e.error())
    }
}

fn writer(path: str, share: Channel[io.File]) {
    w := must(io.create(path))
    share.send(w)
    _ := must(w.write(\"x\".repeat(200000)))
    match w.close() {
        ?_ {}
        !e: panic(e.error())
    }
}

fn next_writer(share: Channel[io.File]) -> io.File {
    w := share.recv() else: panic(\"share closed\")
    return w
}

fn show(w: io.File) {
    time.sleep_ms(50)
    s := \"{w}\"
    print(\"printer done\", s.len() > 0)
}

fn show_cb(w: io.File) -> int {
    show(w)
    return 0
}

fn reader(path: str, got: Channel[int]) {
    r := must(io.open(path))
    time.sleep_ms(200)
    total := 0
    while true {
        b := must(r.read_bytes(4096))
        if b.len() == 0 {
            break
        }
        total += b.len()
    }
    got.send(total)
}

share := Channel[io.File](1)
got := Channel[int](1)
";

/// The program body of `op` in `ctx`.
fn body(op: &str, ctx: &str) -> &'static str {
    match (op, ctx) {
        ("print", "fiber") => {
            "parallel {\n    spawn writer(\"@FIFO@\", share)\n    spawn {\n        show(next_writer(share))\n    }\n    spawn reader(\"@FIFO@\", got)\n}\nn := got.recv() else: panic(\"got closed\")\nprint(\"reader got\", n)\n"
        }
        ("print", "fiber_cb") => {
            "parallel {\n    spawn writer(\"@FIFO@\", share)\n    spawn {\n        _ := [next_writer(share)].map(show_cb)\n    }\n    spawn reader(\"@FIFO@\", got)\n}\nn := got.recv() else: panic(\"got closed\")\nprint(\"reader got\", n)\n"
        }
        ("print", "main") => {
            "ex := Executor.new(2)\n_ := ex.submit(fn(_): writer(\"@FIFO@\", share))\n_ := ex.submit(fn(_): reader(\"@FIFO@\", got))\nshow(next_writer(share))\nn := got.recv() else: panic(\"got closed\")\nprint(\"reader got\", n)\nex.shutdown()\n"
        }
        ("print", "job") => {
            "ex := Executor.new(1)\n_ := ex.submit(fn(_): show(next_writer(share)))\nparallel {\n    spawn writer(\"@FIFO@\", share)\n    spawn reader(\"@FIFO@\", got)\n}\nex.shutdown()\nn := got.recv() else: panic(\"got closed\")\nprint(\"reader got\", n)\n"
        }
        (op, ctx) => panic!("unknown cell {op}/{ctx}"),
    }
}

/// The whole program of `op` in `ctx` and its golden stdout (the Go output).
fn source(op: &str, ctx: &str) -> (String, &'static str) {
    let (prelude, want) = match op {
        "print" => (PRINT_PRELUDE, "printer done true\nreader got 200000\n"),
        other => panic!("unknown op {other}"),
    };
    (format!("{prelude}\n{}", body(op, ctx)), want)
}

fn assert_cell(op: &str, ctx: &str, threads: &str) {
    let (src, want) = source(op, ctx);
    let name = format!("{op}-{ctx}-{threads}");
    let dir = std::env::temp_dir().join(format!("chz-wait-steps-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    let fifo = dir.join("fifo");
    let made = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo {}", fifo.display());
    let path = dir.join("main.chz");
    std::fs::write(&path, src.replace("@FIFO@", &fifo.to_string_lossy())).expect("write program");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg("run")
        .arg(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("CHEZZI_GC_STRESS");
    match threads {
        "t1" => {
            cmd.env("CHEZZI_THREADS", "1");
        }
        "t2" => {
            cmd.env("CHEZZI_THREADS", "2");
        }
        "tdefault" => {
            cmd.env_remove("CHEZZI_THREADS");
        }
        other => panic!("unknown thread count {other}"),
    }
    let child = cmd.spawn().expect("spawn chezzi");
    let (status, out, err) = end_within(child, LIMIT);
    let Some(status) = status else {
        let _ = std::fs::remove_dir_all(&dir);
        panic!("{name}: no exit within {LIMIT:?} (the wait kept its run permit)");
    };
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(
        status.code(),
        Some(0),
        "{name}: exit code\nstdout:\n{out}\nstderr:\n{err}"
    );
    assert_eq!(out, want, "{name}: stdout\nstderr:\n{err}");
}

grid_tests!(OPS x CTXS x THREADS: [print] x [fiber, fiber_cb, main, job] x [t1, t2, tdefault] => crate::assert_cell);
