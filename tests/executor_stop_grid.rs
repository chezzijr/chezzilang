//! TICKET-232 (wave 21 family E2): the Executor stop grid. Job state x stop call x who stops x
//! Executor kind x worker count. Each cell is a generated program run through the built binary,
//! and asserts which jobs run, that the handle settles, and that no false deadlock is reported.
//!
//! The rule the grid pins: a submit that returned without a fault and is under the cap always
//! starts. `cancel()` cancels held jobs only; a started job runs to its first cancellation
//! point. Ancestor: CPython `ThreadPoolExecutor` (`shutdown(wait=False, cancel_futures=True)`
//! cancels only futures no worker has taken).
//!
//! Harness copied from `tests/executor_job_owner.rs` (`run`, `Got`, `judge`): each integration
//! test is its own crate.

use std::io::{BufRead, BufReader, Read};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const OK: &str = "got 7";
const CANCELLED: &str = "got !task cancelled: cancel() stopped it before it finished";
const SUBMIT_FAULT: &str = "submit on a shut-down Executor (it no longer accepts work)";

/// One finished run. `code` is `None` when the harness killed the child at ten seconds.
struct Got {
    code: Option<i32>,
    out: String,
    err: String,
}

impl Got {
    fn show(&self) -> String {
        format!(
            "code={:?}\n--stdout--\n{}--stderr--\n{}",
            self.code, self.out, self.err
        )
    }
    fn got_lines(&self) -> Vec<&str> {
        self.out.lines().filter(|l| l.starts_with("got ")).collect()
    }
    fn ran(&self) -> bool {
        self.out.lines().any(|l| l == "T ran")
    }
}

/// Runs `src` at `threads` workers.
fn run(src: &str, threads: &str) -> Got {
    run_with(src, threads, "main.chz", &["run"], &[])
}

/// Runs `src`, written to `file` in a fresh directory that is the child's working directory, as
/// `chezzi <args> <file>` at `threads` workers, with `envs` set.
fn run_with(src: &str, threads: &str, file: &str, args: &[&str], envs: &[(&str, &str)]) -> Got {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chz-t232-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join(file), src).expect("write program");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.args(args)
        .arg(file)
        .current_dir(&dir)
        .envs(envs.iter().copied())
        .env("CHEZZI_THREADS", threads)
        .env_remove("CHEZZI_SCHED_SEED")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let start = Instant::now();
    let mut child = cmd.spawn().expect("spawn chezzi");
    let stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let out_reader = std::thread::spawn(move || {
        let mut s = String::new();
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            s.push_str(&line);
            s.push('\n');
        }
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let code = loop {
        if let Some(s) = child.try_wait().expect("wait") {
            break Some(s.code().unwrap_or(-1));
        }
        if start.elapsed() > Duration::from_secs(10) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let out = out_reader.join().expect("stdout reader");
    let err = err_reader.join().expect("stderr reader");
    let _ = std::fs::remove_dir_all(&dir);
    Got { code, out, err }
}

/// Asserts `misses` is empty, printing every red cell.
fn judge(misses: Vec<String>) {
    assert!(
        misses.is_empty(),
        "{} red cell(s):\n{}",
        misses.len(),
        misses.join("\n")
    );
}

/// The target job's state when the stop call lands.
#[derive(Clone, Copy, PartialEq, Debug)]
enum State {
    /// Held behind the cap: every slot is taken by a blocker.
    Queued,
    /// Submitted under the cap; nothing orders its first instruction before the stop.
    Dispatched,
    /// Inside a recursion with no cancellation point.
    Running,
    ParkedSleep,
    ParkedChannel,
    /// Its handle already read `7`.
    Done,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Stop {
    Shutdown,
    ShutdownNow,
}

/// Who calls the stop: main, or a job of the same Executor.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Stopper {
    Main,
    SameJob,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    Bounded1,
    Bounded2,
    Unbounded,
}

impl Kind {
    fn cap(self) -> usize {
        match self {
            Kind::Bounded1 => 1,
            Kind::Bounded2 => 2,
            Kind::Unbounded => 0,
        }
    }
    fn ctor(self) -> &'static str {
        match self {
            Kind::Bounded1 => "Executor(1)",
            Kind::Bounded2 => "Executor(2)",
            Kind::Unbounded => "Executor()",
        }
    }
}

