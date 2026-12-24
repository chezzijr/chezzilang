//! The cancel-wake grid (plan 2026-11-21-cancel-is-a-wake): every wait kind x every cancel source
//! x `CHEZZI_THREADS` {1, 2, unset}. A cancel must end the wait it covers by waking it, never by a
//! 5 ms poll: each cell prints its golden output and reports `ticks=0`, the last field of the
//! `CHEZZI_SCHED_STATS=1` line (every 5 ms re-arm or poll wakeup a wait took to notice a halt).
//! The one exception is a demoted socket wait, which keeps its 5 ms `poll(2)` cap (owner,
//! 2026-11-21): its `ticks` is not checked.
//!
//! Each cell runs the debug binary under a watchdog. Its exit code, stdout and stderr (minus the
//! `[sched-stats]` line) must equal the literal golden in [`GOLDEN`], recorded from the base
//! binary built at `615881a3` (one engine: never compared against a second run). Every cell runs;
//! the test fails once at the end with the list of red cells.
//!
//! Wait kinds (`waiter` signals `ready`, then waits; a `hooked` kind waits inside a map-key `hash`
//! hook, so the wait demotes):
//!
//! | kind | the wait | demoted |
//! |---|---|---|
//! | `sleep` | `time.sleep_ms(3000)` | no |
//! | `recv` | `never.recv()` | no |
//! | `send` | `never.send(1)` on an unbuffered channel | no |
//! | `wait` | `wait:` on two silent channels | no |
//! | `guard` | `s.update(..)` while `holder` holds `s` | no |
//! | `exec_join` | `shutdown()` of an Executor whose job waits in `recv()` | no |
//! | `nursery_join` | the join of a `parallel:` whose task waits in `recv()` | no |
//! | `d_recv`, `d_send`, `d_wait`, `d_sleep`, `d_guard`, `d_exec_join`, `d_nursery_join` | the same wait in a `hash` hook | yes |
//! | `d_socket` | `peer.read(1)` in a `hash` hook, the peer sends nothing | yes |
//!
//! Sources (where the waiter runs):
//!
//! | source | the waiter runs | the cancel |
//! |---|---|---|
//! | `fault` | a `parallel:` task under `recover:` | a sibling's `panic("boom")` |
//! | `exit` | a `parallel:` task | a sibling's `os.exit(3)` |
//! | `timeout` | a `parallel:` task of a test fn | `chezzi test --timeout=200` |
//! | `job_exit` | an Executor job (a daemon) | main's `os.exit(3)` |
//! | `main_heap` | an Executor job of a test fn | the test fn's own allocation passes `--max-heap=8000000` |
//!
//! Every source runs with every kind (75 pairs, each at 3 worker counts). A guard kind's `holder`
//! runs where the waiter runs (a sibling task, or a job of the same Executor).
//! The cancel lands after `ready` plus a 50 ms timer (a timer recv parks with one timer: no
//! ticks). Under `timeout` a sibling waits on a 5 s timer, so the run is not a deadlock.
//!
//! Dropped sources (owner, 2026-12-02): `ex_cancel`, `task_cancel` and `backlog`. The first two
//! pinned the deleted "`ex.cancel()`/`t.cancel()` cuts a running job's parked wait"; a std pool's
//! cancel is cooperative, so a job parked in one of these waits is never woken and the run
//! deadlocks instead. The token's `done()` wake is pinned by `tests/chz/stdlib/cancel_test.chz`
//! (C5) and the pool's cancel rules by `tests/chz/stdlib/executor_std_test.chz`. `backlog` pinned
//! the over-memory trip on 600 jobs' output, which a daemon's buffered output no longer charges
//! until its worker ends (TICKET-302).
//!
//! Goldens: `CANCEL_WAKE_GRID_BASE=<base chezzi> cargo test --test cancel_wake_grid` runs that
//! binary instead and prints the table [`GOLDEN`] is pasted from.

use std::io::Read;
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[path = "support/spread.rs"]
mod spread;

use spread::spread_cells;

