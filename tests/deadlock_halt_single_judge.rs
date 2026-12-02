//! TICKET-223 (W21 E2 fact 3, CHAN4) — a deadlock verdict is one run halt. Main locks a `Shared`
//! guard that a job holds while it waits on a channel nobody sends: the run must end at main's
//! site, never print past it. Before the fix a sched worker may judge first, fault the job, and
//! let main run on (3 of 20 runs at T=1).

use std::process::Command;

/// The one deadlock header (plan 2026-11-17): every task of the run is blocked. Every row of this
/// file ends with every task asleep (Go twin: fatal `all goroutines are asleep`); the report's
/// position is task 1's wait, and `main` is task 1.
const HEADER: &str = "deadlock: every task is blocked";

const SRC: &str = r#"import Shared from std.concurrency
import Executor from std.concurrency.executor
import std.time
fn main():
    s := Shared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    ex := Executor.new(1)
    _ := ex.submit(fn(_): s.update(hold))
    _ := started.recv()
    s.update(fn(x: int) -> int: x + 1)
    print("main: past the guard, s={s.get()}")
    time.sleep_ms(100)
    print("main: still running")
    ex.shutdown()
main()
"#;

/// Streams x runs per stream for the repro. The race lives at `CHEZZI_THREADS=1`; the T=2/0 and
/// seeded cells are the grid's job. Measured on base `a753681e`, DEBUG binary (what this target
/// runs), load 2.3-3.3: serial batches of 300 gave 2, 1 and 5 bad runs; four concurrent streams of
/// 300 gave 3, 5, 2 and 3; this test at 4 x 600 gave 18, 14 and 20 of 2400 in three sessions. That
/// is 52 of 7200, 0.72% (the release binary is 12-17%). At 0.72%, 3000 runs all pass on base with
/// probability 4e-10; at 0.54%, the low end of that sample's 95% interval, 9e-8. Four streams keep
/// the wall time near 75 s and did not lower the rate.
const STREAMS: usize = 4;
const RUNS_PER_STREAM: usize = 750;

