//! The counts a wait registers come from one table, `block::wait_steps`; the one deadlock verdict
//! reads the run's awake count. This grid runs each wait kind in each context a program reaches,
//! as a genuine deadlock and as a live program, at `CHEZZI_THREADS` 1, 2 and the default. One test
//! per (op, context). The `Builder` context is not a cell: a program reaches it only when the OS
//! refuses the eager nursery's drainer thread.
//!
//! Expected results are Go 1.27 run output of the same shapes (`GOMAXPROCS=1` and 4): every dead
//! cell prints `fatal error: all goroutines are asleep - deadlock!`, every live cell prints its
//! value, and a `select` with a `time.After` arm takes the timer. Under the one global check (plan
//! 2026-11-17) every dead cell has every task asleep and ends with `deadlock: every task is
//! blocked`, exit 1, as Go's does:
//! - `main_cb` (main inside a `map` callback): the callback runs as a frame and parks (W23-1's
//!   narrowing), so a dead wait there is all asleep too (Go twin: fatal, all asleep).
//! - `job` reports the deadlock of a job's own wait, main listed at its `t.get()`, as Go does.
//! - `main_defer` (main's `defer:`) reports the deadlock, as Go's deferred receive does.
//!
//! Each program's `time.sleep_ms` delays a feeder; a cell's outcome does not depend on the order of
//! the feed and the wait.

#[path = "support/grid_tests.rs"]
#[macro_use]
mod grid_tests;
#[path = "support/hang_deadline.rs"]
mod hang_deadline;

const PRELUDE: &str = "import std.time
import Shared from std.concurrency
import Executor from std.concurrency.executor

fn feed(c: Channel[int]) {
    time.sleep_ms(50)
    c.send(1)
}

fn drain(c: Channel[int]) {
    time.sleep_ms(50)
    _ := c.recv()
}

fn started(g: Channel[int]) -> int {
    g.send(1)
    return 0
}

