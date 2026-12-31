#![allow(clippy::wildcard_enum_match_arm)]
//! TICKET-181 (wave 16 Family 2, "Blocking contexts"): each blocking op decides for itself whether
//! it may block in the current execution context. These are the named red cells before the fix;
//! the plan extends this file into the full op × context grid. Each cell runs a fresh process
//! under a hard timeout at T=1, T=2 and T=0 (default), and compares against the RUN Go/CPython
//! result recorded per cell.

use std::io::Write;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::support::child_end::end_within;
use crate::support::grid_tests::assert_rows;
use crate::support::spread::spread_cells;

/// Runs `src` at `threads` workers; `None` = still running after `limit` (killed).
fn run(name: &str, src: &str, threads: &str, limit: Duration) -> Option<(i32, String, String)> {
    run_with(name, src, threads, None, false, limit)
}

/// `run`, plus an optional `CHEZZI_SCHED_SEED` and, with `stdin`, the line `x` fed to the
/// program 100 ms after it starts.
fn run_with(
    name: &str,
    src: &str,
    threads: &str,
    seed: Option<u32>,
    stdin: bool,
    limit: Duration,
) -> Option<(i32, String, String)> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "chz-t181-{name}-{threads}-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("main.chz");
    std::fs::write(&path, src).expect("write program");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg("run")
        .arg(&path)
        .current_dir(&dir)
        .env("CHEZZI_THREADS", threads)
        .env("CHEZZI_SCHED_STATS", "1")
        .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(s) = seed {
        cmd.env("CHEZZI_SCHED_SEED", s.to_string());
    }
    let mut child = cmd.spawn().expect("spawn chezzi");
    let feeder = child.stdin.take().map(|mut w| {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            let _ = w.write_all(b"x\n");
        })
    });
    let (status, out, err) = end_within(child, limit);
    if let Some(f) = feeder {
        let _ = f.join();
    }
    let _ = std::fs::remove_dir_all(&dir);
    status.map(|s| (s.code().unwrap_or(-1), out, err))
}

fn assert_cell(name: &str, src: &str, want_stdout: &str) {
    for t in ["1", "2", "0"] {
        let got = run(name, src, t, Duration::from_secs(10));
        let Some((code, out, err)) = got else {
            panic!(
                "cell {name} at CHEZZI_THREADS={t}: hang (killed after 10s); expected {want_stdout:?}"
            );
        };
        assert!(
            code == 0 && out == want_stdout,
            "cell {name} at CHEZZI_THREADS={t}: rc={code} stdout={out:?} stderr={err:?}; expected {want_stdout:?}"
        );
    }
}

/// C1: a timed `wait` in a native callback (`.map`) inside a spawned fiber. Go (`select` with
/// `time.After` in a helper called from a goroutine) prints `[10 20]`-shaped output and exits 0.
#[test]
fn c1_timed_wait_in_fiber_callback_completes() {
    let src = "import std.time\nfn pick(i: int) -> int {\n    wait {\n        _ := time.timer(20).recv() { return i }\n    }\n    return -1\n}\nfn main() {\n    parallel {\n        spawn {\n            print([1, 2].map(pick))\n        }\n    }\n}\nmain()\n";
    assert_cell("c1", src, "[1, 2]\n");
}

/// X1: `Executor.shutdown()` inside a spawned task; the job needs a sibling fiber to send.
/// Go at GOMAXPROCS=1 and CPython complete.
#[test]
fn x1_executor_shutdown_in_fiber_releases_the_runner() {
    let src = "import Executor from std.concurrency.executor\nfn main() {\n    ch := Channel[int](0)\n    parallel {\n        spawn {\n            ex := Executor.new(1)\n            _ := ex.submit(fn(_) {\n                print(ch.recv())\n            })\n            ex.shutdown()\n            print(\"done\")\n        }\n        spawn {\n            ch.send(7)\n        }\n    }\n}\nmain()\n";
    assert_cell("x1", src, "7\ndone\n");
}

