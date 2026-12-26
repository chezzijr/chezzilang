//! Plan 2026-12-26 (heap-cap halt): a `--max-heap` abort stops every task at once. Go's
//! out-of-memory throw ends the process where it happens; here the aborted task's `defer`s still
//! run, and no other task runs its normal code after one of them wakes it. One grid: who trips the
//! cap x what wakes the other task x worker count x `recover` around the wait.

use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

const THREADS: [&str; 3] = ["1", "2", "8"];

const DECLS: &str = r#"import std.time
import Shared from std.concurrency
import Executor from std.concurrency.executor
import Task from std.concurrency.executor
fn fill() -> int {
    xs: List[str] = []
    i := 0
    while true {
        xs.push("{i} abcdefghijklmnopqrstuvwxyz0123456789abcd")
        i += 1
    }
    return 0
}
"#;

fn chezzi_test(name: &str, src: &str, threads: &str) -> (Option<i32>, String) {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chz-omhalt-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join(format!("{name}_test.chz"));
    std::fs::write(&path, src).expect("write program");
    let mut child = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["test", "--max-heap=6000000"])
        .arg(&path)
        .env("CHEZZI_THREADS", threads)
        .env_remove("CHEZZI_SCHED_SEED")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn chezzi");
    // A task that escapes the cap allocates for ever: kill it before it fills the machine.
    let end = Instant::now() + Duration::from_secs(30);
    while child.try_wait().expect("wait").is_none() {
        if Instant::now() > end {
            let _ = child.kill();
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let got = child.wait_with_output().expect("read the output");
    let _ = std::fs::remove_dir_all(&dir);
    let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
    (got.status.code(), text(&got.stdout) + &text(&got.stderr))
}

/// Run `check` over `cells`, four at a time, and fail with every miss.
fn judge<C: Sync>(cells: &[C], check: impl Fn(&C) -> Option<String> + Sync) {
    let next = AtomicUsize::new(0);
    let misses = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(c) = cells.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Some(miss) = check(c) {
                        misses.lock().unwrap().push(miss);
                    }
                }
            });
        }
    });
    let misses = misses.into_inner().unwrap();
    assert!(
        misses.is_empty(),
        "{} of {} cells\n{}",
        misses.len(),
        cells.len(),
        misses.join("\n---\n")
    );
}

/// What the aborted task's `defer` does, and the wait it ends.
fn wake(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "send" => ("c.send(1)", "c.recv()"),
        "close" => ("c.close()", "c.recv()"),
        "for" => ("c.close()", "drain(c)"),
        "wait" => ("c.send(1)", "pick(c)"),
        "taken" => ("_ := z.recv()", "z.send(1)"),
        "box_sleep" => ("b.set(1)", "poll(b)"),
        "box_spin" => ("b.set(1)", "spin(b)"),
        _ => unreachable!("{kind}"),
    }
}

const WAITS: &str = r#"fn drain(c: Channel[int]) {
    for _v in c {
    }
}
fn pick(c: Channel[int]) {
    wait {
        _v := c.recv() {
        }
    }
}
fn poll(b: Shared[int]) {
    while b.get() == 0 {
        time.sleep_ms(1)
    }
}
fn spin(b: Shared[int]) {
    while b.get() == 0 {
    }
}
"#;