#[test]
fn deadlock_on_a_held_guard_ends_the_run_at_the_first_party_site() {
    let dir = std::env::temp_dir().join(format!("chz-ticket223-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    let path = dir.join("G.chz");
    std::fs::write(&path, SRC).expect("write fixture");
    let runs = STREAMS * RUNS_PER_STREAM;
    let mut bad = Vec::new();
    std::thread::scope(|s| {
        let streams: Vec<_> = (0..STREAMS)
            .map(|k| {
                let path = &path;
                s.spawn(move || {
                    let mut bad = Vec::new();
                    for i in 0..RUNS_PER_STREAM {
                        let run = k * RUNS_PER_STREAM + i;
                        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
                            .arg("run")
                            .arg(path)
                            .env("CHEZZI_THREADS", "1")
                            .output()
                            .expect("run chezzi");
                        let stdout = String::from_utf8_lossy(&out.stdout);
                        let stderr = String::from_utf8_lossy(&out.stderr);
                        if stdout.contains("main: past the guard")
                            || !stderr.contains("G.chz:15:5")
                            || !stderr.contains(HEADER)
                        {
                            bad.push(format!("run {run}: stdout {stdout:?}"));
                        }
                    }
                    bad
                })
            })
            .collect();
        for h in streams {
            bad.extend(h.join().expect("repro stream panicked"));
        }
    });
    assert!(
        bad.is_empty(),
        "deadlock verdict did not end the run at main's site in {} of {runs} runs; first: {}",
        bad.len(),
        bad[0]
    );
}

/// One grid row: its file stem, its source, the report site, and whether `AFTER` may print.
struct Row {
    name: &'static str,
    src: &'static str,
    site: &'static str,
    after_ok: bool,
    /// Run under `chezzi test`: the report is one `ERROR` row on stdout, and the per-test reap and
    /// the end-of-file reap drain the executors after the verdict.
    test_mode: bool,
}

const ROWS: &[Row] = &[
    Row {
        name: "ex_guard",
        src: r#"import Shared from std.concurrency
import Executor from std.concurrency.executor
fn main():
    s := Shared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    ex := Executor.new(1)
    _ := ex.submit(fn(_): s.update(hold))
    _ := started.recv()
    s.update(fn(x: int) -> int: x + 1)
    print("AFTER")
    ex.shutdown()
main()
"#,
        site: "14:5",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "ex_send",
        src: r#"import Shared from std.concurrency
import Executor from std.concurrency.executor
fn main():
    s := Shared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    ex := Executor.new(1)
    _ := ex.submit(fn(_): s.update(hold))
    _ := started.recv()
    s.update(fn(x: int) -> int: x + 1)
    c.send(1)
    print("AFTER")
    ex.shutdown()
main()
"#,
        site: "14:5",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "ex_rw",
        src: r#"import RwShared from std.concurrency
import Executor from std.concurrency.executor
fn main():
    r := RwShared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    ex := Executor.new(1)
    _ := ex.submit(fn(_): r.write(hold))
    _ := started.recv()
    v := r.read(fn(x: int) -> int: x)
    print("AFTER {v}")
    ex.shutdown()
main()
"#,
        // TICKET-246: a reader waits for a writer that holds the box, so main is the first party
        // at its `read`, as in `ex_guard`.
        site: "14:10",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "ex_chan",
        src: r#"import Executor from std.concurrency.executor
import std.time
fn main():
    c := Channel[int](0)
    ex := Executor.new(1)
    _ := ex.submit(fn(_): print(c.recv()))
    time.sleep_ms(50)
    ex.shutdown()
    print("AFTER")
main()
"#,
        // Main is task 1, at its `shutdown()` join (Go twin: fatal, all asleep).
        site: "8:5",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "ex_cycle",
        src: r#"import Executor from std.concurrency.executor
import std.time
fn main():
    a := Channel[int](0)
    b := Channel[int](0)
    fn ab():
        got_a := a.recv() else: panic("a closed")
        b.send(got_a)
    fn ba():
        got_b := b.recv() else: panic("b closed")
        a.send(got_b)
    ex := Executor.new(1)
    _ := ex.submit(fn(_): ab())
    _ := ex.submit(fn(_): ba())
    time.sleep_ms(50)
    ex.shutdown()
    print("AFTER")
main()
"#,
        // Main is task 1, at its `shutdown()` join (Go twin: fatal, all asleep).
        site: "16:5",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "ex_nested",
        src: r#"import Executor from std.concurrency.executor
import std.time
fn inner(c: Channel[int]):
    ex2 := Executor.new(1)
    _ := ex2.submit(fn(_): print(c.recv()))
    ex2.shutdown()
fn main():
    c := Channel[int](0)
    ex := Executor.new(1)
    _ := ex.submit(fn(_): inner(c))
    time.sleep_ms(50)
    ex.shutdown()
    print("AFTER")
main()
"#,
        // Main is task 1, at its own `shutdown()` join (Go twin: fatal, all asleep).
        site: "12:5",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "sp_guard",
        src: r#"import Shared from std.concurrency
fn main():
    s := Shared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    parallel:
        spawn: s.update(hold)
        _ := started.recv()
        s.update(fn(x: int) -> int: x + 1)
        print("AFTER")
main()
"#,
        site: "13:9",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "sp_rw",
        src: r#"import RwShared from std.concurrency
fn main():
    r := RwShared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    parallel:
        spawn: r.write(hold)
        _ := started.recv()
        v := r.read(fn(x: int) -> int: x)
        print("AFTER {v}")
main()
"#,
        site: "13:14",
        after_ok: false,
        test_mode: false,
    },
    // TICKET-256: the body waits at a full `send` while a spawned task is parked on a channel
    // nobody sends. The body is the first party, so its `send` line is the report.
    Row {
        name: "sp_full_send",
        src: r#"fn main():
    a := Channel[int](0)
    full := Channel[int](1)
    full.send(0)
    parallel:
        spawn: print(a.recv())
        full.send(1)
        print("AFTER")
main()
"#,
        site: "7:9",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "sp_chan",
        src: r#"import std.time
fn main():
    c := Channel[int](0)
    parallel:
        spawn: print(c.recv())
        time.sleep_ms(50)
    print("AFTER")
main()
"#,
        // Main is task 1, at its `parallel:` join (Go twin: fatal, all asleep).
        site: "4:5",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "sp_cycle",
        src: r#"import std.time
fn main():
    a := Channel[int](0)
    b := Channel[int](0)
    parallel:
        spawn:
            got_a := a.recv() else: panic("a closed")
            b.send(got_a)
        spawn:
            got_b := b.recv() else: panic("b closed")
            a.send(got_b)
        time.sleep_ms(50)
    print("AFTER")
main()
"#,
        // Main is task 1, at its `parallel:` join (Go twin: fatal, all asleep).
        site: "5:5",
        after_ok: false,
        test_mode: false,
    },
    // ex_guard under `chezzi test`, with a later test that reaps its own executor. The reaps after
    // the verdict must wait for the victims: a reap that leaves early leaves the deadlocked job to
    // the end-of-file reap, which reports it as a second `ERROR (executor job)` row.
    Row {
        name: "ex_guard_test",
        src: r#"import Shared from std.concurrency
import Executor from std.concurrency.executor

test fn a_deadlocks():
    s := Shared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    ex := Executor.new(1)
    _ := ex.submit(fn(_): s.update(hold))
    _ := started.recv()
    s.update(fn(x: int) -> int: x + 1)
    print("AFTER")

test fn b_runs():
    ex := Executor.new(1)
    _ := ex.submit(fn(_): print("B"))
    ex.shutdown()
"#,
        site: "15:5",
        after_ok: false,
        test_mode: true,
    },
];

/// TICKET-223 — one row per cleanup funnel that can meet the verdict: the `on_step_fault` catch arm,
/// its uncaught arm, a later `defer` in the same unwind, `do_try`'s recover-block and
/// `parallel:`-body drains, and a stuck `defer` while a job fault waits. In every row the stuck `defer` is the last task awake, so it ends with every task
/// asleep: the deadlock is the one report at that `defer`'s wait, the fault it cleans up after is
/// not reported, and no later `defer` runs (Go twin: a deferred receive that blocks while
/// panicking is fatal, all asleep).
const CLEANUP_ROWS: &[Row] = &[
    Row {
        name: "cut_defer",
        src: r#"import std.time
fn boomer():
    time.sleep_ms(50)
    panic("boom")
fn owner(stuck: Channel[int]):
    parallel:
        spawn boomer()
        defer:
            print(stuck.recv())
        time.sleep_ms(1000)
fn main():
    stuck := Channel[int](0)
    r := recover: owner(stuck)
    print("AFTER {r}")
main()
"#,
        site: "9:19",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "cut_uncaught",
        src: r#"import std.time
fn boomer():
    time.sleep_ms(50)
    panic("boom")
fn owner(stuck: Channel[int]):
    parallel:
        spawn boomer()
        defer:
            print(stuck.recv())
        time.sleep_ms(1000)
fn main():
    stuck := Channel[int](0)
    owner(stuck)
    print("AFTER")
main()
"#,
        site: "9:19",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "cut_late",
        src: r#"import std.time
fn boomer():
    time.sleep_ms(50)
    panic("boom")
fn owner(stuck: Channel[int]):
    defer:
        print("AFTER late")
    parallel:
        spawn boomer()
        defer:
            print(stuck.recv())
        time.sleep_ms(1000)
fn main():
    stuck := Channel[int](0)
    owner(stuck)
main()
"#,
        site: "11:19",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "try_defer",
        src: r#"fn bad() -> int!str:
    return !"bad"
fn main():
    stuck := Channel[int](0)
    r := recover:
        defer:
            print(stuck.recv())
        x := bad()?
        x
    print("AFTER {r}")
main()
"#,
        site: "7:19",
        after_ok: false,
        test_mode: false,
    },
    Row {
        name: "try_par",
        src: r#"fn bad() -> int!str:
    return !"bad"
fn main():
    stuck := Channel[int](0)
    r := recover:
        parallel:
            defer:
                print(stuck.recv())
            x := bad()?
            print(x)
        0
    print("AFTER {r}")
main()
"#,
        site: "8:23",
        after_ok: false,
        test_mode: false,
    },
    // TICKET-289: the job's fault stays in its Task, so it is no cut cause. Main waits on a channel
    // nothing sends to, and the deadlock verdict ends the run at main's own `jch.recv()`.
    Row {
        name: "job_defer",
        src: r#"import Executor from std.concurrency.executor
fn work(c: Channel[int], xs: List[int]):
    c.send(xs[5])
fn main():
    stuck := Channel[int](0)
    jch := Channel[int](0)
    ex := Executor.new(1)
    _ := ex.submit(fn(_): work(jch, [1, 2]))
    defer:
        print(stuck.recv())
    print(jch.recv())
    print("AFTER")
main()
"#,
        site: "11:11",
        after_ok: false,
        test_mode: false,
    },
];

/// Run one cell; `None` when it is good, else a description of what went wrong.
fn run_cell(path: &std::path::Path, row: &Row, t: &str, seed: u32) -> Option<String> {
    use std::time::{Duration, Instant};
    let cell = format!("{} T={t} seed={seed}", row.name);
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg(if row.test_mode { "test" } else { "run" })
        .arg(path)
        .env("CHEZZI_THREADS", t)
        .env("CHEZZI_SCHED_SEED", seed.to_string())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let mut child = cmd.spawn().expect("spawn chezzi");
    // The pipes are drained on their own threads so a chatty child never blocks on a full pipe.
    let mut so = child.stdout.take().expect("stdout pipe");
    let mut se = child.stderr.take().expect("stderr pipe");
    let ho = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut so, &mut s).ok();
        s
    });
    let he = std::thread::spawn(move || {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut se, &mut s).ok();
        s
    });
    let start = Instant::now();
    let status = loop {
        if let Some(st) = child.try_wait().expect("poll chezzi") {
            break Some(st);
        }
        if start.elapsed() > Duration::from_secs(20) {
            child.kill().ok();
            child.wait().ok();
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let stdout = ho.join().unwrap_or_default();
    let stderr = he.join().unwrap_or_default();
    let Some(status) = status else {
        return Some(format!("{cell}: hung past 20 s; stdout {stdout:?}"));
    };
    let site = format!("{}.chz:{}", row.name, row.site);
    // `chezzi test` reports each errored test as one `ERROR` row on stdout.
    let (report, reports) = if row.test_mode {
        (
            &stdout,
            stdout.lines().filter(|l| l.starts_with("ERROR ")).count(),
        )
    } else {
        (&stderr, stderr.matches("runtime error (").count())
    };
    if status.code() != Some(1)
        || !report.contains(HEADER)
        || !report.contains(&site)
        || reports != 1
        || (!row.after_ok && stdout.contains("AFTER"))
    {
        return Some(format!(
            "{cell}: status {:?}, stdout {stdout:?}, stderr {stderr:?}",
            status.code()
        ));
    }
    None
}

/// TICKET-223 — the whole family: every shape x worker count x seed (one judge since plan
/// 2026-11-17: the awake count).
/// The run always ends at the first party's site with one report, and nothing prints after the
/// verdict (since TICKET-246 a `RwShared.read` waits for a writer too: ex_rw, sp_rw); plus
/// `CLEANUP_ROWS`, where nothing prints after the verdict and the cause keeps the report.
/// Since TICKET-256 a `parallel:` body that waits at its own blocking op is the first party, so its
/// op is the report (`sp_guard`, `sp_rw`, `sp_full_send`). The report's position is task 1's own
/// wait, and `main` is task 1, listed at its join too (plan 2026-11-17): `sp_chan` and `sp_cycle`
/// report main's `parallel:`, and `ex_chan`, `ex_cycle` and `ex_nested` main's `shutdown()`.
#[test]
fn deadlock_verdict_grid_ends_at_the_first_party_site() {
    let dir = std::env::temp_dir().join(format!("chz-ticket223-grid-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    let mut cells = Vec::new();
    for row in ROWS.iter().chain(CLEANUP_ROWS.iter()) {
        let path = dir.join(format!("{}.chz", row.name));
        std::fs::write(&path, row.src).expect("write fixture");
        for t in ["1", "2", "0"] {
            for seed in 1..=8u32 {
                cells.push((path.clone(), row, t, seed));
            }
        }
    }
    let total = cells.len();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let bad = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                loop {
                    let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((path, row, t, seed)) = cells.get(i) else {
                        break;
                    };
                    if let Some(b) = run_cell(path, row, t, *seed) {
                        bad.lock().unwrap().push(b);
                    }
                }
            });
        }
    });
    let bad = bad.into_inner().unwrap();
    assert!(
        bad.is_empty(),
        "deadlock grid: {} bad cells of {total}; first: {}",
        bad.len(),
        bad[0]
    );
}