/// X2: `peer.read(2)` inside a `.map()` callback on the main thread, data arriving 50 ms later
/// from a sibling. CPython and Go block and read; no Executor is involved.
#[test]
fn x2_socket_read_in_main_callback_blocks_and_reads() {
    let src = "import std.net\nimport std.time\nfn show[T](r: T!) -> str {\n    match r {\n        ?_ { return \"ok\" }\n        !e { return \"err \" + e.error() }\n    }\n}\nfn main() -> int! {\n    ln := net.listen(\"127.0.0.1:0\")?\n    c := net.connect(ln.addr()?)?\n    peer := ln.accept()?\n    parallel {\n        spawn {\n            time.sleep_ms(50)\n            _ := c.write(\"hi\")\n        }\n        print([2].map(fn(n: int) -> str: show(peer.read(n))))\n    }\n    return ?0\n}\n_ := main()\n";
    assert_cell("x2", src, "['ok']\n");
}

// ---- The op × context × satisfier grid (`every_context::<op>`) ----

/// Who satisfies the blocked op: a sibling task (or the harness, for stdin), the op's own
/// deadline, or nothing at all.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Sat {
    Sibling,
    Deadline,
    Nothing,
}

/// What the cell must do.
#[derive(Clone, Copy, Debug)]
enum Expect {
    /// exit 0 with exactly this stdout
    Out(&'static str),
    /// exit non-zero with this text on stderr
    Fault(&'static str),
}

/// One execution context: `call` is the parallel-body text that reaches `op`.
struct Ctx {
    name: &'static str,
    call: &'static str,
    /// the outcome when nothing can satisfy the op
    nothing: Expect,
}

/// One blocking op: `body` is the text of `fn op`, `sib` the sibling task's body.
struct Op {
    name: &'static str,
    body: &'static str,
    sib: &'static str,
    prelude: &'static str,
    stdin: bool,
    sats: &'static [(Sat, &'static str)],
}

struct Cell {
    name: String,
    src: String,
    stdin: bool,
    seeds: bool,
    expect: Expect,
}

/// The one deadlock header (plan 2026-11-17). Every `nothing` cell is the only work of its run, so
/// every task is asleep (Go twin: fatal, all goroutines asleep).
const DEADLOCK: &str = "deadlock: every task is blocked\n";

const PROGRAM: &str = "import std.concurrency\nimport Iterator from std.iter\nimport Shared from std.concurrency\nimport Executor from std.concurrency.executor
import std.time
import std.io
import std.fs
import std.net
import std.process
import std.request