fn program(who: &str, kind: &str, recover: bool) -> String {
    let arg = |k: &str| match k {
        "taken" => "z",
        "box_sleep" | "box_spin" => "b",
        _ => "c",
    };
    let a = arg(kind);
    let (cleanup, wait) = wake(kind);
    let grow = format!(
        "fn grow(c: Channel[int], z: Channel[int], b: Shared[int]) -> int {{\n    defer time.sleep_ms(20)\n    defer {{\n        {cleanup}\n    }}\n    return fill()\n}}\n"
    );
    let wait = if recover {
        format!("_r := recover: {wait}")
    } else if wait.contains("recv()") {
        format!("_ := {wait}")
    } else {
        wait.to_string()
    };
    let watch = format!(
        "fn watch(c: Channel[int], z: Channel[int], b: Shared[int]) {{\n    {wait}\n    print(\"REACHED\")\n    assert false, \"REACHED {a}\"\n}}\n"
    );
    let body = match who {
        "spawned" => "    parallel {\n        spawn grow(c, z, b)\n        watch(c, z, b)\n    }\n",
        "daemon" => "    spawn grow(c, z, b)\n    watch(c, z, b)\n",
        "nested" => {
            "    spawn {\n        parallel {\n            spawn grow(c, z, b)\n        }\n    }\n    watch(c, z, b)\n"
        }
        "job" => {
            "    ex := Executor.new(1)\n    _t := ex.submit(fn(_): grow(c, z, b))\n    watch(c, z, b)\n"
        }
        "root" => {
            "    parallel {\n        spawn watch(c, z, b)\n        _ := grow(c, z, b)\n    }\n"
        }
        _ => unreachable!("{who}"),
    };
    format!(
        "{DECLS}{WAITS}{grow}{watch}test fn t() {{\n    c: Channel[int] = Channel(1)\n    z: Channel[int] = Channel(0)\n    b := Shared(0)\n{body}}}\ntest fn after() {{\n    assert 1 == 1\n}}\n"
    )
}

/// `t` is over memory, nothing ran past its wait, and the abort does not reach the next test. In a
/// `taken` cell the aborted task's `defer` waits for the task the abort cut, so it can never end:
/// the report may list that stuck cleanup.
fn miss(cell: &str, src: &str, threads: &str) -> Option<String> {
    let (code, report) = chezzi_test("cell", src, threads);
    let good = code == Some(1)
        && report.contains("OVER-MEMORY t ")
        && report.contains("PASS after")
        && !report.contains("REACHED")
        && report
            .lines()
            .filter(|l| l.starts_with("  also "))
            .all(|l| cell.contains("-taken-") && l.ends_with("deadlock: every task is blocked"));
    (!good).then(|| format!("{cell} T={threads} code={code:?}\n{report}{src}"))
}

/// Every wait and worker count, with `who` over the cap.
fn no_task_runs_on_after(who: &str) {
    let mut cells = Vec::new();
    for kind in [
        "send",
        "close",
        "for",
        "wait",
        "taken",
        "box_sleep",
        "box_spin",
    ] {
        for recover in [false, true] {
            for t in THREADS {
                let name = format!("{who}-{kind}-recover:{recover}");
                cells.push((name, program(who, kind, recover), t));
            }
        }
    }
    judge(&cells, |(name, src, t)| miss(name, src, t));
}

#[test]
fn no_task_runs_on_after_a_spawned_task_trips() {
    no_task_runs_on_after("spawned");
}

#[test]
fn no_task_runs_on_after_a_daemon_trips() {
    no_task_runs_on_after("daemon");
}

#[test]
fn no_task_runs_on_after_a_daemons_child_trips() {
    no_task_runs_on_after("nested");
}

#[test]
fn no_task_runs_on_after_a_job_trips() {
    no_task_runs_on_after("job");
}

#[test]
fn no_task_runs_on_after_the_test_itself_trips() {
    no_task_runs_on_after("root");
}

/// The std Executor's own wakes: its worker's `defer` ends `shutdown()` and `get()`.
#[test]
fn no_executor_wait_returns_after_a_job_trips_the_cap() {
    let mut cells = Vec::new();
    for (kind, wait) in [
        ("shutdown", "ex.shutdown()"),
        ("shutdown-recover", "_r := recover: ex.shutdown()"),
        ("get", "_ := t.get()"),
        ("get-recover", "_r := recover: t.get()"),
    ] {
        let src = format!(
            "{DECLS}test fn t() {{\n    ex := Executor.new(1)\n    t := ex.submit(fn(_): fill())\n    {wait}\n    print(\"REACHED {{t.done()}}\")\n    assert false, \"REACHED\"\n}}\ntest fn after() {{\n    assert 1 == 1\n}}\n"
        );
        for t in THREADS {
            for _ in 0..5 {
                cells.push((kind, src.clone(), t));
            }
        }
    }
    judge(&cells, |(name, src, t)| miss(name, src, t));
}

