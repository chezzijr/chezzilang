//! TICKET-188 (W17 Family B): a child task's fault must reach its blocked owner at every wait, the
//! way cancellation does. One row per `WaitSpec` row of `TABLE` in `src/vm/block.rs` (plus a CPU
//! loop), times every owner kind, times every context. `vm::block::tests::
//! every_wait_spec_has_an_owner_fault_grid_row` fails when a spec has no row here.
//!
//! "Cut" means no line after the op prints; a self-ending op's own satisfier fires at
//! one of the `*DEADLINE_MS` constants, well past the child's 50 ms fault. CPython
//! `asyncio.TaskGroup` cancels the body at once; Go's `panic` ends the process at 50 ms. A `defer`
//! body is never cut (it is uncancellable).

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[path = "support/child_end.rs"]
mod child_end;
#[path = "support/grid_tests.rs"]
#[macro_use]
mod grid_tests;
#[path = "support/spread.rs"]
mod spread;

use child_end::end_within;
use spread::spread_cells;

/// Runs `src` at `threads` workers; `None` = still running after `limit` (killed). With `stdin`,
/// stdin is a pipe that receives one line, [`FED_LINE`], when the program prints [`FAULT_SEEN`] and is
/// then held open until the program ends.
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
        "chz-t188-{name}-{threads}-{}-{n}",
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
        .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(s) = seed {
        cmd.env("CHEZZI_SCHED_SEED", s.to_string());
    } else {
        cmd.env_remove("CHEZZI_SCHED_SEED");
    }
    let mut child = cmd.spawn().expect("spawn chezzi");
    // A blocking stdin read has no checkpoint until it returns (generated `std.io` docs; Go's
    // `os.Stdin.Read` and CPython's `input()` are not cancelled either),
    // so the Stdin row is satisfied after the child's fault and the cut is judged AT the return.
    let mut held_stdin = child.stdin.take();
    let mut stdout = BufReader::new(child.stdout.take().expect("stdout piped"));
    let reader = std::thread::spawn(move || {
        let mut out = String::new();
        loop {
            let line = out.len();
            if stdout.read_line(&mut out).expect("read stdout") == 0 {
                return out;
            }
            if out[line..].trim_end() == FAULT_SEEN
                && let Some(w) = held_stdin.as_mut()
            {
                // The program may already be gone (a cut), so a broken pipe is not a failure.
                let _ = w.write_all(format!("{FED_LINE}\n").as_bytes());
                let _ = w.flush();
            }
        }
    });
    let (status, _, err) = end_within(child, limit);
    let out = reader.join().expect("stdout reader thread");
    let _ = std::fs::remove_dir_all(&dir);
    status.map(|s| (s.code().unwrap_or(-1), out, err))
}

/// The deadline of a self-ending op in a `defer`, in ms: that body is never cut and runs to its end,
/// so the deadline only has to outlast the child's 50 ms fault.
const DEADLINE_MS: &str = "600";

/// The same for an op that the fault cuts but that still holds the process until it ends: a C call,
/// and a job on the blocking pool. Each run waits for it, so it only outlasts most stalls (see
/// [`CUT_DEADLINE_MS`]).
const HELD_DEADLINE_MS: &str = "2000";

/// The deadline of a self-ending op that the fault cuts, in ms. A stall of the whole process that
/// passes both times lets the op end first, so it is longer than any stall. No run waits for it.
const CUT_DEADLINE_MS: &str = "9000";

/// The one line the Stdin row's pipe receives after [`FAULT_SEEN`]. A cut owner never prints it.
const FED_LINE: &str = "fedline";

/// What a Stdin row's program prints when its child's fault has landed (see [`owner_text`]).
const FAULT_SEEN: &str = "fault seen";