/// TICKET-256 — a guard wait that starts while the holder of the guard blocks inside its `update`
/// closure. `started` orders the two tasks without a sleep: the body asks for the guard the moment
/// the holder is inside its closure. Once a sched judge cut the holder before any verdict was
/// latched, and the body's `update` ran and printed `AFTER` (TICKET-256); the verdict must list
/// both and print nothing after.
#[test]
fn guard_deadlock_with_handshake_never_runs_the_body_after_the_verdict() {
    let row = Row {
        name: "sp_guard_handshake",
        src: r#"import Shared from std.concurrency
fn main():
    s := Shared(0)
    c := Channel[int](0)
    started := Channel[int](1)
    fn hold(x: int) -> int:
        started.send(1)
        got_c := c.recv() else: panic("c closed")
        return x + got_c
    parallel:
        spawn: s.update(hold)
        _ := started.recv()
        s.update(fn(x: int) -> int: x + 1)
        print("AFTER")
main()
"#,
        site: "13:9",
        after_ok: false,
        test_mode: false,
    };
    let dir = std::env::temp_dir().join(format!("chz-ticket256-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create fixture dir");
    let path = dir.join(format!("{}.chz", row.name));
    std::fs::write(&path, row.src).expect("write fixture");
    let bad = std::sync::Mutex::new(Vec::new());
    let total = 8 * 24;
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                for seed in (1..=8u32).cycle().take(24) {
                    if let Some(b) = run_cell(&path, &row, "1", seed) {
                        bad.lock().unwrap().push(b);
                    }
                }
            });
        }
    });
    let mut bad = bad.into_inner().unwrap();
    bad.sort_by_key(|b| !b.contains("AFTER"));
    assert!(
        bad.is_empty(),
        "guard handshake: {} bad cells of {total}; first: {}",
        bad.len(),
        bad[0]
    );
}