/// The abort cuts no cleanup: each `defer` of the aborted task runs whole, one that waits at a
/// `parallel` join included, and a `defer` another task is inside when the cap trips finishes. A
/// `defer` that itself fills the heap still ends the test.
#[test]
fn cleanups_run_whole_and_a_growing_one_still_ends() {
    let own = r#"fn kid(name: str, go: Channel[int]) {
    _ := go.recv()
    print("kid {name}")
}
fn grow() {
    defer print("first")
    defer {
        go := Channel[int]()
        parallel {
            spawn kid("a", go)
            spawn kid("b", go)
            go.send(1)
            go.send(1)
        }
        print("joined")
    }
    defer print("last")
    _ := fill()
}
"#;
    let other = r#"fn clean(c: Channel[int], tripped: Channel[int]) {
    defer {
        c.send(1)
        _ := tripped.recv()
        print("cleaned")
    }
}
fn grow(c: Channel[int], tripped: Channel[int]) {
    defer tripped.send(1)
    _ := c.recv()
    _ := fill()
}
"#;
    let pool = r#"fn job(name: str) -> int {
    print("job {name}")
    return 1
}
fn grow() {
    live := Executor.new(2)
    _t := live.submit(fn(_): job("live"))
    defer {
        live.shutdown()
        print("live down")
    }
    defer {
        ex := Executor.new(1)
        _u := ex.submit(fn(_): job("late"))
        ex.shutdown()
        print("late down")
    }
    _ := fill()
}
"#;
    let endless = "fn grow() {\n    defer print(\"first\")\n    defer {\n        _ := fill()\n    }\n    _ := fill()\n}\n";
    // The allocation is in a callee, so compiled code collects at its return and reads the cap at the
    // caller's next loop step.
    let endless_calls = r#"fn leaf(xs: List[int], i: int) {
    xs.push(i)
}
fn endless() {
    xs: List[int] = []
    i := 0
    while true {
        leaf(xs, i)
        i += 1
    }
}
fn grow() {
    defer print("first")
    defer endless()
    _ := fill()
}
"#;
    let after = "test fn after() {\n    assert 1 == 1\n}\n";
    let mut cells = Vec::new();
    for t in THREADS {
        for (who, body) in [
            ("spawned", "    parallel {\n        spawn grow()\n    }\n"),
            (
                "daemon",
                "    spawn grow()\n    _ := Channel[int]().recv()\n",
            ),
            ("root", "    grow()\n"),
        ] {
            cells.push((
                format!("own-{who}"),
                format!("{DECLS}{own}test fn t() {{\n{body}}}\n{after}"),
                vec!["last", "kid a", "kid b", "joined", "first"],
                t,
            ));
            cells.push((
                format!("pool-{who}"),
                format!("{DECLS}{pool}test fn t() {{\n{body}}}\n{after}"),
                vec!["live down", "job late", "late down"],
                t,
            ));
            cells.push((
                format!("endless-calls-{who}"),
                format!("{DECLS}{endless_calls}test fn t() {{\n{body}}}\n{after}"),
                vec!["first"],
                t,
            ));
            cells.push((
                format!("endless-{who}"),
                format!("{DECLS}{endless}test fn t() {{\n{body}}}\n{after}"),
                vec!["first"],
                t,
            ));
        }
        cells.push((
            "other".to_string(),
            format!("{DECLS}{other}test fn t() {{\n    c: Channel[int] = Channel(1)\n    tripped: Channel[int] = Channel(1)\n    parallel {{\n        spawn clean(c, tripped)\n        spawn grow(c, tripped)\n    }}\n}}\n{after}"),
            vec!["cleaned"],
            t,
        ));
    }
    judge(&cells, |(name, src, want, t)| {
        let (code, report) = chezzi_test("cell", src, t);
        let good = code == Some(1)
            && report.contains("OVER-MEMORY t ")
            && report.contains("PASS after")
            && !report.contains("  also ")
            && want.iter().all(|w| report.contains(w));
        (!good).then(|| format!("{name} T={t} want={want:?} code={code:?}\n{report}{src}"))
    });
}