/// One blocking op: `spec` is its `TABLE` name in `src/vm/block.rs` (or `"Cpu"`), `body` the text
/// of `fn op`, `prelude` top-level setup, `self_ends` = the op returns on its own deadline.
struct Row {
    spec: &'static str,
    body: &'static str,
    prelude: &'static str,
    self_ends: bool,
    stdin: bool,
}

const SOCK_PRELUDE: &str = "ln := must(net.listen(\"127.0.0.1:0\"))
c := must(net.connect(must(ln.addr())))
peer := must(ln.accept())";
const FIFO_PRELUDE: &str = "_ := must(process.run_args(\"mkfifo\", [\"fifo\"]))";
const HTTP_PRELUDE: &str = "hl := must(net.listen(\"127.0.0.1:0\"))
url := \"http://\" + must(hl.addr()) + \"/\"";
const GUARD_PRELUDE: &str = "hx := Executor.new(1)
hx.submit(fn(_): holder())
time.sleep_ms(20)";

/// The defaults every row overrides.
const R: Row = Row {
    spec: "",
    body: "",
    prelude: "",
    self_ends: false,
    stdin: false,
};

fn rows() -> Vec<Row> {
    vec![
        Row {
            spec: "Recv",
            body: "    print(ch.recv())",
            ..R
        },
        Row {
            spec: "Timer",
            body: "    _ := time.timer(DL).recv()",
            self_ends: true,
            ..R
        },
        Row {
            spec: "Send",
            body: "    fc.send(1)\n    fc.send(2)",
            ..R
        },
        Row {
            spec: "Wait",
            body: "    wait {\n        v := ch.recv(): print(v)\n    }",
            ..R
        },
        Row {
            spec: "Wait+send",
            body: "    fc.send(1)\n    wait {\n        fc.send(2): print(\"sent\")\n    }",
            ..R
        },
        Row {
            spec: "Wait+deadline",
            body: "    wait {\n        v := ch.recv(): print(v)\n        _ := time.timer(DL).recv(): print(\"t\")\n    }",
            self_ends: true,
            ..R
        },
        Row {
            spec: "Wait+deadline+send",
            body: "    fc.send(1)\n    wait {\n        fc.send(2): print(\"sent\")\n        _ := time.timer(DL).recv(): print(\"t\")\n    }",
            self_ends: true,
            ..R
        },
        Row {
            spec: "Sleep",
            body: "    time.sleep_ms(DL)",
            self_ends: true,
            ..R
        },
        Row {
            spec: "Offload",
            body: "    _ := must(process.spawn_child(\"sh\", [\"-c\", \"sleep 0.DL; echo x > fifo\"]))\n    print(show(io.read_file(\"fifo\")))",
            prelude: FIFO_PRELUDE,
            self_ends: true,
            ..R
        },
        // A held request parks as a socket does.
        Row {
            spec: "Socket",
            body: "    print(show(request.get(url, timeout_ms=DL)))",
            prelude: HTTP_PRELUDE,
            self_ends: true,
            ..R
        },
        Row {
            spec: "HostFd",
            body: "    print(io.input(\"\"))",
            self_ends: true,
            stdin: true,
            ..R
        },
        Row {
            spec: "Socket",
            body: "    peer.set_timeout(?DL)\n    print(show(peer.read(10)))",
            prelude: SOCK_PRELUDE,
            self_ends: true,
            ..R
        },
        Row {
            spec: "Socket",
            body: "    print(show(ln.accept(?DL)))",
            prelude: SOCK_PRELUDE,
            self_ends: true,
            ..R
        },
        Row {
            spec: "Socket",
            body: "    print(show(c.write(\"x\".repeat(8388608))))",
            prelude: SOCK_PRELUDE,
            ..R
        },
        Row {
            spec: "Socket",
            body: "    print(show(net.connect(\"10.255.255.1:9\")))",
            ..R
        },
        Row {
            spec: "Guard",
            body: "    g.update(inc)",
            prelude: GUARD_PRELUDE,
            ..R
        },
        Row {
            spec: "Join",
            body: "    ex2 := Executor.new(1)\n    _ := ex2.submit(fn(_): recv_job())\n    ex2.shutdown()",
            ..R
        },
        Row {
            spec: "Nursery",
            body: "    parallel {\n        spawn {\n            print(ch.recv())\n        }\n    }",
            ..R
        },
        Row {
            spec: "Extern",
            body: "    _ := usleep(DL000)",
            prelude: "extern \"libc\" {\n    fn usleep(us: int) -> int\n}",
            self_ends: true,
            ..R
        },
        Row {
            spec: "Cpu",
            body: "    while true {}",
            ..R
        },
    ]
}