ch := Channel[int](0)
fc := Channel[int](1)
s := Shared[int](0)
g := Shared[int](0)
{PRELUDE}
fn must[T](r: T!) -> T {
    match r {
        ?v { return v }
        !e: panic(e.error())
    }\n}\nfn show[T](r: T!) -> str {
    match r {
        ?_ { return \"ok\" }
        !e { return \"err \" + e.error() }
    }\n}\nfn op(n: int) -> int {
{OP}
    return 0
}\nfn gen() -> Iterator[int] {
    yield op(0)
}\nfn viadefer() {
    defer {
        _ := op(0)
    }\n}\nfn bump(v: int) -> int {
    return v + op(0)
}\nfn job() {
    _ := op(0)
}\nfn job_cb() {
    _ := [0].map(op)
}\nfn inc(v: int) -> int {
    return v + 1
}\nfn hold(v: int) -> int {
    time.sleep_ms(50)
    return v
}\nfn recv_job() {
    print(must(ch.recv()))
}\nfn recv7() -> int {
    return must(ch.recv())
}\nfn main() {
    parallel {
{BODY}    }
}
main()
";

fn contexts() -> Vec<Ctx> {
    let ctx = |name, call, nothing| Ctx {
        name,
        call,
        nothing,
    };
    let dead = Expect::Fault(DEADLOCK);
    vec![
        ctx("main", "        _ := op(0)\n", dead),
        ctx("main_cb", "        _ := [0].map(op)\n", dead),
        ctx("main_defer", "        viadefer()\n", dead),
        ctx(
            "fiber",
            "        spawn {\n            _ := op(0)\n        }\n",
            dead,
        ),
        ctx(
            "fiber_cb",
            "        spawn {\n            _ := [0].map(op)\n        }\n",
            dead,
        ),
        ctx(
            "fiber_defer",
            "        spawn {\n            viadefer()\n        }\n",
            dead,
        ),
        ctx(
            "fiber_gen",
            "        spawn {\n            for _ in gen() {}\n        }\n",
            dead,
        ),
        ctx(
            "fiber_update",
            "        spawn {\n            s.update(bump)\n        }\n",
            dead,
        ),
        ctx(
            "job",
            "        ex := Executor.new(1)\n        _ := ex.submit(fn(_): job())\n        ex.shutdown()\n",
            dead,
        ),
        ctx(
            "job_cb",
            "        ex := Executor.new(1)\n        _ := ex.submit(fn(_): job_cb())\n        ex.shutdown()\n",
            dead,
        ),
    ]
}

const SOCK_PRELUDE: &str = "ln := must(net.listen(\"127.0.0.1:0\"))
c := must(net.connect(must(ln.addr())))
peer := must(ln.accept())";
const FIFO_PRELUDE: &str = "_ := must(process.run_args(\"mkfifo\", [\"fifo\"]))";
const HTTP_PRELUDE: &str = "hl := must(net.listen(\"127.0.0.1:0\"))
url := \"http://\" + must(hl.addr()) + \"/\"";
const HTTP_SIB: &str = "            conn := must(hl.accept())
            _ := conn.read(1024)
            _ := conn.write(\"HTTP/1.1 200 OK\\r\\nContent-Length: 0\\r\\nConnection: close\\r\\n\\r\\n\")
            conn.close()
";

fn ops() -> Vec<Op> {
    use Sat::*;
    let op = |name, body, sib, prelude, stdin, sats| Op {
        name,
        body,
        sib,
        prelude,
        stdin,
        sats,
    };
    let send7 = "            ch.send(7)\n";
    let drain = "            _ := fc.recv()\n            _ := fc.recv()\n";
    vec![
        op(
            "recv",
            "    print(must(ch.recv()))",
            send7,
            "",
            false,
            &[(Sibling, "7\n"), (Nothing, "")],
        ),
        op(
            "send",
            "    fc.send(1)\n    fc.send(2)\n    print(\"sent\")",
            drain,
            "",
            false,
            &[(Sibling, "sent\n"), (Nothing, "")],
        ),
        op(
            "wait_recv",
            "    wait {\n        v := ch.recv(): print(must(v))\n    }",
            send7,
            "",
            false,
            &[(Sibling, "7\n"), (Nothing, "")],
        ),
        op(
            "wait_timer",
            "    wait {\n        _ := time.timer(20).recv(): print(\"t\")\n    }",
            "",
            "",
            false,
            &[(Deadline, "t\n")],
        ),
        op(
            "wait_recv_timer",
            "    wait {\n        v := ch.recv(): print(must(v))\n        _ := time.timer(20).recv(): print(\"t\")\n    }",
            "",
            "",
            false,
            &[(Deadline, "t\n")],
        ),
        // A closed drained arm is ready: it is picked ahead of the timer and binds `!RecvError`.
        op(
            "wait_closed_timer",
            "    cc := Channel[int](1)\n    cc.close()\n    wait {\n        v := cc.recv(): print(show(v))\n        _ := time.timer(20).recv(): print(\"t\")\n    }",
            "",
            "",
            false,
            &[(Deadline, "err receiving on a closed channel\n")],
        ),
        op(
            "wait_send",
            "    fc.send(1)\n    wait {\n        fc.send(2): print(\"sent\")\n    }",
            drain,
            "",
            false,
            &[(Sibling, "sent\n"), (Nothing, "")],
        ),
        // D5: two off arms (a ready recv, a send with room) ahead of the live arm. The live
        // (third) arm must fire, and with nothing to satisfy it the off arms do not count.
        op(
            "wait_guarded",
            "    cc := Channel[int](1)\n    cc.send(5)\n    wait {\n        v := cc.recv() if n > 0: print(must(v))\n        cc.send(6) if n > 0: print(\"s\")\n        w := ch.recv(): print(must(w))\n    }",
            send7,
            "",
            false,
            &[(Sibling, "7\n"), (Nothing, "")],
        ),
        // D5: every arm off and no `else`: the same fault at once in every context.
        op(
            "wait_all_off",
            "    cc := Channel[int](1)\n    cc.send(5)\n    wait {\n        v := cc.recv() if n > 0: print(must(v))\n        cc.send(6) if n > 0: print(\"s\")\n    }",
            "",
            "",
            false,
            &[(Nothing, "")],
        ),
        op(
            "sleep",
            "    time.sleep_ms(20)\n    print(\"slept\")",
            "",
            "",
            false,
            &[(Deadline, "slept\n")],
        ),
        op(
            "stdin",
            "    match io.input(\"\") {\n        ?l: print(l)\n        None: print(\"eof\")\n    }",
            "",
            "",
            true,
            &[(Sibling, "x\n")],
        ),
        op(
            "socket",
            "    print(show(peer.read(2)))",
            "            time.sleep_ms(50)\n            _ := c.write(\"hi\")\n",
            SOCK_PRELUDE,
            false,
            &[(Sibling, "ok\n")],
        ),
        op(
            "shutdown",
            "    ex2 := Executor.new(1)\n    _ := ex2.submit(fn(_): recv_job())\n    ex2.shutdown()\n    print(\"done\")",
            send7,
            "",
            false,
            &[(Sibling, "7\ndone\n")],
        ),
        op(
            "guard",
            "    g.update(inc)\n    print(\"upd\")",
            "            g.update(hold)\n",
            "",
            false,
            &[(Sibling, "upd\n")],
        ),
        op(
            "bare_timer",
            "    _ := time.timer(20).recv()\n    ch.send(3)",
            "            print(must(ch.recv()))\n",
            "",
            false,
            &[(Deadline, "3\n")],
        ),
        op(
            "nested",
            "    parallel {\n        spawn {\n            print(must(ch.recv()))\n        }\n    }",
            send7,
            "",
            false,
            &[(Sibling, "7\n"), (Nothing, "")],
        ),
        op(
            "task_get",
            "    ex3 := Executor.new(1)\n    t := ex3.submit(fn(_): recv7())\n    match t.get() {\n        ?v: print(v)\n        !e: print(e.error())\n    }\n    ex3.shutdown()",
            send7,
            "",
            false,
            &[(Sibling, "7\n")],
        ),
        op(
            "http",
            "    match request.get(url, timeout_ms=3000) {\n        ?r: print(r.status)\n        !e: print(\"err \" + e.error())\n    }",
            HTTP_SIB,
            HTTP_PRELUDE,
            false,
            &[(Sibling, "200\n")],
        ),
        op(
            "file",
            "    print(must(fs.read_file(\"fifo\")))",
            "            time.sleep_ms(50)\n            _ := fs.write_file(\"fifo\", \"hi\")\n",
            FIFO_PRELUDE,
            false,
            &[(Sibling, "hi\n")],
        ),
    ]
}

/// The expected outcome of `op` in `ctx` with `sat`: `out`, unless a documented table cell
/// (`docs/reference/concurrency/` "Blocking-context table") says otherwise.
fn expect(op: &Op, ctx: &Ctx, sat: Sat, out: &'static str) -> Expect {
    // TICKET-185: a full send (or a `wait` send arm) under a host frame blocks on its offer, as
    // Go blocks, so it takes the generic rule below.
    // A stuck nested nursery leaves every task of the run asleep: Go faults, and so does every
    // context.
    if op.name == "nested" && sat == Sat::Nothing {
        return Expect::Fault(DEADLOCK);
    }
    // Guards are checked once, so an all-off `wait` can never finish: it faults before any park.
    // An Executor job's fault lands in its `Task`, which the job contexts discard.
    if op.name == "wait_all_off" {
        return if ctx.name.starts_with("job") {
            Expect::Out("")
        } else {
            Expect::Fault("every arm is off")
        };
    }
    match sat {
        Sat::Nothing => ctx.nothing,
        _ => Expect::Out(out),
    }
}

fn cells() -> Vec<Cell> {
    let mut v = Vec::new();
    for ctx in contexts() {
        for op in ops() {
            for &(sat, out) in op.sats {
                // The bare timer's sibling is the parked receiver its fiber sends to.
                let with_sib =
                    (sat == Sat::Sibling || op.name == "bare_timer") && !op.sib.is_empty();
                let sib = if with_sib {
                    format!("        spawn {{\n{}        }}\n", op.sib)
                } else {
                    String::new()
                };
                // A main-thread call blocks the parallel body, so its sibling is spawned first; a
                // fiber's sibling is spawned after it, so at T=1 the op runs before its satisfier.
                let body = if ctx.call.starts_with("        spawn {") {
                    format!("{}{sib}", ctx.call)
                } else {
                    format!("{sib}{}", ctx.call)
                };
                let src = PROGRAM
                    .replace("{OP}", op.body)
                    .replace("{PRELUDE}", op.prelude)
                    .replace("{BODY}", &body);
                v.push(Cell {
                    name: format!("{}/{}/{:?}", op.name, ctx.name, sat),
                    src,
                    stdin: op.stdin,
                    seeds: sat == Sat::Sibling,
                    expect: expect(&op, &ctx, sat, out),
                });
            }
        }
    }
    v
}

/// `demotes=<n>` from the `[sched-stats]` line `CHEZZI_SCHED_STATS=1` prints (`None` if missing).
fn demotes(err: &str) -> Option<usize> {
    err.lines()
        .filter_map(|l| l.strip_prefix("[sched-stats] "))
        .flat_map(|l| l.split(' '))
        .find_map(|f| f.strip_prefix("demotes="))
        .and_then(|n| n.parse().ok())
}

/// Runs one cell at every worker count (and seeds 1..3 at T=1/T=2 for a sibling cell); returns
/// one line per miss.
fn check_cell(c: &Cell) -> Vec<String> {
    let mut runs: Vec<(&str, Option<u32>)> = vec![("1", None), ("2", None), ("0", None)];
    if c.seeds {
        for t in ["1", "2"] {
            for s in 1..=3 {
                runs.push((t, Some(s)));
            }
        }
    }
    let limit = Duration::from_secs(10);
    let tag = c.name.replace('/', "-");
    let mut misses = Vec::new();
    for (t, seed) in runs {
        let got = run_with(&tag, &c.src, t, seed, c.stdin, limit);
        // A wait parks its task, as in Go (Go 1.27: no new thread per waiter). Only a stdin read
        // is a blocking syscall, which hands off its worker in Go too.
        if let Some((_, _, err)) = &got
            && !c.stdin
        {
            let d = demotes(err);
            if d != Some(0) {
                misses.push(format!(
                    "{} T={t} seed={seed:?}: [sched-stats] demotes={d:?}; expected Some(0)",
                    c.name
                ));
            }
        }
        let ok = match (&got, c.expect) {
            (Some((0, out, _)), Expect::Out(w)) => out == w,
            (Some((code, _, err)), Expect::Fault(w)) => *code != 0 && err.contains(w),
            _ => false,
        };
        if !ok {
            let what = match got {
                None => "hang".to_string(),
                Some((code, out, err)) => format!(
                    "rc={code} stdout={out:?} stderr={:?}",
                    err.chars().take(160).collect::<String>()
                ),
            };
            misses.push(format!(
                "{} T={t} seed={seed:?}: {what}; expected {:?}",
                c.name, c.expect
            ));
        }
    }
    misses
}

// One test per blocking op, in every context.
grid_tests!(OPS in every_context: [recv, send, wait_recv, wait_timer, wait_recv_timer, wait_closed_timer, wait_send, wait_guarded, wait_all_off, sleep, stdin, socket, shutdown, guard, bare_timer, nested, task_get, http, file] => crate::blocking_context_grid::assert_op);

/// The row of [`OPS`] that a cell belongs to: the first part of its name.
fn op_of(c: &Cell) -> &str {
    c.name.split('/').next().expect("an op")
}

#[test]
fn every_op_has_a_test() {
    assert_rows(OPS, cells().iter().map(op_of));
}

/// One blocking op × every execution context × {sibling, deadline, nothing}, each at T=1, T=2
/// and T=0 (plus seeds 1..3 at T=1/T=2 for a sibling cell), against the Go answer for the cell
/// or a documented table cell. Red on base: C1, E1-E4, X1, X1-cb, X2, F1 and the (d)
/// wait-send-arm cells in main/job callbacks.
fn assert_op(op: &str) {
    let mut cells = cells();
    cells.retain(|c| op_of(c) == op);
    let misses = spread_cells(4, cells.len(), |i| check_cell(&cells[i]));
    assert!(
        misses.is_empty(),
        "{} misses over {} cells:\n{}",
        misses.len(),
        cells.len(),
        misses.join("\n")
    );
}