/// Every other task's cleanup runs whole too, and no code after it. Each program prints its `want`
/// lines `n` times and never `REACHED`.
#[test]
fn another_tasks_cleanup_runs_whole_and_nothing_after_it() {
    let late = r#"fn job() -> int {
    print("late job")
    return 1
}
fn late() {
    ex := Executor.new(1)
    _u := ex.submit(fn(_): job())
    ex.shutdown()
    print("late down")
}
"#;
    // (cell, program, a line of the report, how often)
    let programs = [
        (
            "the parent's defer opens an Executor",
            r#"fn idle() {
    _ := Channel[int]().recv()
}
test fn t() {
    spawn idle()
    defer late()
    parallel {
        spawn fill()
    }
}
"#,
            "late job",
            1,
        ),
        (
            "a sibling's defer opens an Executor",
            r#"fn sibling(c: Channel[int]) {
    defer late()
    c.send(1)
    _ := Channel[int]().recv()
}
fn grow(c: Channel[int]) {
    _ := c.recv()
    _ := fill()
}
test fn t() {
    c := Channel[int](1)
    parallel {
        spawn sibling(c)
        spawn grow(c)
    }
}
"#,
            "late job",
            1,
        ),
        (
            "two tasks trip and each defer opens an Executor",
            r#"fn grow() {
    defer late()
    _ := fill()
}
test fn t() {
    ex := Executor.new(2)
    _a := ex.submit(fn(_): grow())
    _b := ex.submit(fn(_): grow())
    ex.shutdown()
}
"#,
            "late job",
            2,
        ),
        (
            "a defer computes while another task trips",
            r#"fn count(c: Channel[int]) {
    defer {
        c.send(1)
        i := 0
        while i < 3000000 {
            i += 1
        }
        print("counted")
    }
}
fn grow(c: Channel[int]) {
    _ := c.recv()
    _ := fill()
}
test fn t() {
    c := Channel[int](1)
    parallel {
        spawn count(c)
        spawn grow(c)
    }
}
"#,
            "counted",
            1,
        ),
        (
            "the code after a defer that waited",
            r#"fn clean(c: Channel[int], d: Channel[int]) {
    defer {
        c.send(1)
        _ := d.recv()
        print("cleaned")
    }
}
fn sibling(c: Channel[int], d: Channel[int]) {
    clean(c, d)
    print("REACHED")
}
fn grow(c: Channel[int], d: Channel[int]) {
    defer d.send(1)
    _ := c.recv()
    _ := fill()
}
test fn t() {
    c := Channel[int](1)
    d := Channel[int](1)
    parallel {
        spawn sibling(c, d)
        spawn grow(c, d)
    }
}
"#,
            "cleaned",
            1,
        ),
    ];
    let mut cells = Vec::new();
    for (name, body, want, n) in programs {
        for t in THREADS {
            for _ in 0..3 {
                let src = format!("{DECLS}{late}{body}test fn after() {{\n    assert 1 == 1\n}}\n");
                cells.push((name, src, want, n, t));
            }
        }
    }
    judge(&cells, |(name, src, want, n, t)| {
        let got = chezzi_test("cell", src, t).1;
        let good = got.contains("OVER-MEMORY t ")
            && got.contains("PASS after")
            && !got.contains("REACHED")
            && !got.contains("deadlock")
            && got.lines().filter(|l| l.trim() == *want).count() == *n;
        (!good).then(|| format!("{name} T={t} want {n} x {want:?}\n{got}{src}"))
    });
}

/// A daemon's panic is no `--max-heap` abort: it still cuts the tasks a `defer` of `main` started,
/// so an endless one does not keep the run alive.
#[test]
fn a_daemon_panic_still_cuts_a_cleanups_tasks() {
    let src = r#"fn spin() {
    i := 0
    while true {
        i += 1
    }
}
fn bad(go: Channel[int]) {
    _ := go.recv()
    panic("daemon boom")
}
go := Channel[int]()
defer {
    parallel {
        spawn spin()
    }
}
spawn bad(go)
go.send(1)
_ := Channel[int]().recv()
"#;
    for t in THREADS {
        let dir = std::env::temp_dir().join(format!("chz-omhalt-run-{}-{t}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let path = dir.join("main.chz");
        std::fs::write(&path, src).expect("write program");
        let got = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .arg("run")
            .arg(&path)
            .env("CHEZZI_THREADS", t)
            .output()
            .expect("spawn chezzi");
        let _ = std::fs::remove_dir_all(&dir);
        let err = String::from_utf8_lossy(&got.stderr);
        assert!(
            got.status.code() == Some(1) && err.contains("daemon boom"),
            "T={t} {:?}\n{err}",
            got.status
        );
    }
}