const PROGRAM: &str = "import Iterator from std.iter\nimport std.concurrency\nimport Shared from std.concurrency\nimport Executor from std.concurrency.executor
import std.time
import std.io
import std.net\nimport Socket from std.net
import std.process
import std.request
ch := Channel[int](0)
fc := Channel[int](1)
s := Shared[int](0)
g := Shared[int](0)
sink := Channel[int](0)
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
}\nfn inc(v: int) -> int {
    return v + 1
}\nfn hold3s(v: int) -> int {
    time.sleep_ms(3000)
    return v
}\nfn holder() {
    g.update(hold3s)
}\nfn recv_job() {
    print(ch.recv())
}
{OWNER}";

/// The child every owner spawns: it faults at 50 ms.
const CHILD: &str = "spawn {\n    time.sleep_ms(50)\n    panic(\"boom\")\n}";

/// Contexts: the `{CTX}` text that reaches `op`.
const CONTEXTS: [(&str, &str); 5] = [
    ("plain", "_ := op(0)"),
    ("callback", "_ := [0].map(op)"),
    ("generator", "for _ in gen() {}"),
    ("update", "s.update(bump)"),
    ("defer", "viadefer()"),
];

/// `text` with every line indented by `n` spaces.
fn indent(text: &str, n: usize) -> String {
    let pad = " ".repeat(n);
    text.lines().map(|l| format!("{pad}{l}\n")).collect()
}

/// The owner text: spawn the faulting child (and, for a Stdin row, a witness first), run the
/// op in its context, then print `after`.
fn owner_text(ctx: &str, stdin: bool) -> String {
    // A sibling the fault cancels: its line shows that the fault has landed.
    let witness = if stdin {
        format!(
            "spawn {{\n    defer {{\n        print(\"{FAULT_SEEN}\")\n    }}\n    time.sleep_ms(5000)\n}}\n"
        )
    } else {
        String::new()
    };
    format!("{witness}{CHILD}\n{ctx}\nprint(\"after\")")
}

/// The top-level program text for an owner kind.
fn owner_src(kind: &str, ctx: &str, stdin: bool) -> String {
    let body = owner_text(ctx, stdin);
    match kind {
        "main_body" => format!("parallel {{\n{}\n}}", indent(&body, 4)),
        "fn_in_main" => format!(
            "fn owner() {{\n    parallel {{\n{}    }}\n}}\nowner()\n",
            indent(&body, 8)
        ),
        "spawned_owner" => format!(
            "fn owner() {{\n    parallel {{\n{}{}    }}\n}}\nparallel {{\n    spawn {{\n        owner()\n    }}\n    spawn {{\n        \
             time.sleep_ms(300)\n        sink.send(1)\n        print(\"sibling sent\")\n    }}\n}}\n",
            indent(&body, 8),
            indent("print(sink.recv())", 8),
        ),
        "fiber_nested" => format!(
            "parallel {{\n    spawn {{\n        parallel {{\n{}\n        }}\n    }}\n}}",
            indent(&body, 12)
        ),
        "executor_job" => format!(
            "fn owner_job() {{\n    parallel {{\n{}    }}\n}}\nex := Executor.new(1)\nt := ex.submit(fn(_): owner_job())\nex.shutdown()\nmatch t.get() {{\n    ?_ {{}}\n    !e: panic(e.error())\n}}\n",
            indent(&body, 8)
        ),
        _ => unreachable!("owner kind {kind}"),
    }
}

