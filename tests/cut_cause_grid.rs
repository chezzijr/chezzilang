#![allow(clippy::wildcard_enum_match_arm)]
//! TICKET-195 (W18 Family B2): a party is either unwinding its OWN fault or it is CUT by another
//! party's (a cancel, a child's fault, a job's fault). Every rule keyed on that answer — which
//! fault is reported, whose trace prints, which work is stopped — reads one record, `Vm::cut`.
//! One grid enumerates it: halt cause × party × cleanup × worker count.
//!
//! The boundary axis is "own fault vs delivered fault": `own` and `timeout` are the own-fault
//! controls for `child`, `join` and `cancel`, and `join` vs `child` is "delivered at the join vs
//! delivered mid-wait". Judged against the ancestors: Go reports a child's `panic: boom` whatever
//! its owner's `defer` does, and CPython lets an outside `ThreadPoolExecutor`'s job finish.
//! A stuck cleanup meets the one global check (plan 2026-11-17): once it is the last task awake,
//! every task is asleep and the run ends with `deadlock: every task is blocked`, whichever party it
//! sits in, a cancelled sibling's included. The fault it cleans up after is not the report, no
//! `recover` catches the deadlock, and no other `defer` runs (Go twin: a deferred receive that
//! blocks while panicking is fatal, all asleep). A stuck cleanup beside a task that is still awake
//! waits until that task ends or blocks (the `Nested` party's 2 s sleeper). The fault stays the
//! report when no cleanup gets stuck.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::support::child_end::end_within;
use crate::support::grid_tests::assert_rows;
use crate::support::host_call::HOST_CALL;
use crate::support::spread::spread_cells;

/// The one deadlock header: every task of the run is blocked.
const HEADER: &str = "deadlock: every task is blocked";

/// One finished run: exit code, stdout, stderr, and whether the cell's marker file existed 500 ms
/// after the process exited (`false` when the cell has no marker).
struct Got {
    code: i32,
    out: String,
    err: String,
    marker: bool,
}

/// Runs the program `src(marker_path)` at `threads` workers; `None` = still running after the
/// 10 s kill limit. `test_mode` names the file `cell_test.chz` and runs `chezzi test
/// --timeout=300`; otherwise `main.chz` under `chezzi run`.
fn run_with(
    name: &str,
    src: &dyn Fn(&Path) -> String,
    test_mode: bool,
    threads: &str,
    seed: Option<u32>,
) -> Option<Got> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "chz-t195-{name}-{threads}-{}-{n}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let marker: PathBuf = dir.join("marker");
    let text = src(&marker);
    let path = dir.join(if test_mode {
        "cell_test.chz"
    } else {
        "main.chz"
    });
    std::fs::write(&path, &text).expect("write program");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    if test_mode {
        cmd.arg("test").arg("--timeout=300");
    } else {
        cmd.arg("run");
    }
    cmd.arg(&path)
        .env("CHEZZI_THREADS", threads)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(s) = seed {
        cmd.env("CHEZZI_SCHED_SEED", s.to_string());
    } else {
        cmd.env_remove("CHEZZI_SCHED_SEED");
    }
    let child = cmd.spawn().expect("spawn chezzi");
    let (status, out, err) = end_within(child, Duration::from_secs(10));
    let uses_marker = text.contains(marker.to_str().unwrap());
    if uses_marker {
        // A job the bail failed to stop would create it after the process exited, too.
        std::thread::sleep(Duration::from_millis(500));
    }
    let marker = uses_marker && marker.exists();
    let _ = std::fs::remove_dir_all(&dir);
    status.map(|s| Got {
        code: s.code().unwrap_or(-1),
        out,
        err,
        marker,
    })
}