/// One wait kind.
struct Kind {
    name: &'static str,
    /// The wait runs inside a map-key `hash` hook, so it demotes.
    hooked: bool,
    /// The wait, unindented. It sends on `ready` just before it waits.
    wait: &'static str,
    /// A `holder` task holds the box `s` beside the waiter.
    holder: bool,
    /// A socket pair (`peer`) is opened at the top.
    socket: bool,
}

const fn kind(name: &'static str, hooked: bool, wait: &'static str) -> Kind {
    Kind {
        name,
        hooked,
        wait,
        holder: false,
        socket: false,
    }
}

const SLEEP: &str = "ready.send(1)\ntime.sleep_ms(3000)";
const RECV: &str = "ready.send(1)\n_ := never.recv()";
const SEND: &str = "ready.send(1)\nnever.send(1)";
const WAIT: &str = "ready.send(1)\nwait {\n    _ := never.recv(): print(\"arm 1\")\n    _ := never2.recv(): print(\"arm 2\")\n}";
const GUARD: &str = "_ := held.recv()\nready.send(1)\ns.update(fn(v: int) -> int: v + 1)";

const EXEC_JOIN: &str =
    "ex2 := Executor.new(1)\n_ := ex2.submit(fn(_): park())\nready.send(1)\nex2.shutdown()";
const NURSERY_JOIN: &str = "ready.send(1)\nparallel {\n    spawn park()\n}";

const KINDS: &[Kind] = &[
    kind("sleep", false, SLEEP),
    kind("recv", false, RECV),
    kind("send", false, SEND),
    kind("wait", false, WAIT),
    Kind {
        holder: true,
        ..kind("guard", false, GUARD)
    },
    kind("exec_join", false, EXEC_JOIN),
    kind("nursery_join", false, NURSERY_JOIN),
    kind("d_recv", true, RECV),
    kind("d_send", true, SEND),
    kind("d_wait", true, WAIT),
    kind("d_sleep", true, SLEEP),
    Kind {
        holder: true,
        ..kind("d_guard", true, GUARD)
    },
    kind("d_exec_join", true, EXEC_JOIN),
    kind("d_nursery_join", true, NURSERY_JOIN),
    Kind {
        socket: true,
        ..kind("d_socket", true, "ready.send(1)\n_ := peer.read(1)")
    },
];

const SOURCES: &[&str] = &["fault", "exit", "timeout", "job_exit", "main_heap"];

/// `CHEZZI_THREADS` per run; `None` leaves it unset (the default count).
const THREADS: &[Option<&str>] = &[Some("1"), Some("2"), None];

const HEAD: &str = "import std.time
import std.os
import std.net
import Shared from std.concurrency
import Executor from std.concurrency.executor

ready := Channel[int](1)
never := Channel[int](0)
never2 := Channel[int](0)

fn park() {
    _ := never.recv()
}
";

const HOLDER: &str = "
s := Shared[int](0)
held := Channel[int](1)
hold := Channel[int](0)

fn grab(v: int) -> int {
    held.send(1)
    _ := hold.recv()
    return v
}

fn holder() {
    s.update(grab)
}
";

const SOCKET: &str = "
fn must[T](r: T!) -> T {
    match r {
        ?v { return v }
        !e: panic(e.error())
    }
}