const HEAD: &str = r#"import std.time
import std.concurrency
import Executor from std.concurrency

started := Channel[int](1)
gate := Channel[int](1)
go := Channel[int](1)
fn burn(n: int) -> int:
    if n < 2:
        return n
    return burn(n - 1) + burn(n - 2)
fn blocker():
    _v := gate.recv()
"#;

/// The program of one cell. Ordering reads no clock: a channel orders the stop after the state.
fn prog(state: State, stop: Stop, stopper: Stopper, kind: Kind) -> String {
    let call = match stop {
        Stop::Shutdown => "shutdown()",
        Stop::ShutdownNow => "cancel()",
    };
    let same = stopper == Stopper::SameJob;
    let cap = kind.cap();
    let mut s = String::from(HEAD);

    // The target job.
    s.push_str("fn target() -> int:\n");
    match state {
        State::Queued | State::Dispatched | State::Done => {}
        State::Running => s.push_str("    started.send(1)\n    _b := burn(27)\n"),
        State::ParkedSleep => s.push_str("    started.send(1)\n    time.sleep_ms(300)\n"),
        State::ParkedChannel => s.push_str("    started.send(1)\n    _g := gate.recv()\n"),
    }
    s.push_str("    print(\"T ran\")\n    return 7\n");

    // What the stopper does before the stop call. Only Done reads the handle `h`.
    let mut pre = Vec::new();
    match state {
        State::Queued => {
            if same {
                pre.push("_go := go.recv()".to_string());
            }
            if stop == Stop::Shutdown {
                // One send per blocker that waits on `gate`; a SameJob stopper is itself a blocker.
                for _ in 0..cap - usize::from(same) {
                    pre.push("gate.send(1)".to_string());
                }
            }
        }
        State::Dispatched => {}
        State::Running | State::ParkedSleep => pre.push("_s := started.recv()".to_string()),
        State::ParkedChannel => {
            pre.push("_s := started.recv()".to_string());
            if stop == Stop::Shutdown {
                pre.push("gate.send(1)".to_string());
            }
        }
        State::Done => pre.push("_r := h.get()".to_string()),
    }
    if same {
        let params = if state == State::Done {
            "e: Executor, h: concurrency.Task[int]"
        } else {
            "e: Executor"
        };
        s.push_str(&format!("fn stopper({params}):\n"));
        for line in &pre {
            s.push_str(&format!("    {line}\n"));
        }
        s.push_str(&format!("    e.{call}\n"));
    }

    s.push_str(&format!("fn main():\n    ex := {}\n", kind.ctor()));
    const SUBMIT: &str = "    h := ex.submit(fn() -> int: target())\n";
    match (state, same) {
        (State::Queued, false) => {
            for _ in 0..cap {
                s.push_str("    _ := ex.submit(fn(): blocker())\n");
            }
            s.push_str(SUBMIT);
        }
        (State::Queued, true) => {
            s.push_str("    _ := ex.submit(fn(): stopper(ex))\n");
            for _ in 0..cap - 1 {
                s.push_str("    _ := ex.submit(fn(): blocker())\n");
            }
            s.push_str(SUBMIT);
            s.push_str("    go.send(1)\n");
        }
        (State::Dispatched, true) => {
            // The ticket program: the stopper job is submitted BEFORE the target and stops at once.
            s.push_str("    _ := ex.submit(fn(): stopper(ex))\n");
            s.push_str(SUBMIT);
        }
        (State::Done, true) => {
            s.push_str(SUBMIT);
            s.push_str("    _ := ex.submit(fn(): stopper(ex, h))\n");
        }
        (_, true) => {
            s.push_str(SUBMIT);
            s.push_str("    _ := ex.submit(fn(): stopper(ex))\n");
        }
        (_, false) => s.push_str(SUBMIT),
    }
    if same {
        s.push_str("    ex.shutdown()\n");
    } else {
        for line in &pre {
            s.push_str(&format!("    {line}\n"));
        }
        s.push_str(&format!("    ex.{call}\n"));
    }
    s.push_str("    print(\"got {h.get()}\")\nmain()\n");
    s
}