fn take(c: Channel[int]) -> int {
    v := c.recv() else: panic(\"c closed\")
    return v
}

fn hold(s: Shared[int], c: Channel[int], g: Channel[int]) {
    s.update(fn(x: int) -> int: x + started(g) + take(c))
}

fn blockr(c: Channel[int]) {
    _ := c.recv()
}

fn noop() {}

fn runner(c: Channel[int], s: Shared[int], g: Channel[int]) {
    v := op(c, s, g)
    print(\"r {v}\")
}

fn runner_cb(c: Channel[int], s: Shared[int], g: Channel[int]) {
    ys := [0].map(fn(i: int) -> int: op(c, s, g))
    print(\"r {ys[0]}\")
}

";

/// The body of `fn op` for each wait kind, and the feeder that ends it in a live cell.
fn op_body(op: &str) -> (&'static str, &'static str) {
    match op {
        "recv" => (
            "    v := c.recv() else: panic(\"c closed\")\n    return v\n",
            "feed",
        ),
        "send" => ("    c.send(1)\n    c.send(2)\n    return 0\n", "drain"),
        "wait" => (
            "    wait {\n        r := c.recv() {\n            v := r else: panic(\"c closed\")\n            return v\n        }\n    }\n    return 0\n",
            "feed",
        ),
        "wait_timer" => (
            "    t := time.timer(150)\n    wait {\n        r := c.recv() {\n            v := r else: panic(\"c closed\")\n            return v\n        }\n        _ := t.recv() {\n            return 9\n        }\n    }\n    return 0\n",
            "feed",
        ),
        "guard" => (
            "    _ := g.recv()\n    s.update(fn(x: int) -> int: x + 1)\n    return s.get()\n",
            "feed",
        ),
        "join" => (
            "    ex := Executor.new(1)\n    _ := ex.submit(fn(_): blockr(c))\n    ex.shutdown()\n    return 0\n",
            "feed",
        ),
        "nursery" => (
            "    parallel {\n        spawn blockr(c)\n    }\n    return 0\n",
            "feed",
        ),
        other => panic!("no op {other}"),
    }
}

/// Where `op` runs, as the lines of `main`.
fn ctx_lines(ctx: &str) -> &'static str {
    match ctx {
        "main" => "    v := op(c, s, g)\n    print(\"r {v}\")\n",
        "body" => {
            "    parallel {\n        spawn noop()\n        v := op(c, s, g)\n        print(\"r {v}\")\n    }\n"
        }
        "task" => "    parallel {\n        spawn runner(c, s, g)\n    }\n",
        "task_cb" => "    parallel {\n        spawn runner_cb(c, s, g)\n    }\n",
        "job" => {
            "    jx := Executor.new(1)\n    t := jx.submit(fn(_) -> int: op(c, s, g))\n    match t.get() {\n        ?v: print(\"r {v}\")\n        !e: print(\"e {e.error()}\")\n    }\n"
        }
        "main_cb" => {
            "    ys := [0].map(fn(i: int) -> int: op(c, s, g))\n    print(\"r {ys[0]}\")\n"
        }
        "main_defer" => "    defer {\n        v := op(c, s, g)\n        print(\"r {v}\")\n    }\n",
        other => panic!("no context {other}"),
    }
}

fn program(op: &str, ctx: &str, live: bool) -> String {
    let (body, feeder) = op_body(op);
    let mut p = format!(
        "{PRELUDE}fn op(c: Channel[int], s: Shared[int], g: Channel[int]) -> int {{\n{body}\n}}\nfn main() {{\n    c := Channel[int](1)\n    s := Shared(0)\n    g := Channel[int](1)\n    fx := Executor.new(1)\n    hx := Executor.new(1)\n"
    );
    if op == "guard" {
        p.push_str("    _ := hx.submit(fn(_): hold(s, c, g))\n");
    }
    if live {
        p.push_str(&format!("    _ := fx.submit(fn(_): {feeder}(c))\n"));
    }
    p.push_str(ctx_lines(ctx));
    p.push_str("}\nmain()\nprint(\"end\")\n");
    p
}

/// What a cell must print or report.
enum Want {
    /// exit 0, one of these `r` lines, then `end`
    Settles(&'static [&'static str]),
    /// exit 1 with the one deadlock header
    Deadlock,
}

fn want(op: &str, live: bool) -> Want {
    if op == "wait_timer" {
        return Want::Settles(if live { &["r 1", "r 9"] } else { &["r 9"] });
    }
    if live {
        return Want::Settles(match op {
            "recv" | "wait" => &["r 1"],
            "guard" => &["r 2"],
            _ => &["r 0"],
        });
    }
    Want::Deadlock
}

fn cell(op: &str, ctx: &str) {
    let dir =
        std::env::temp_dir().join(format!("chz-wait-counts-{}-{op}-{ctx}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut misses = Vec::new();
    for live in [false, true] {
        let path = dir.join(format!("{}.chz", if live { "live" } else { "dead" }));
        std::fs::write(&path, program(op, ctx, live)).unwrap();
        for threads in [Some("1"), Some("2"), None] {
            let got = hang_deadline::run_with_hang_deadline(&path, threads);
            let shown = match &got {
                None => "killed at the deadline".to_string(),
                Some(o) => format!(
                    "status {:?}\n--stdout--\n{}--stderr--\n{}",
                    o.status.code(),
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                ),
            };
            let deadlock = got.as_ref().is_some_and(|o| {
                o.status.code() == Some(1)
                    && String::from_utf8_lossy(&o.stderr)
                        .contains("deadlock: every task is blocked")
            });
            let ok = match want(op, live) {
                Want::Settles(lines) => got.as_ref().is_some_and(|o| {
                    let out = String::from_utf8_lossy(&o.stdout);
                    o.status.success() && lines.iter().any(|l| out == format!("{l}\nend\n"))
                }),
                Want::Deadlock => deadlock,
            };
            if !ok {
                misses.push(format!(
                    "{op} x {ctx} x {} at CHEZZI_THREADS={threads:?}: {shown}",
                    if live { "live" } else { "dead" }
                ));
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(misses.is_empty(), "{}", misses.join("\n\n"));
}

grid_tests!(OPS x CTXS: [recv, send, wait, wait_timer, guard, join, nursery]
    x [main, body, task, task_cb, job, main_cb, main_defer] => crate::cell);