ln := must(net.listen(\"127.0.0.1:0\"))
c := must(net.connect(must(ln.addr())))
peer := must(ln.accept())
";

const HOOK: &str = "
import Eq, Hashable from std.cmp
struct H(Eq, Hashable) {
    n: int
    fn eq(self, other: H) -> bool { return self.n == other.n }
    fn hash(self) -> int {
        hooked()
        return self.n
    }
}
";

/// `text` with every line indented by `by` spaces.
fn indent(text: &str, by: usize) -> String {
    let pad = " ".repeat(by);
    text.lines().map(|l| format!("{pad}{l}\n")).collect()
}

/// The program of one cell, and its file name (`timeout` runs a test file).
fn program(k: &Kind, source: &str) -> (String, &'static str) {
    let mut s = String::from(HEAD);
    if k.holder {
        s.push_str(HOLDER);
    }
    if k.socket {
        s.push_str(SOCKET);
    }
    let body = if k.hooked {
        s.push_str(HOOK);
        s.push_str(&format!("\nfn hooked() {{\n{}\n}}", indent(k.wait, 4)));
        "m := {H(1): 2}\nprint(m[H(1)])"
    } else {
        k.wait
    };
    s.push_str(&format!(
        "\nfn waiter() {{\n    defer: print(\"defer ran\")\n{}    print(\"after wait\")\n}}\n\n",
        indent(body, 4)
    ));
    // The holder beside the waiter: a sibling task (8 or 12 spaces) or a job of `ex`.
    let sib = |by: usize| {
        if k.holder {
            indent("spawn holder()", by)
        } else {
            String::new()
        }
    };
    let job = if k.holder {
        "    _ := ex.submit(fn(_): holder())\n"
    } else {
        ""
    };
    // A holder job must run beside the waiter: the pool needs a second worker (the old unbounded
    // `Executor()` started one per job).
    let workers = if k.holder { 2 } else { 1 };
    let cut = "_ := ready.recv()\n_ := time.timer(50).recv()\n";
    let main = match source {
        "fault" => format!(
            "fn main() {{\n    r := recover {{\n        parallel {{\n{}            spawn waiter()\n            spawn {{\n{}                panic(\"boom\")\n            }}\n        }}\n    }}\n    print(r)\n}}\nmain()\n",
            sib(12),
            indent(cut, 16)
        ),
        "exit" => format!(
            "fn main() {{\n    parallel {{\n{}        spawn waiter()\n        spawn {{\n{}            os.exit(3)\n        }}\n    }}\n}}\nmain()\n",
            sib(8),
            indent(cut, 12)
        ),
        "timeout" => format!(
            "test fn waits() {{\n    parallel {{\n{}        spawn waiter()\n        spawn {{\n            _ := time.timer(5000).recv()\n        }}\n    }}\n}}\n",
            sib(8)
        ),
        "job_exit" => format!(
            "fn main() {{\n    ex := Executor.new({workers})\n{job}    _ := ex.submit(fn(_): waiter())\n{}    os.exit(3)\n}}\nmain()\n",
            indent(cut, 4)
        ),
        "main_heap" => format!(
            "test fn waits() {{\n    ex := Executor.new({workers})\n{job}    _ := ex.submit(fn(_): waiter())\n    _ := ready.recv()\n    xs := [\"\"]\n    for _i in 0..20000 {{\n        xs.push(\"x\".repeat(1000))\n    }}\n    print(xs.len())\n    ex.shutdown()\n}}\n"
        ),
        other => panic!("no source {other}"),
    };
    s.push_str(&main);
    let file = match source {
        "timeout" => "main_test.chz",
        // A sleep the halt does not wake outlasts the watchdog, so it reads as a hang.
        "main_heap" => {
            s = s.replace("time.sleep_ms(3000)", "time.sleep_ms(3600000)");
            "heap_test.chz"
        }
        _ => "main.chz",
    };
    (s, file)
}

/// One finished run: exit code, stdout, stderr without the `[sched-stats]` line, and that line.
struct Ran {
    code: i32,
    out: String,
    err: String,
    stats: Option<String>,
}

/// Runs one cell with `bin`; `None` = still running after the watchdog (killed).
fn run(bin: &str, src: &str, file: &str, threads: Option<&str>) -> Option<Ran> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chz-cwake-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join(file), src).expect("write program");
    let mut cmd = Command::new(bin);
    match file {
        "main_test.chz" => cmd.args(["test", "--timeout=200"]),
        "heap_test.chz" => cmd.args(["test", "--max-heap=8000000"]),
        _ => cmd.arg("run"),
    };
    cmd.arg(file)
        .current_dir(&dir)
        .env("CHEZZI_SCHED_STATS", "1")
        .env_remove("CHEZZI_SCHED_SEED")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match threads {
        Some(t) => cmd.env("CHEZZI_THREADS", t),
        None => cmd.env_remove("CHEZZI_THREADS"),
    };
    let mut child = cmd.spawn().expect("spawn chezzi");
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let err = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().expect("wait") {
            break Some(s);
        }
        if start.elapsed() > Duration::from_secs(20) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let out = out.join().expect("stdout reader");
    let err = err.join().expect("stderr reader");
    let _ = std::fs::remove_dir_all(&dir);
    let status = status?;
    let mut stats = None;
    let err = err
        .lines()
        .filter(|l| match l.strip_prefix("[sched-stats] ") {
            Some(s) => {
                stats = Some(s.to_string());
                false
            }
            None => true,
        })
        .map(|l| format!("{l}\n"))
        .collect();
    Some(Ran {
        code: status.code().unwrap_or(-1),
        out,
        err,
        stats,
    })
}