const PRELUDE: &str = "import std.time
import std.fs
import std.concurrency\nimport Executor from std.concurrency.executor
import std.os
import std.process
stuck := Channel[int](0)
fn boomer() {
    time.sleep_ms(50)
    panic(\"boom\")
}
fn waiter() {
    time.sleep_ms(1000)
}
fn kid() {
    time.sleep_ms(1)
}
fn kid_stuck() {
    defer {
        print(stuck.recv())
    }
    time.sleep_ms(1)
}
fn bad_index() -> int {
    xs := [1]
    return xs[5]
}
never := Channel[int](0)
fn sib_nursery() {
    parallel {
        spawn kid_stuck()
        spawn boomer()
    }
}
fn never_owner() {
    defer {
        print(\"owner defer {never.recv()}\")
    }
    own_nursery()
}
fn never_owner_alone() {
    defer {
        print(\"owner defer {never.recv()}\")
    }
    time.sleep_ms(20)
    if bad_index() == 0 {}
}
live := Channel[int](0)
fn feeder() {
    time.sleep_ms(300)
    live.send(7)
}
fn own_nursery() {
    parallel {
        spawn kid_stuck()
        time.sleep_ms(20)
        if bad_index() == 0 {}
    }
}
";

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cause {
    Child,
    Join,
    Cancel,
    Exit,
    Own,
    Deadlock,
    Timeout,
    /// the owner's own body faults while it owns a child
    OwnBody,
    /// a child's fault while the owner's other child is stuck in its `defer`
    SiblingFault,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Party {
    Main,
    Fn,
    Spawned,
    Job,
    Nested,
    /// a spawned task that owns the spawned owner
    NestedSpawn,
    /// a `map` callback inside a spawned task
    Callback,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Cleanup {
    None,
    Stuck,
    Faulting,
    Slow,
    /// the owned child's `defer` waits forever (`OwnBody` only)
    ChildStuck,
    /// `ChildStuck`, and the owner has a `defer` that prints `cleanup`
    ChildStuckLogged,
    /// `ChildStuck` under `r := recover` in the party
    ChildStuckCaught,
    /// `ChildStuckCaught`, then a `live.recv()` that a sibling feeds at 300 ms
    ChildStuckLive,
    /// `ChildStuckLive` with no feeder: the `live.recv()` is dead
    ChildStuckDead,
    /// `SiblingFault` only: the owner is still in its body when the child faults
    InBody,
    /// under `r := recover`, an owner whose own `defer` can never finish, beside a stuck child
    OwnerStuckCaught,
    /// `OwnerStuckCaught` with no child
    OwnerStuckCaughtNoKid,
}

fn cleanup_lines(c: Cleanup) -> Vec<String> {
    let v: &[&str] = match c {
        Cleanup::None => &[],
        Cleanup::Stuck => &["defer {", "    print(stuck.recv())", "}"],
        Cleanup::Faulting => &["defer {", "    panic(\"cleanup failed\")", "}"],
        Cleanup::Slow => &["defer {", "    time.sleep_ms(1000)", "}"],
        Cleanup::ChildStuck
        | Cleanup::ChildStuckCaught
        | Cleanup::ChildStuckLive
        | Cleanup::ChildStuckDead
        | Cleanup::InBody
        | Cleanup::OwnerStuckCaught
        | Cleanup::OwnerStuckCaughtNoKid => &[],
        Cleanup::ChildStuckLogged => &["defer {", "    print(\"cleanup\")", "}"],
    };
    v.iter().map(|s| s.to_string()).collect()
}

fn indent(lines: &[String], n: usize) -> Vec<String> {
    let pad = "    ".repeat(n);
    lines.iter().map(|l| format!("{pad}{l}")).collect()
}

/// Axis 1: the cause body B, with the cleanup C where the cause places it.
fn body(cause: Cause, c: Cleanup) -> Vec<String> {
    let c_kind = c;
    let child_stuck = matches!(c, Cleanup::ChildStuck | Cleanup::ChildStuckLogged);
    let c = cleanup_lines(c);
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    let mut b = Vec::new();
    match cause {
        Cause::Child => {
            b.extend(s(&["parallel {", "    spawn boomer()"]));
            b.extend(indent(&c, 1));
            b.extend(s(&["    waiter()", "}"]));
        }
        Cause::Join => {
            b.extend(s(&["parallel {", "    spawn boomer()"]));
            b.extend(indent(&c, 1));
            b.push("}".into());
        }
        Cause::Cancel => {
            b.extend(s(&["parallel {", "    spawn boomer()", "    spawn {"]));
            b.extend(indent(&c, 2));
            b.extend(s(&["        waiter()", "    }", "}"]));
        }
        Cause::Exit => {
            b.extend(s(&[
                "parallel {",
                "    spawn {",
                "        time.sleep_ms(50)",
                "        os.exit(3)",
                "    }",
            ]));
            b.extend(indent(&c, 1));
            b.extend(s(&["    waiter()", "}"]));
        }
        Cause::Own => {
            b.extend(c);
            b.push("panic(\"own\")".into());
        }
        Cause::Deadlock => {
            b.extend(c);
            b.push("print(stuck.recv())".into());
        }
        Cause::Timeout => {
            b.extend(c);
            b.push("waiter()".into());
        }
        Cause::SiblingFault if c_kind == Cleanup::ChildStuckCaught => {
            b.extend(s(&["r := recover: sib_nursery()", "print(\"caught {r}\")"]));
        }
        Cause::SiblingFault => {
            b.extend(s(&[
                "parallel {",
                "    spawn kid_stuck()",
                "    spawn boomer()",
            ]));
            if c_kind == Cleanup::InBody {
                b.push("    time.sleep_ms(200)".into());
            }
            b.push("}".into());
        }
        Cause::OwnBody if c_kind == Cleanup::OwnerStuckCaught => {
            b.extend(s(&["r := recover: never_owner()", "print(\"caught {r}\")"]));
        }
        Cause::OwnBody if c_kind == Cleanup::OwnerStuckCaughtNoKid => {
            b.extend(s(&[
                "r := recover: never_owner_alone()",
                "print(\"caught {r}\")",
            ]));
        }
        Cause::OwnBody if c_kind == Cleanup::ChildStuckCaught => {
            b.extend(s(&["r := recover: own_nursery()", "print(\"caught {r}\")"]));
        }
        Cause::OwnBody if matches!(c_kind, Cleanup::ChildStuckLive | Cleanup::ChildStuckDead) => {
            b.push("parallel {".into());
            if c_kind == Cleanup::ChildStuckLive {
                b.push("    spawn feeder()".into());
            }
            b.extend(s(&[
                "    r := recover: own_nursery()",
                "    print(\"caught {r}\")",
                "    print(\"got {live.recv()}\")",
                "}",
            ]));
        }
        Cause::OwnBody => {
            b.extend(c);
            b.push("parallel {".into());
            b.push(
                if child_stuck {
                    "    spawn kid_stuck()"
                } else {
                    "    spawn kid()"
                }
                .into(),
            );
            b.extend(s(&[
                "    time.sleep_ms(20)",
                "    if bad_index() == 0 {}",
                "}",
            ]));
        }
    }
    b
}

/// Axis 2: the party wrapper W(B), as (declarations, module-level statements). Test mode moves
/// the statements into `test "cell"`.
fn wrap(party: Party, b: Vec<String>) -> (Vec<String>, Vec<String>) {
    let owner = |b: &[String]| {
        let mut d = vec!["fn owner() {".to_string()];
        d.extend(indent(b, 1));
        d.push("}".to_string());
        d
    };
    let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    match party {
        Party::Main => (Vec::new(), b),
        Party::Fn => (owner(&b), s(&["owner()"])),
        Party::Spawned => (owner(&b), s(&["parallel {", "    spawn owner()", "}"])),
        Party::Job => (
            owner(&b),
            s(&[
                "ex0 := Executor.new(1)",
                "_ := ex0.submit(fn(_): owner())",
                "ex0.shutdown()",
            ]),
        ),
        Party::Nested => {
            let mut d = s(&[
                "fn owner() {",
                "    parallel {",
                "        spawn {",
                "            time.sleep_ms(2000)",
                "        }",
            ]);
            d.extend(indent(&b, 2));
            d.extend(s(&["    }", "}"]));
            (d, s(&["owner()"]))
        }
        Party::NestedSpawn => {
            let mut d = owner(&b);
            d.extend(s(&[
                "fn outer() {",
                "    parallel {",
                "        spawn owner()",
                "    }",
                "}",
            ]));
            (d, s(&["parallel {", "    spawn outer()", "}"]))
        }
        Party::Callback => {
            let mut d = owner(&b);
            d.extend(s(&[
                "fn owner_cb(i: int) -> int {",
                "    owner()",
                "    return i",
                "}",
            ]));
            (
                d,
                s(&[
                    "parallel {",
                    "    spawn {",
                    "        ys := [0].map(fn(i: int) -> int: owner_cb(i))",
                    "        print(ys[0])",
                    "    }",
                    "}",
                ]),
            )
        }
    }
}

fn join(lines: &[String]) -> String {
    let mut s = lines.join("\n");
    s.push('\n');
    s
}

/// A cause × party × cleanup program (every party but `shutdown`).
fn cell_src(cause: Cause, party: Party, c: Cleanup, test_mode: bool) -> String {
    let (decls, stmts) = wrap(party, body(cause, c));
    let mut src = PRELUDE.to_string();
    let mut stmts_all = Vec::new();
    stmts_all.extend(stmts);
    src.push_str(&join(&decls));
    if test_mode {
        src.push_str("test \"cell\" {\n");
        src.push_str(&join(&indent(&stmts_all, 1)));
        src.push_str("}\n");
    } else {
        src.push_str(&join(&stmts_all));
    }
    src
}

/// C1: the owner waits in `ex.shutdown()` of an Executor created OUTSIDE its nursery.
fn shutdown_src(cause: Cause, c: Cleanup) -> String {
    let c = cleanup_lines(c);
    let mut owner = vec!["fn owner() {".to_string(), "    parallel {".to_string()];
    owner.push("        spawn boomer()".into());
    match cause {
        Cause::Child => {
            owner.extend(indent(&c, 2));
            owner.push("        ex.shutdown()".into());
        }
        Cause::Cancel => {
            owner.push("        spawn {".into());
            owner.extend(indent(&c, 3));
            owner.push("            ex.shutdown()".into());
            owner.push("        }".into());
        }
        _ => unreachable!(),
    }
    let mut src = PRELUDE.to_string();
    src.push_str(
        "done := Channel[int](1)
fn job() {
    time.sleep_ms(300)
    done.send(1)
}
ex := Executor.new(1)
ex.submit(fn(_): job())
",
    );
    owner.extend(["    }".to_string(), "}".to_string()]);
    src.push_str(&join(&owner));
    src.push_str(
        "r := recover: owner()
print(r)
time.sleep_ms(500)
print(\"job done? {done.try_recv()}\")
",
    );
    src
}

/// `shutdown` × `timeout` (test mode): a pool whose job has no checkpoint between its two calls.
/// With `joined`, the pool belongs to the test (its workers are test daemons), so the `--timeout`
/// bail cancels them and the job never reaches the second call. Without, the non-vacuity control,
/// the pool is module-level (a file daemon): it outlives the timed-out test, so the job does reach
/// it (owner, 2026-12-02: Part B's daemon rule; the ancestor stopped it because an eager job thread
/// inherited the submitter's deadline).
fn shutdown_timeout_src(c: Cleanup, joined: bool, marker: &Path) -> String {
    let mut src = format!("{PRELUDE}{HOST_CALL}");
    if !joined {
        src.push_str("ex := Executor.new(1)\n");
    }
    src.push_str(&format!(
        "fn job() {{
    _s := recover: host_call(\"1\")
    _r := recover: process.run(\"touch {}\")
}}
test \"cell\" {{
",
        marker.display()
    ));
    let mut body = cleanup_lines(c);
    if joined {
        body.insert(0, "ex := Executor.new(1)".into());
    }
    body.push("_ := ex.submit(fn(_): job())".into());
    body.push(
        if joined {
            "ex.shutdown()"
        } else {
            "time.sleep_ms(1000)"
        }
        .into(),
    );
    src.push_str(&join(&indent(&body, 1)));
    src.push_str("}\n");
    // Keep the process alive past the job's 1 s `sleep` so an unjoined job's `touch` lands during the
    // run (the `Control` cell) and a stopped one never does. Each later test must stay FAR under the
    // 300 ms per-test timeout: at 250 ms, a loaded host timed one out and the summary read
    // "2 timed out" instead of the expected "1 timed out" (measured in the 2026-12-12 full gate).
    for i in 0..30 {
        src.push_str(&format!(
            "test \"later_{i}\" {{\n    time.sleep_ms(50)\n}}\n"
        ));
    }
    src
}

/// The verdict-drain cell (`Vm::finish_run`): a job parked forever under a main deadlock.
fn verdict_drain_src() -> String {
    let mut src = PRELUDE.to_string();
    src.push_str(
        "jstuck := Channel[int](0)
fn parked() {
    print(\"job started\")
    print(jstuck.recv())
}
ex := Executor.new(1)
ex.submit(fn(_): parked())
time.sleep_ms(200)
print(stuck.recv())
",
    );
    src
}

#[derive(Clone, Copy, Debug)]
enum Expect {
    /// `child`, `join`, `cancel`: the child's `boom`, its frames only, no cleanup report
    Delivered,
    Exit,
    Own(Cleanup),
    /// a job party's fault is its Task's outcome: nothing reaches stderr and the run ends 0
    Held,
    /// every task asleep: the one fatal report (Go twin: fatal, all asleep)
    Deadlock,
    /// `Deadlock`, and the owner's logging `defer` never runs (Go twin: fatal, no deferred call)
    DeadlockNoCleanup,
    /// C1: the outside Executor's job finished
    ShutdownSurvives,
    /// C1 with a stuck cleanup: once the outside job ends, every task is asleep; the fatal report
    /// ends the run before `print(r)` (Go twin: fatal, all asleep)
    ShutdownStuckFatal,
    /// test mode: the cell timed out
    TimedOut,
    /// `shutdown` × `timeout`: timed out, and the job's second call never ran
    TimedOutStopped,
    /// the non-vacuity control: the unjoined job DID make its second call
    Control,
    /// `finish_run`: a verdict, the parked job's line, no hang
    VerdictDrain,
    /// `own_body`: the owner's own `index 5` fault is the one report, as Go's `panic: index out of
    /// range [5]`
    BodyFault,
    /// `own_body` with a stuck owner `defer`: the `defer`'s `deadlock` supersedes the body fault,
    /// as Go's `fatal error: all goroutines are asleep - deadlock!` does
    OwnStuck,
    /// a job party: its Task holds the body fault, and `t.get()` prints it (TICKET-289)
    HeldBodyFault,
    /// a `deadlock` fault that supersedes the caught fault is fatal: no `recover` binds it
    /// (DEC-135; Go: `fatal error: all goroutines are asleep - deadlock!`)
    FatalDeadlock,
}

struct Cell {
    name: String,
    src: Box<dyn Fn(&Path) -> String + Send + Sync>,
    test_mode: bool,
    runs: Vec<(&'static str, Option<u32>)>,
    expect: Expect,
}

fn ok(e: Expect, g: &Got) -> bool {
    let (out, err) = (&g.out, &g.err);
    match e {
        Expect::Delivered => {
            g.code != 0
                && err.contains("boom")
                && !err.contains("cleanup failed")
                && !err.contains("deadlock")
                && !err.contains("at waiter")
                && !err.contains("at owner")
        }
        Expect::Exit => g.code == 3 && !err.contains("boom"),
        Expect::Own(c) => {
            g.code != 0
                && match c {
                    Cleanup::Stuck => err.contains(HEADER),
                    Cleanup::Faulting => err.contains("cleanup failed"),
                    _ => err.contains("own"),
                }
        }
        Expect::Held => {
            g.code == 0
                && !err.contains("boom")
                && !err.contains("own")
                && !err.contains("cleanup failed")
                && !err.contains("deadlock")
        }
        Expect::Deadlock => g.code == 1 && err.contains(HEADER),
        Expect::DeadlockNoCleanup => ok(Expect::Deadlock, g) && !out.contains("cleanup"),
        Expect::ShutdownSurvives => {
            g.code == 0 && out.contains("!boom") && out.contains("job done? 1")
        }
        Expect::ShutdownStuckFatal => {
            ok(Expect::Deadlock, g) && !out.contains("!boom") && !out.contains("job done?")
        }
        Expect::TimedOut => out.contains("TIMED-OUT cell") && out.contains("1 timed out"),
        Expect::TimedOutStopped => {
            out.contains("TIMED-OUT cell") && out.contains("1 timed out") && !g.marker
        }
        Expect::Control => g.marker,
        Expect::VerdictDrain => ok(Expect::Deadlock, g) && out.contains("job started"),
        Expect::OwnStuck => ok(Expect::Deadlock, g) && !err.contains("index 5 out of bounds"),
        Expect::HeldBodyFault => {
            g.code == 0 && out.contains("!index 5 out of bounds") && !err.contains("deadlock")
        }
        Expect::FatalDeadlock => ok(Expect::Deadlock, g) && !out.contains("caught"),
        Expect::BodyFault => {
            g.code != 0 && err.contains("index 5 out of bounds") && !err.contains("deadlock")
        }
    }
}

/// A cut job party with no stuck cleanup: every outcome stays in the job's Task.
fn job_party(cause: Cause, c: Cleanup) -> Expect {
    match (cause, c) {
        (Cause::Child | Cause::Cancel | Cause::Join, _) => Expect::Held,
        (
            Cause::Exit
            | Cause::Own
            | Cause::Deadlock
            | Cause::Timeout
            | Cause::OwnBody
            | Cause::SiblingFault,
            _,
        ) => Expect::Held,
    }
}

const T3: [(&str, Option<u32>); 3] = [("0", None), ("1", None), ("2", None)];
const SEEDED: [(&str, Option<u32>); 4] = [
    ("1", Some(1)),
    ("1", Some(2)),
    ("2", Some(1)),
    ("2", Some(2)),
];

fn cells() -> Vec<Cell> {
    use Cause as K;
    use Cleanup as C;
    use Party as P;
    let parties = [P::Main, P::Fn, P::Spawned, P::Job, P::Nested];
    let mut v: Vec<Cell> = Vec::new();
    // Run mode: 5 parties × 7 causes × 3 cleanups.
    for cause in [K::Child, K::Join, K::Cancel, K::Exit, K::Own, K::Deadlock] {
        for party in parties {
            for c in [C::None, C::Stuck, C::Faulting] {
                let mut runs = T3.to_vec();
                if c == C::Stuck {
                    runs.extend(SEEDED);
                }
                let expect = match cause {
                    // The stuck cleanup is the last task awake once `boomer` faults: all asleep,
                    // in every party (Go twin: fatal, all asleep).
                    K::Child | K::Cancel | K::Join if c == C::Stuck => Expect::Deadlock,
                    K::Child | K::Cancel | K::Join if party == P::Job => job_party(cause, c),
                    // A job's own stuck `defer` faults `deadlock`, which no `recover` binds, the
                    // Task's included: it aborts at `shutdown()` (DEC-135).
                    K::Own if party == P::Job && c == C::Stuck => Expect::Deadlock,
                    K::Own if party == P::Job => Expect::Held,
                    K::Child | K::Join | K::Cancel => Expect::Delivered,
                    K::Exit => Expect::Exit,
                    K::Own => Expect::Own(c),
                    K::Deadlock => Expect::Deadlock,
                    K::Timeout | K::OwnBody | K::SiblingFault => unreachable!(),
                };
                v.push(Cell {
                    name: format!("run {cause:?} x {party:?} x {c:?}"),
                    src: Box::new(move |_| cell_src(cause, party, c, false)),
                    test_mode: false,
                    runs,
                    expect,
                });
            }
        }
    }
    // Run mode: the owner's own body fault × 7 parties × 9 cleanups. With no stuck cleanup the body
    // fault is the report (DEC-147). A child stuck in its `defer` keeps the owner at its join: once
    // nothing else is awake (the `ChildStuckLive` feeder blocks at its send), every task is asleep
    // and the deadlock is the report, under `recover` too (Go twin: fatal, all asleep).
    let own_parties = [
        P::Main,
        P::Fn,
        P::Spawned,
        P::NestedSpawn,
        P::Job,
        P::Callback,
        P::Nested,
    ];
    for party in own_parties {
        for c in [
            C::None,
            C::Stuck,
            C::ChildStuck,
            C::ChildStuckLogged,
            C::ChildStuckCaught,
            C::ChildStuckLive,
            C::ChildStuckDead,
            C::OwnerStuckCaught,
            C::OwnerStuckCaughtNoKid,
        ] {
            let mut runs = T3.to_vec();
            if c != C::None {
                runs.extend(SEEDED);
            }
            let expect = match (party, c) {
                (
                    _,
                    C::ChildStuckCaught
                    | C::ChildStuckLive
                    | C::ChildStuckDead
                    | C::OwnerStuckCaught
                    | C::OwnerStuckCaughtNoKid,
                ) => Expect::FatalDeadlock,
                (_, C::ChildStuck) => Expect::Deadlock,
                (_, C::ChildStuckLogged) => Expect::DeadlockNoCleanup,
                (_, C::Stuck) => Expect::OwnStuck,
                (P::Job, _) => Expect::HeldBodyFault,
                _ => Expect::BodyFault,
            };
            let get = party == P::Job && matches!(expect, Expect::HeldBodyFault | Expect::OwnStuck);
            v.push(Cell {
                name: format!("run OwnBody x {party:?} x {c:?}"),
                src: Box::new(move |_| {
                    let src = cell_src(K::OwnBody, party, c, false);
                    if get {
                        src.replace(
                            "_ := ex0.submit(fn(_): owner())",
                            "t := ex0.submit(fn(_): owner())",
                        ) + "print(t.get())\n"
                    } else {
                        src
                    }
                }),
                test_mode: false,
                runs,
                expect,
            });
        }
    }
    // Run mode: a child's fault while its sibling's `defer` is stuck × 7 parties × {owner at its
    // join, owner in its body, under `recover`}: once the child faults, the stuck sibling is the
    // last task awake, so every task is asleep and the deadlock is the report, under `recover`
    // too (Go twin: fatal, all asleep). A job party's main waits at `t.get()`.
    for party in own_parties {
        for c in [C::None, C::InBody, C::ChildStuckCaught] {
            let mut runs = T3.to_vec();
            runs.extend(SEEDED);
            let expect = match c {
                C::ChildStuckCaught => Expect::FatalDeadlock,
                _ => Expect::Deadlock,
            };
            let get = party == P::Job;
            v.push(Cell {
                name: format!("run SiblingFault x {party:?} x {c:?}"),
                src: Box::new(move |_| {
                    let src = cell_src(K::SiblingFault, party, c, false);
                    if get {
                        src.replace(
                            "_ := ex0.submit(fn(_): owner())",
                            "t := ex0.submit(fn(_): owner())",
                        ) + "print(t.get())\n"
                    } else {
                        src
                    }
                }),
                test_mode: false,
                runs,
                expect,
            });
        }
    }
    // Run mode: a job party whose cleanup gets stuck after a child fault: main waits at
    // `shutdown()`, so every task is asleep and the deadlock is the report; `t.get()` never runs
    // (Go twin: fatal, all asleep).
    for cause in [K::Child, K::Join, K::Cancel] {
        let mut runs = T3.to_vec();
        runs.extend(SEEDED);
        v.push(Cell {
            name: format!("run {cause:?} x JobGet x Stuck"),
            src: Box::new(move |_| {
                cell_src(cause, P::Job, C::Stuck, false).replace(
                    "_ := ex0.submit(fn(_): owner())",
                    "t := ex0.submit(fn(_): owner())",
                ) + "print(t.get())\n"
            }),
            test_mode: false,
            runs,
            expect: Expect::Deadlock,
        });
    }
    // Run mode: `shutdown` × {child, cancel} × 3 cleanups (C1).
    for cause in [K::Child, K::Cancel] {
        for c in [C::None, C::Stuck, C::Faulting] {
            let mut runs = T3.to_vec();
            if c == C::Stuck {
                runs.extend(SEEDED);
            }
            v.push(Cell {
                name: format!("run {cause:?} x Shutdown x {c:?}"),
                src: Box::new(move |_| shutdown_src(cause, c)),
                test_mode: false,
                runs,
                expect: if c == C::Stuck {
                    Expect::ShutdownStuckFatal
                } else {
                    Expect::ShutdownSurvives
                },
            });
        }
    }
    // Test mode: 5 parties × `timeout` × 4 cleanups.
    for party in parties {
        for c in [C::None, C::Stuck, C::Faulting, C::Slow] {
            v.push(Cell {
                name: format!("test Timeout x {party:?} x {c:?}"),
                src: Box::new(move |_| cell_src(K::Timeout, party, c, true)),
                test_mode: true,
                runs: T3.to_vec(),
                expect: Expect::TimedOut,
            });
        }
    }
    // Test mode: `shutdown` × `timeout` × 4 cleanups — the bail stops the job.
    for c in [C::None, C::Stuck, C::Faulting, C::Slow] {
        v.push(Cell {
            name: format!("test Timeout x Shutdown x {c:?}"),
            src: Box::new(move |m| shutdown_timeout_src(c, true, m)),
            test_mode: true,
            runs: T3.to_vec(),
            expect: Expect::TimedOutStopped,
        });
    }
    // Test mode: `slow` × {child, join, own} × {main, fn, job, nested}: a hard halt inside a cut
    // party's cleanup stays a hard halt.
    for cause in [K::Child, K::Join, K::Own] {
        for party in [P::Main, P::Fn, P::Job, P::Nested] {
            v.push(Cell {
                name: format!("test {cause:?} x {party:?} x Slow"),
                src: Box::new(move |_| cell_src(cause, party, C::Slow, true)),
                test_mode: true,
                runs: T3.to_vec(),
                expect: Expect::TimedOut,
            });
        }
    }
    // Non-vacuity control: the same `shutdown` × `timeout` program, unjoined.
    v.push(Cell {
        name: "control Timeout x Shutdown unjoined".to_string(),
        src: Box::new(|m| shutdown_timeout_src(C::None, false, m)),
        test_mode: true,
        runs: T3.to_vec(),
        expect: Expect::Control,
    });
    // Verdict drain: a job parked forever under a main deadlock must not hang the drain.
    let mut runs = T3.to_vec();
    runs.extend(SEEDED);
    v.push(Cell {
        name: "run verdict drain".to_string(),
        src: Box::new(|_| verdict_drain_src()),
        test_mode: false,
        runs,
        expect: Expect::VerdictDrain,
    });
    v
}

fn check_cell(c: &Cell) -> Vec<String> {
    let tag: String = c
        .name
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() { ch } else { '-' })
        .collect();
    let mut misses = Vec::new();
    for &(t, seed) in &c.runs {
        let start = Instant::now();
        let got = run_with(&tag, &*c.src, c.test_mode, t, seed);
        let ms = start.elapsed().as_millis();
        let pass = got.as_ref().is_some_and(|g| ok(c.expect, g));
        if !pass {
            let what = match got {
                None => "hang (killed after 10s)".to_string(),
                Some(g) => format!(
                    "rc={} marker={} stdout={:?} stderr={:?} after {ms} ms",
                    g.code,
                    g.marker,
                    g.out.chars().take(200).collect::<String>(),
                    g.err.chars().take(240).collect::<String>()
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

// One test per halt cause; `ownbody` has the most cells, so it has one per party. `verdict` is the
// verdict-drain cell.
grid_tests!(CAUSES in every_party_and_cleanup: [child, join, cancel, exit, own, deadlock, timeout, ownbody_main, ownbody_fn, ownbody_spawned, ownbody_job, ownbody_nested, ownbody_nestedspawn, ownbody_callback, siblingfault, verdict] => crate::cut_cause_grid::assert_cause);

/// The row of [`CAUSES`] that a cell belongs to, from its name (`run OwnBody x Main x Stuck`).
fn cause_of(c: &Cell) -> String {
    let words: Vec<String> = c.name.split(' ').map(str::to_lowercase).collect();
    match words[1].as_str() {
        "ownbody" => format!("ownbody_{}", words[3]),
        cause => cause.to_string(),
    }
}

#[test]
fn every_cause_has_a_test() {
    assert_rows(CAUSES, cells().iter().map(cause_of));
}

/// Every party × cleanup of one halt cause, at T=0/1/2 (stuck cleanups also at seeds 1 and 2), the
/// non-vacuity control included. See the module doc.
fn assert_cause(cause: &str) {
    let mut cells = cells();
    cells.retain(|c| cause_of(c) == cause);
    let misses = spread_cells(4, cells.len(), |i| check_cell(&cells[i]));
    assert!(
        misses.is_empty(),
        "{} misses over {} cells:\n{}",
        misses.len(),
        cells.len(),
        misses.join("\n")
    );
}