/// What a cell must do.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Expect {
    /// non-zero exit, `boom` on stderr, neither `after` nor `sibling sent` on stdout
    Cut,
    /// non-zero exit, `boom` on stderr, `after` on stdout (the op was never cut)
    NotCut,
}

struct Cell {
    name: String,
    src: String,
    stdin: bool,
    /// the `plain` context: also runs at T=1, T=2 and seeds
    plain: bool,
    expect: Expect,
}

fn cells(kind: &str) -> Vec<Cell> {
    let mut v = Vec::new();
    for (i, row) in rows().into_iter().enumerate() {
        for (cname, ctx) in CONTEXTS {
            // A `defer` is never cut, so only an op that ends on its own can finish there.
            if cname == "defer" && !row.self_ends {
                continue;
            }
            let expect = if cname == "defer" {
                Expect::NotCut
            } else {
                Expect::Cut
            };
            let deadline = if expect == Expect::NotCut {
                DEADLINE_MS
            } else if matches!(row.spec, "Extern" | "Offload") {
                HELD_DEADLINE_MS
            } else {
                CUT_DEADLINE_MS
            };
            let src = PROGRAM
                .replace("{PRELUDE}", row.prelude)
                .replace("{OP}", &row.body.replace("DL", deadline))
                .replace("{OWNER}", &owner_src(kind, ctx, row.stdin));
            v.push(Cell {
                name: format!("{}#{i}/{kind}/{cname}", row.spec),
                src,
                stdin: row.stdin,
                plain: cname == "plain",
                expect,
            });
        }
    }
    v
}

/// Runs one cell at T=0, and a `plain` cell also at T=1, T=2 and seeds 1..2 at T=1/T=2; returns
/// one line per miss.
fn check_cell(c: &Cell) -> Vec<String> {
    let mut runs: Vec<(&str, Option<u32>)> = vec![("0", None)];
    if c.plain {
        runs.extend([("1", None), ("2", None)]);
        for t in ["1", "2"] {
            for s in 1..=2 {
                runs.push((t, Some(s)));
            }
        }
    }
    let tag: String = c
        .name
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let mut misses = Vec::new();
    for (t, seed) in runs {
        let start = Instant::now();
        let got = run_with(&tag, &c.src, t, seed, c.stdin, Duration::from_secs(10));
        let ms = start.elapsed().as_millis();
        let ok = match (&got, c.expect) {
            (Some((code, out, err)), Expect::Cut) => {
                *code != 0
                    && err.contains("boom")
                    && !out.contains("after")
                    && !out.contains("sibling sent")
                    && !out.contains(FED_LINE)
            }
            (Some((code, out, err)), Expect::NotCut) => {
                *code != 0 && err.contains("boom") && out.contains("after")
            }
            (None, _) => false,
        };
        if !ok {
            let what = match got {
                None => "hang (killed after 10s)".to_string(),
                Some((code, out, err)) => format!(
                    "rc={code} stdout={out:?} stderr={:?} after {ms} ms",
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

// Every blocking op × every owner kind × every context, at T=0; the `plain` context also at T=1,
// T=2 and seeds. A child's fault must cut its owner wherever it waits.
grid_tests!(OWNERS in every_op_and_context: [main_body, fn_in_main, spawned_owner, fiber_nested, executor_job] => crate::assert_owner);

fn assert_owner(kind: &str) {
    let cells = cells(kind);
    let misses = spread_cells(4, cells.len(), |i| check_cell(&cells[i]));
    assert!(
        misses.is_empty(),
        "{} misses over {} cells:\n{}",
        misses.len(),
        cells.len(),
        misses.join("\n")
    );
}