/// `ticks=<n>`, the LAST field of the stats line (`None` if it is not there).
fn ticks(stats: &str) -> Option<usize> {
    stats
        .rsplit(' ')
        .next()?
        .strip_prefix("ticks=")?
        .parse()
        .ok()
}

/// What the cell `kind`/`source` must print, at every worker count.
fn golden(kind: &str, source: &str) -> (i32, &'static str, &'static str) {
    let (_, _, code, out, err) = GOLDEN
        .iter()
        .find(|g| g.0 == kind && g.1 == source)
        .unwrap_or_else(|| panic!("no golden for {kind}/{source}"));
    (*code, out, err)
}

/// One cell's misses at one worker count.
fn check(k: &Kind, source: &str, threads: Option<&str>) -> Vec<String> {
    let (src, file) = program(k, source);
    let name = format!("{}/{source}/T={}", k.name, threads.unwrap_or("unset"));
    let Some(r) = run(env!("CARGO_BIN_EXE_chezzi"), &src, file, threads) else {
        return vec![format!("{name}: hang (killed after 20 s)")];
    };
    let mut misses = Vec::new();
    let (code, out, err) = golden(k.name, source);
    if r.code != code || !out_matches(out, &r.out) || r.err != err {
        misses.push(format!(
            "{name}: golden mismatch: rc={} stdout={:?} stderr={:?}; expected rc={code} stdout={out:?} stderr={err:?}",
            r.code, r.out, r.err
        ));
    }
    let t = r.stats.as_deref().and_then(ticks);
    if k.name != "d_socket" && t != Some(0) {
        misses.push(format!("{name}: ticks={t:?}, expected Some(0)"));
    }
    // The cell tests the wait it names: a hooked wait demotes, a parked one does not.
    let d = r.stats.as_deref().and_then(|s| stat(s, "demotes"));
    if d.map(|d| d > 0) != Some(k.hooked) {
        misses.push(format!(
            "{name}: demotes={d:?}, expected hooked={}",
            k.hooked
        ));
    }
    misses
}