/// Cells the grid does not run, each with its reason.
fn skipped(state: State, stopper: Stopper, kind: Kind) -> bool {
    // An unbounded Executor has no queue: every submit is under the cap.
    if state == State::Queued && kind == Kind::Unbounded {
        return true;
    }
    // The stopper and the target cannot both hold the one slot, so the stopper cannot observe
    // the target Dispatched, Running or parked. Queued (the stopper holds the slot) and Done
    // (the target freed it) are reachable and run.
    stopper == Stopper::SameJob
        && kind == Kind::Bounded1
        && !matches!(state, State::Queued | State::Done)
}

/// `None` when the run obeys its cell's rule, else what is wrong.
fn check(state: State, stop: Stop, stopper: Stopper, kind: Kind, g: &Got) -> Option<String> {
    let silent = !g.ran() && g.got_lines().is_empty();
    // Exception 2 — a job that calls `shutdown()` on its own `Executor(1)` with a job held behind
    // it waits on itself: the held job needs the stopper's slot. Pinned to the measured outcome,
    // a deadlock fault, so a change to it is visible. CPython 3.14.7 twin (3 runs): `stopper
    // raised RuntimeError cannot join current thread`, `T ran`, `got 7`, rc 0. Both refuse the
    // self-join; CPython fails the job, Chezzi fails the run. Whether a job may join its own
    // Executor is not this ticket's decision.
    if state == State::Queued
        && stopper == Stopper::SameJob
        && stop == Stop::Shutdown
        && kind == Kind::Bounded1
    {
        // One global check (plan 2026-11-17): main and the stopper both wait at an Executor
        // join, so every task is asleep; both are listed, main first (Go twin: fatal, all
        // asleep). The held target never started, so it has no wait to list.
        let listed = g.err.contains("deadlock: every task is blocked\n")
            && g.err.contains("task 1: waiting for an Executor join at ")
            && g.err.contains("task 2: waiting for an Executor join at ");
        return (g.code != Some(1) || !listed || !silent)
            .then(|| "the self-wait must end the run with a deadlock fault".to_string());
    }
    // Exception 1 — nothing orders the stopper's `shut` write after main's `shut` read, so the
    // target's submit may be refused. That is a refusal the submitter sees: the submit settles its
    // Task with the fault (TICKET-289, `Vm::refuse_job`), so `h.get()` reads it and the run ends
    // clean, with no `T ran`. The silent drop (exit status zero, no `got` line) stays red through
    // the rule below. M3.1 made a job start sooner (no module snapshot), so the stopper now wins
    // this race at T=2 in a few runs of 20.
    if state == State::Dispatched
        && stopper == Stopper::SameJob
        && g.code == Some(0)
        && g.got_lines() == [format!("got !{SUBMIT_FAULT}").as_str()]
        && !g.ran()
    {
        return None;
    }
    if g.code != Some(0) {
        return Some("exit status is not zero".to_string());
    }
    if g.err.contains("deadlock") {
        return Some("stderr reports a deadlock".to_string());
    }
    let cancelled = stop == Stop::ShutdownNow
        && matches!(
            state,
            State::Queued | State::ParkedSleep | State::ParkedChannel
        );
    let want = if cancelled { CANCELLED } else { OK };
    if g.got_lines() != [want] {
        return Some(format!("the handle must settle exactly once as `{want}`"));
    }
    if g.ran() == cancelled {
        return Some(if cancelled {
            "a cancelled job ran".to_string()
        } else {
            "a started job did not run".to_string()
        });
    }
    None
}