/// Every (kind, source, threads) cell, `jobs` at a time; `each` returns one cell's misses.
fn every_cell(
    jobs: usize,
    each: impl Fn(&'static Kind, &'static str, Option<&'static str>) -> Vec<String> + Sync,
) -> Vec<String> {
    let cells: Vec<(&'static Kind, &'static str, Option<&'static str>)> = KINDS
        .iter()
        .flat_map(|k| {
            SOURCES
                .iter()
                .flat_map(move |s| THREADS.iter().map(move |t| (k, *s, *t)))
        })
        .collect();
    spread_cells(jobs, cells.len(), |i| {
        let (k, s, t) = cells[i];
        each(k, s, t)
    })
}

#[test]
fn a_cancel_wakes_every_wait_without_a_poll() {
    if let Ok(base) = std::env::var("CANCEL_WAKE_GRID_BASE") {
        print_goldens(&base);
        return;
    }
    let misses = every_cell(4, check);
    assert!(
        misses.is_empty(),
        "{} red cell(s):\n{}",
        misses.len(),
        misses.join("\n")
    );
}

/// `<key>=<n>` from the stats line (`None` if it is not there).
fn stat(stats: &str, key: &str) -> Option<usize> {
    stats
        .split(' ')
        .find_map(|f| f.strip_prefix(key)?.strip_prefix('='))?
        .parse()
        .ok()
}

/// Runs `src` once per thread count in `threads`, in parallel, and collects `check`'s misses for
/// each finished run (`<name>/T=<t>: ...`) plus a hang line for a run the watchdog killed.
fn each_count(
    name: &str,
    src: &str,
    threads: &[Option<&'static str>],
    check: impl Fn(&Ran) -> Vec<String> + Sync,
) -> Vec<String> {
    std::thread::scope(|scope| {
        let runs: Vec<_> = threads
            .iter()
            .map(|&t| {
                let check = &check;
                scope.spawn(move || {
                    let at = format!("{name}/T={}", t.unwrap_or("unset"));
                    let Some(r) = run(env!("CARGO_BIN_EXE_chezzi"), src, "main.chz", t) else {
                        return vec![format!("{at}: hang (killed after 20 s)")];
                    };
                    check(&r)
                        .into_iter()
                        .map(|m| format!("{at}: {m}"))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        runs.into_iter()
            .flat_map(|h| h.join().expect("cell run"))
            .collect()
    })
}

/// The golden misses of one run: stdout `out`, exit 0, no stderr, `deadlocks=0`, and `wakes` at
/// most `max_wakes` when given.
fn golden_misses(r: &Ran, out: &str, max_wakes: Option<usize>) -> Vec<String> {
    let mut m = Vec::new();
    if (r.code, r.out.as_str(), r.err.as_str()) != (0, out, "") {
        m.push(format!(
            "golden mismatch: rc={} stdout={:?} stderr={:?}",
            r.code, r.out, r.err
        ));
    }
    let stats = r.stats.as_deref();
    let d = stats.and_then(|s| stat(s, "deadlocks"));
    if d != Some(0) {
        m.push(format!("deadlocks={d:?}, expected Some(0)"));
    }
    if let Some(max) = max_wakes {
        let w = stats.and_then(|s| stat(s, "wakes"));
        if !w.is_some_and(|w| w <= max) {
            m.push(format!("wakes={w:?}, expected at most {max}"));
        }
    }
    m
}

/// 2000 tasks each sleeping 2 s, at T=1, 2, 28 and unset: a sleep parks with one timer, so the
/// run prints `done` with `ticks=0` (no 5 ms re-arm) and `deadlocks=0` (a sleeper counts awake).
/// Each task wakes at most three workers: its spawn and its timer each wake one idle worker at most
/// (Go's `wakep`), and a spinner that takes it recruits one more (`resetspinning`). So `wakes`
/// stays at most 3 x 2000 (measured 4,294-4,347 at T=28); a broadcast per timer and per end woke
/// every idle worker (23,013-36,836 at T=28).
/// Golden from the base binary (`615881a3`): stdout `done\n`, exit 0, no stderr.
#[test]
fn two_thousand_sleepers_wake_on_their_timer_without_a_poll() {
    const SRC: &str = "import std.time

fn main() {
    parallel {
        for _ in 0..2000 {
            spawn: time.sleep_ms(2000)
        }
    }
    print(\"done\")
}
main()
";
    let misses = each_count(
        "sleepers",
        SRC,
        &[Some("1"), Some("2"), Some("28"), None],
        |r| {
            let mut m = golden_misses(r, "done\n", Some(3 * 2000));
            let t = r.stats.as_deref().and_then(ticks);
            if t != Some(0) {
                m.push(format!("ticks={t:?}, expected Some(0)"));
            }
            m
        },
    );
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// Thread counts of the wake cells: 1, 2, 4, 28 and the default.
const WAKE_THREADS: &[Option<&str>] = &[Some("1"), Some("2"), Some("4"), Some("28"), None];

/// 2000 tasks that return at once: a task's end changes nothing an idle worker reads (no
/// terminate, no scope complete, no fiber made runnable), so it wakes none, as Go's `goexit`
/// wakes no P. The spawns wake at most one worker each (`recruit`), so `wakes` stays at most
/// 2 x 2000 (measured 2108-2142 at T=28); a broadcast per end woke every idle worker per task
/// (19,501 at T=28).
#[test]
fn two_thousand_quick_tasks_wake_no_worker_per_end() {
    const SRC: &str = "fn work(i: int) -> int {
    return i + 1
}

fn main() {
    parallel {
        for i in 0..2000 {
            spawn: work(i)
        }
    }
    print(\"done\")
}
main()
";
    let misses = each_count("quick_tasks", SRC, WAKE_THREADS, |r| {
        golden_misses(r, "done\n", Some(2 * 2000))
    });
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// The ends a task's `finish` must still wake for, one program each: a fiber-owned nested nursery
/// whose last child requeues the join-parked owner (TICKET-103), an `Executor.new(1)` whose job end
/// starts the next held job, a nested `parallel:` in `main`, and a `parallel:` inside a native
/// callback, whose owner joins inline on its thread (`join_nursery`: a fiber that cannot park).
/// Each must print its golden at every worker count, with no hang.
#[test]
fn a_task_end_still_wakes_what_it_frees() {
    const CELLS: &[(&str, &str, &str)] = &[
        (
            "join_parked_owner",
            "import std.time

fn main() {
    parallel {
        for _ in 0..8 {
            spawn {
                parallel {
                    for _ in 0..4 {
                        spawn: time.sleep_ms(5)
                    }
                }
            }
        }
    }
    print(\"done\")
}
main()
",
            "done\n",
        ),
        (
            "held_job",
            "import std.time
import Executor from std.concurrency.executor

fn job() -> int {
    time.sleep_ms(10)
    return 1
}

fn main() {
    ex := Executor.new(1)
    _a := ex.submit(fn(_): job())
    _b := ex.submit(fn(_): job())
    _c := ex.submit(fn(_): job())
    ex.shutdown()
    print(\"done\")
}
main()
",
            "done\n",
        ),
        (
            "inline_owner",
            "import std.time

fn main() {
    parallel {
        spawn: time.sleep_ms(20)
        parallel {
            for _ in 0..4 {
                spawn: time.sleep_ms(5)
            }
        }
        print(\"inner\")
    }
    print(\"done\")
}
main()
",
            "inner\ndone\n",
        ),
        (
            "callback_owner",
            "import std.time

fn inner(x: int) -> int {
    parallel {
        for _ in 0..4 {
            spawn: time.sleep_ms(5)
        }
    }
    return x
}

fn main() {
    xs := [1, 2, 3, 4].map(inner)
    print(xs)
}
main()
",
            "[1, 2, 3, 4]\n",
        ),
    ];
    let misses: Vec<String> = CELLS
        .iter()
        .flat_map(|&(name, src, out)| {
            each_count(name, src, WAKE_THREADS, |r| golden_misses(r, out, None))
        })
        .collect();
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// A job's `defer` joins a task inside a `hash` hook when a job's output passes `--max-heap`. The
/// `defer` runs whole under a job fault, so the join must end although the run's workers left.
/// The task signals `ready` from inside the nursery, so the halt always finds it there. A nursery
/// a `defer` opens AFTER the halt, on a value nobody sends, is the open gap W23-1.
/// TICKET-302: `--max-heap` does not charge a daemon's buffered output until its worker ends, so
/// this 600-job backlog never trips and `ex.shutdown()` waits on the parked waiter. The same gap
/// is `src/vm/tests/sched_wake.rs::a_halted_defer_join_never_runs_children_on_a_handed_over_stack`
/// (ignored too).
#[ignore = "TICKET-302: a daemon's buffered output is uncharged until its worker ends"]
#[test]
fn a_join_in_a_defer_hook_ends_at_a_job_fault() {
    const SRC: &str = "import Executor from std.concurrency.executor

ready := Channel[int](1)
never := Channel[int](0)
line := \"x\".repeat(50000)

fn park() {
    ready.send(1)
    _ := never.recv()
}

import Eq, Hashable from std.cmp
struct H(Eq, Hashable) {
    n: int
    fn eq(self, other: H) -> bool { return self.n == other.n }
    fn hash(self) -> int {
        parallel {
            spawn park()
        }
        return self.n
    }
}

fn waiter() {
    defer {
        m := {H(1): 2}
        print(m.len())
    }
}

test fn waits() {
    ex := Executor.new(1)
    _ := ex.submit(fn(_): waiter())
    _ := ready.recv()
    for _i in 0..600 {
        _ := ex.submit(fn(_): print(line))
    }
    ex.shutdown()
}
";
    // The halt, then the failed test's output: the waiter's `defer` prints the map's length, then
    // the jobs' printed `line`s.
    const DEFER_HOOK_OUT: &str = "OVER-MEMORY waits (heap_test.chz) test exceeded --max-heap (8000000 bytes)\n    1\n{x-lines}\n1 test(s): 0 passed, 0 failed, 0 errored, 1 over-memory\n";
    let misses: Vec<String> = THREADS
        .iter()
        .filter_map(|&t| {
            let name = format!("defer_join/T={}", t.unwrap_or("unset"));
            match run(env!("CARGO_BIN_EXE_chezzi"), SRC, "heap_test.chz", t) {
                None => Some(format!("{name}: hang (killed after 20 s)")),
                Some(r)
                    if r.code != 1 || !out_matches(DEFER_HOOK_OUT, &r.out) || !r.err.is_empty() =>
                {
                    Some(format!(
                        "{name}: rc={} stdout={:?} stderr={:?}",
                        r.code, r.out, r.err
                    ))
                }
                Some(_) => None,
            }
        })
        .collect();
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// Runs every cell with the base binary `bin` and prints the [`GOLDEN`] table, or the cells whose
/// output differs between worker counts.
fn print_goldens(bin: &str) {
    let rows = Mutex::new(Vec::new());
    let _ = every_cell(4, |k, s, t| {
        let (src, file) = program(k, s);
        let r = run(bin, &src, file, t);
        rows.lock().unwrap().push((k.name, s, t, r));
        Vec::new()
    });
    let rows = rows.into_inner().unwrap();
    for k in KINDS {
        for s in SOURCES {
            let mine: Vec<_> = rows.iter().filter(|r| r.0 == k.name && r.1 == *s).collect();
            let shapes: Vec<Option<(i32, &str, &str)>> = mine
                .iter()
                .map(|r| {
                    r.3.as_ref()
                        .map(|r| (r.code, r.out.as_str(), r.err.as_str()))
                })
                .collect();
            if shapes.iter().any(|x| *x != shapes[0]) || shapes[0].is_none() {
                println!("// DIFFERS {}/{s}: {:?}", k.name, shapes);
                continue;
            }
            let (code, out, err) = shapes[0].unwrap();
            println!("    ({:?}, {s:?}, {code}, {out:?}, {err:?}),", k.name);
        }
    }
}

/// What `main_heap` cells print: the halt, then the waiter's `defer` line.
const MAIN_HEAP_OUT: &str = "OVER-MEMORY waits (heap_test.chz) test exceeded --max-heap (8000000 bytes)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 over-memory\n";

/// Where a golden holds the jobs' printed `line` (50,000 `x`, indented), one or more times. How
/// many print before `--max-heap` trips depends on timing (158 to 162 measured), so the count is
/// not pinned (owner, 2026-11-25).
const X_LINES: &str = "{x-lines}";

/// Does stdout `got` match golden `want`? A golden with [`X_LINES`] matches its text before and
/// after the marker literally, and between them one or more lines of the jobs' `line`. Every other
/// golden matches literally.
fn out_matches(want: &str, got: &str) -> bool {
    let Some((head, tail)) = want.split_once(X_LINES) else {
        return got == want;
    };
    let Some(mid) = got.strip_prefix(head).and_then(|r| r.strip_suffix(tail)) else {
        return false;
    };
    let line = format!("    {}\n", "x".repeat(50000));
    !mid.is_empty()
        && mid
            .as_bytes()
            .chunks(line.len())
            .all(|c| c == line.as_bytes())
}

/// `(kind, source, exit code, stdout, stderr without the stats line)`, from the base binary
/// (`615881a3`) at T=1, 2 and unset, which agreed. Not base: `exec_join/fault` and
/// `d_exec_join/fault`, a base bug the owner chose to fix (2026-11-21), and `d_nursery_join/job_exit`,
/// where base hung (Go's `os.Exit` ends the run at once, with no output and no `defer`); a
/// re-record from base must keep those rows. Not base either: the failed test's output under the
/// halt line of every `timeout` and `main_heap` row (`    defer ran`), which base hid; a re-record
/// keeps it.
const GOLDEN: &[(&str, &str, i32, &str, &str)] = &[
    ("sleep", "fault", 0, "defer ran\n!boom\n", ""),
    ("sleep", "exit", 3, "", ""),
    (
        "sleep",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("recv", "fault", 0, "defer ran\n!boom\n", ""),
    ("recv", "exit", 3, "", ""),
    (
        "recv",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("send", "fault", 0, "defer ran\n!boom\n", ""),
    ("send", "exit", 3, "", ""),
    (
        "send",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("wait", "fault", 0, "defer ran\n!boom\n", ""),
    ("wait", "exit", 3, "", ""),
    (
        "wait",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("guard", "fault", 0, "defer ran\n!boom\n", ""),
    ("guard", "exit", 3, "", ""),
    (
        "guard",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("exec_join", "fault", 0, "defer ran\n!boom\n", ""),
    ("exec_join", "exit", 3, "", ""),
    (
        "exec_join",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("nursery_join", "fault", 0, "defer ran\n!boom\n", ""),
    ("nursery_join", "exit", 3, "", ""),
    (
        "nursery_join",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_recv", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_recv", "exit", 3, "", ""),
    (
        "d_recv",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_send", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_send", "exit", 3, "", ""),
    (
        "d_send",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_wait", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_wait", "exit", 3, "", ""),
    (
        "d_wait",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_sleep", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_sleep", "exit", 3, "", ""),
    (
        "d_sleep",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_guard", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_guard", "exit", 3, "", ""),
    (
        "d_guard",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_exec_join", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_exec_join", "exit", 3, "", ""),
    (
        "d_exec_join",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_nursery_join", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_nursery_join", "exit", 3, "", ""),
    (
        "d_nursery_join",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("d_socket", "fault", 0, "defer ran\n!boom\n", ""),
    ("d_socket", "exit", 3, "", ""),
    (
        "d_socket",
        "timeout",
        1,
        "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    defer ran\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n",
        "",
    ),
    ("sleep", "job_exit", 3, "", ""),
    ("recv", "job_exit", 3, "", ""),
    ("send", "job_exit", 3, "", ""),
    ("wait", "job_exit", 3, "", ""),
    ("guard", "job_exit", 3, "", ""),
    ("exec_join", "job_exit", 3, "", ""),
    ("nursery_join", "job_exit", 3, "", ""),
    ("d_recv", "job_exit", 3, "", ""),
    ("d_send", "job_exit", 3, "", ""),
    ("d_wait", "job_exit", 3, "", ""),
    ("d_sleep", "job_exit", 3, "", ""),
    ("d_guard", "job_exit", 3, "", ""),
    ("d_exec_join", "job_exit", 3, "", ""),
    ("d_nursery_join", "job_exit", 3, "", ""),
    ("d_socket", "job_exit", 3, "", ""),
    ("sleep", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("recv", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("send", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("wait", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("guard", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("exec_join", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("nursery_join", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_recv", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_send", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_wait", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_sleep", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_guard", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_exec_join", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_nursery_join", "main_heap", 1, MAIN_HEAP_OUT, ""),
    ("d_socket", "main_heap", 1, MAIN_HEAP_OUT, ""),
];