#[test]
fn executor_stop_grid() {
    let mut cells = Vec::new();
    for state in [
        State::Queued,
        State::Dispatched,
        State::Running,
        State::ParkedSleep,
        State::ParkedChannel,
        State::Done,
    ] {
        for stop in [Stop::Shutdown, Stop::ShutdownNow] {
            for stopper in [Stopper::Main, Stopper::SameJob] {
                for kind in [Kind::Bounded1, Kind::Bounded2, Kind::Unbounded] {
                    if skipped(state, stopper, kind) {
                        continue;
                    }
                    for t in ["1", "2", "0"] {
                        // Dispatched is the one state a channel cannot order: sample it.
                        let runs = if state == State::Dispatched { 20 } else { 1 };
                        for _ in 0..runs {
                            cells.push((state, stop, stopper, kind, t));
                        }
                    }
                }
            }
        }
    }
    let next = AtomicUsize::new(0);
    let misses = Mutex::new(Vec::new());
    std::thread::scope(|sc| {
        for _ in 0..6 {
            sc.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&(state, stop, stopper, kind, t)) = cells.get(i) else {
                        break;
                    };
                    let g = run(&prog(state, stop, stopper, kind), t);
                    if let Some(why) = check(state, stop, stopper, kind, &g) {
                        misses.lock().unwrap().push(format!(
                            "{state:?} x {stop:?} x {stopper:?} x {kind:?} T={t}: {why}\n{}",
                            g.show()
                        ));
                    }
                }
            });
        }
    });
    judge(misses.into_inner().unwrap());
}

/// A job parked in `recv()` inside a NESTED Executor's job, under an outer Executor join that
/// `chezzi test --timeout` cuts: the test times out, and the outer join waits for the jobs it
/// cancelled, so the nested job's `defer` runs before the test ends: the failed test's output
/// shows `inner defer` (its mark across tests is pinned by `a_timeout_join_runs_the_cut_jobs_defers`).
/// A sibling job on a 5 s timer keeps the run from being a deadlock. The same at T=1, 2 and the
/// default.
#[test]
fn outer_join_timeout_cuts_a_nested_executor_job() {
    const SRC: &str = r#"import std.time
import Executor from std.concurrency

never := Channel[int](0)

fn park():
    _ := never.recv()

fn inner():
    defer: print("inner defer")
    ex2 := Executor()
    _ := ex2.submit(fn(): park())
    ex2.shutdown()
    print("after inner join")

test fn waits():
    ex := Executor()
    _ := ex.submit(fn(): inner())
    _ := ex.submit(fn(): time.timer(5000).recv())
    ex.shutdown()
    print("after outer join")
"#;
    const GOLDEN: &str = "TIMED-OUT waits (main_test.chz) test exceeded --timeout (200ms)\n    \
                          inner defer\n\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n";
    let mut misses = Vec::new();
    for t in ["1", "2", "0"] {
        let g = run_with(SRC, t, "main_test.chz", &["test", "--timeout=200"], &[]);
        if g.code != Some(1) || g.out != GOLDEN || !g.err.is_empty() {
            misses.push(format!(
                "T={t}: want code=Some(1), stdout {GOLDEN:?}, no stderr\n{}",
                g.show()
            ));
        }
    }
    judge(misses);
}

/// A `--timeout` join waits for the jobs it cancelled, so their `defer`s run before the test ends
/// (`docs/reference/concurrency/05-cancel.md`). Rows: a job parked in a NESTED Executor's job (row
/// 12's shape), a test daemon parked on a channel, and a job that loops with no wait (it must not
/// hang the join). In the first two, test `a` times out and its cut job's `defer` sends a mark; test
/// `b` reads it after 100 ms. Each row runs 10 times at T=1, 2 and the default.
#[test]
fn a_timeout_join_runs_the_cut_jobs_defers() {
    const NESTED: &str = r#"import std.time
import Executor from std.concurrency

never := Channel[int](0)
mark := Channel[int](1)

fn park():
    _ := never.recv()

fn inner():
    defer: mark.send(1)
    ex2 := Executor()
    _ := ex2.submit(fn(): park())
    ex2.shutdown()

test fn a():
    ex := Executor()
    _ := ex.submit(fn(): inner())
    _ := ex.submit(fn(): time.timer(5000).recv())
    ex.shutdown()

test fn b():
    _ := time.timer(100).recv()
    assert mark.try_recv() != None, "the cut job's defer did not run"
"#;
    const DAEMON: &str = r#"import std.time

never := Channel[int](0)
mark := Channel[int](1)

test fn a():
    spawn:
        defer: mark.send(1)
        _ := never.recv()
    _ := time.timer(5000).recv()

test fn b():
    _ := time.timer(100).recv()
    assert mark.try_recv() != None, "the cut daemon's defer did not run"
"#;
    const BUSY: &str = r#"import Executor from std.concurrency

fn spin():
    n := 0
    while true:
        n += 1

test fn a():
    ex := Executor()
    _ := ex.submit(fn(): spin())
    ex.shutdown()
"#;
    const CUT_A: &str = "TIMED-OUT a (main_test.chz) test exceeded --timeout (200ms)\n";
    let two = format!(
        "{CUT_A}PASS b (main_test.chz)\n\n2 test(s): 1 passed, 0 failed, 0 errored, 1 timed out\n"
    );
    let one = format!("{CUT_A}\n1 test(s): 0 passed, 0 failed, 0 errored, 1 timed out\n");
    let rows = [
        ("nested", NESTED, &two),
        ("daemon", DAEMON, &two),
        ("busy", BUSY, &one),
    ];
    let misses = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for (name, src, golden) in rows {
            for t in ["1", "2", "0"] {
                let misses = &misses;
                s.spawn(move || {
                    for i in 0..10 {
                        let g = run_with(src, t, "main_test.chz", &["test", "--timeout=200"], &[]);
                        if g.code != Some(1) || g.out != *golden || !g.err.is_empty() {
                            misses.lock().unwrap().push(format!(
                                "{name} T={t} run {i}: want code=Some(1), stdout {golden:?}, no stderr\n{}",
                                g.show()
                            ));
                        }
                    }
                });
            }
        }
    });
    judge(misses.into_inner().unwrap());
}

/// An `os.exit` ends a `--timeout` join's settle wait: the run is over, so nothing waits for the
/// other cut jobs (`docs/reference/concurrency/08-executor.md`, as in Go). Job `a`'s `defer` exits
/// once the timeout cancels it; job `b` is still in a 20 s host call, so a join that waits it out
/// is killed by the harness at 10 s (`code=None`). The test ends with the exit at T=1, 2 and the
/// default, 3 runs each.
#[test]
fn an_exit_ends_a_timeout_settle_wait() {
    const SRC: &str = r#"import std.os
import std.process
import Executor from std.concurrency

never := Channel[int](0)

fn a():
    defer: os.exit(3)
    _ := never.recv()

fn b():
    _ := recover: process.run("sleep 20")

test fn t():
    ex := Executor()
    _ := ex.submit(b)
    _ := ex.submit(a)
    ex.shutdown()
"#;
    const GOLDEN: &str =
        "ERROR t (main_test.chz:1:1) exit\n\n1 test(s): 0 passed, 0 failed, 1 errored\n";
    let misses = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for t in ["1", "2", "0"] {
            let misses = &misses;
            s.spawn(move || {
                for i in 0..3 {
                    let g = run_with(SRC, t, "main_test.chz", &["test", "--timeout=300"], &[]);
                    if g.code != Some(1) || g.out != GOLDEN {
                        misses.lock().unwrap().push(format!(
                            "T={t} run {i}: want code=Some(1), stdout {GOLDEN:?}\n{}",
                            g.show()
                        ));
                    }
                }
            });
        }
    });
    judge(misses.into_inner().unwrap());
}
