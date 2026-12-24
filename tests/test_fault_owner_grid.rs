//! The fault-owner grid: which row of a `chezzi test` report each fault lands on.
//!
//! One cell per reachable phase x fault source x prior verdict. The rule (owner, 2026-11-25): every fault appears once, on its owner's row. The first fault sets
//! the test's verdict; each later fault is an `  also <STATUS> (<file:line:col>) <msg>` line under
//! it, then its frames. A phase prefix (`before_each failed:`, `after_each failed:`, ...) names only
//! that hook's own fault; a daemon's fault reads as its message plus its frames. Each cell is one
//! program run through the built binary at `CHEZZI_THREADS=1`, `2` and unset, judged by one literal
//! stdout, an empty stderr and exit code 1. No `-v`, so no durations. A cell that waits for a
//! daemon's timer gives it a margin of 150 ms or more.

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

struct Got {
    code: Option<i32>,
    out: String,
    err: String,
}

/// Runs `chezzi <args> <file>` on `src` at the row's worker count. `timeout` bounds a hung child.
fn exec(args: &[&str], file: &str, src: &str, threads: &str) -> Got {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chz-fault-owner-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    std::fs::write(dir.join(file), src).expect("write program");
    let mut cmd = Command::new("timeout");
    cmd.args(["-k", "2", "20"])
        .arg(env!("CARGO_BIN_EXE_chezzi"))
        .args(args)
        .arg(file)
        .current_dir(&dir);
    match threads {
        "t1" => cmd.env("CHEZZI_THREADS", "1"),
        "t2" => cmd.env("CHEZZI_THREADS", "2"),
        "tdefault" => cmd.env_remove("CHEZZI_THREADS"),
        other => panic!("unknown worker row {other}"),
    };
    let out = cmd.output().expect("spawn chezzi");
    let _ = std::fs::remove_dir_all(&dir);
    Got {
        code: out.status.code(),
        out: String::from_utf8_lossy(&out.stdout).into_owned(),
        err: String::from_utf8_lossy(&out.stderr).into_owned(),
    }
}

/// One cell: `chezzi test <args> <file>` prints `want` on stdout, nothing on stderr, and exits 1
/// (cell 29), at every worker count. `default_runs` repeats the unset-count run, for a cell whose
/// fault races the test's own end.
fn cell(file: &str, args: &[&str], src: &str, want: &str, default_runs: usize) {
    let mut test_args = vec!["test"];
    test_args.extend_from_slice(args);
    for (threads, runs) in [("t1", 1), ("t2", 1), ("tdefault", default_runs)] {
        for run in 0..runs {
            let got = exec(&test_args, file, src, threads);
            assert!(
                got.code == Some(1) && got.out == want && got.err.is_empty(),
                "{file} {args:?} x {threads} run {run}\ncode={:?}\n--- want\n{want}--- got\n{}--- stderr\n{}--- program\n{src}",
                got.code,
                got.out,
                got.err,
            );
        }
    }
}

/// One PASSING cell: the same exact-output-and-empty-stderr check, but the run exits 0.
fn cell_pass(file: &str, args: &[&str], src: &str, want: &str) {
    let mut test_args = vec!["test"];
    test_args.extend_from_slice(args);
    for threads in ["t1", "t2", "tdefault"] {
        let got = exec(&test_args, file, src, threads);
        assert!(
            got.code == Some(0) && got.out == want && got.err.is_empty(),
            "{file} {args:?} x {threads}\ncode={:?}\n--- want\n{want}--- got\n{}--- stderr\n{}--- program\n{src}",
            got.code,
            got.out,
            got.err,
        );
    }
}

// Cell 1: a free test's own assert.
#[test]
fn c01_free_body_assert() {
    cell(
        "c01_test.chz",
        &[],
        "test fn t() {\n    assert 1 == 2\n}\n",
        r"FAIL t (c01_test.chz:2:5) assertion failed: 1 == 2

1 test(s): 0 passed, 1 failed, 0 errored
",
        1,
    );
}

// Cell 2: a test daemon's fault cuts a passing body. The cut is the same fault, not an `also`.
#[test]
fn c02_free_body_test_daemon_cut() {
    cell(
        "c02_test.chz",
        &[],
        r#"import std.time
test fn t() {
    spawn {
        panic("daemon boom")
    }
    _ := time.timer(300).recv()
    print("body finished")
}
"#,
        r"ERROR t (c02_test.chz:4:9) daemon boom
  at <spawned task> (called at c02_test.chz:3:5)

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 3: a free test fails its assert, then its daemon panics while the body's `defer` waits. (A
// failed test's reap waits for nothing: its fault cancels its jobs, so the defer is the wait.)
#[test]
fn c03_free_failed_then_test_daemon() {
    cell(
        "c03_test.chz",
        &[],
        r#"import std.time
test fn t() {
    spawn {
        _ := time.timer(50).recv()
        panic("late test daemon boom")
    }
    defer {
        _ := time.timer(200).recv()
        print("defer done")
    }
    assert 1 == 2
}
"#,
        r"FAIL t (c03_test.chz:11:5) assertion failed: 1 == 2
  also ERROR (c03_test.chz:5:9) late test daemon boom
  at <spawned task> (called at c03_test.chz:3:5)
    defer done

1 test(s): 0 passed, 1 failed, 0 errored
",
        1,
    );
}

/// Cells 4, 5 and 23: a job that sleeps 100 ms, then goes over `--max-heap` in one allocation
/// (measured: about 130 ms from the start on the release binary, 200 ms on the debug one). Only an
/// over-memory job fault reaches a test: an ordinary one is its `Task`'s `get()` outcome.
const OVER_MEMORY_JOB: &str = r#"import std.time
import Executor from std.concurrency.executor
fn bad() -> int {
    _ := time.timer(100).recv()
    xs := [0].repeat(2000000)
    return xs.len()
}
"#;

const MAX_HEAP: &[&str] = &["--max-heap=8000000"];

// Cell 4: a free test fails its assert, then a job its `defer` submits goes over memory while the
// defer waits. (A job submitted before the assert is cancelled by it.)
#[test]
fn c04_free_failed_then_over_memory_job() {
    let src = format!(
        "{OVER_MEMORY_JOB}test fn t() {{\n    ex := Executor.new(1)\n    defer {{\n        _ := ex.submit(fn(_): bad())\n        _ := time.timer(1000).recv()\n        print(\"defer done\")\n    }}\n    assert 1 == 2\n}}\n"
    );
    cell(
        "c04_test.chz",
        MAX_HEAP,
        &src,
        r"FAIL t (c04_test.chz:15:5) assertion failed: 1 == 2
  also OVER-MEMORY (c04_test.chz) test exceeded --max-heap (8000000 bytes)
    defer done

1 test(s): 0 passed, 1 failed, 0 errored
",
        1,
    );
}

// Cell 5: a free test's job never gets to allocate: the test's end cancels the pool a test leaves
// running (Go's exit rule), so the test passes with no over-memory.
#[test]
fn c05_free_passed_then_job_cancelled() {
    let src = format!(
        "{OVER_MEMORY_JOB}test fn t() {{\n    ex := Executor.new(1)\n    _ := ex.submit(fn(_): bad())\n}}\n"
    );
    cell_pass(
        "c05_test.chz",
        MAX_HEAP,
        &src,
        r"PASS t (c05_test.chz)

1 test(s): 1 passed, 0 failed, 0 errored
",
    );
}

// Cell 6: a free test fails its assert, then a file daemon panics while the body's `defer` waits.
// The fault ends the file: `b` does not run, and no `(file daemon)` row repeats the fault.
#[test]
fn c06_free_failed_then_file_daemon() {
    cell(
        "c06_test.chz",
        &[],
        r#"import std.time
trigger := Channel[int](1)
fn server() {
    _ := trigger.recv()
    _ := time.timer(50).recv()
    panic("server boom")
}
spawn server()
test fn a() {
    defer {
        _ := time.timer(200).recv()
        print("defer done")
    }
    trigger.send(1)
    assert 1 == 2
}
test fn b() {
    assert true
}
"#,
        r"FAIL a (c06_test.chz:15:5) assertion failed: 1 == 2
  also ERROR (c06_test.chz:6:5) server boom
  at server (called at c06_test.chz:8:7)
    defer done

1 test(s): 0 passed, 1 failed, 0 errored (1 not run: a file daemon faulted)
",
        1,
    );
}

// Cell 7: the suite's constructor faults: one row per test, with the phase prefix.
#[test]
fn c07_suite_ctor_own() {
    cell(
        "c07_test.chz",
        &[],
        r#"fn mk() -> int {
    panic("ctor boom")
    return 0
}
struct S {
    n: int = mk()
    test fn a(self) {
        assert true
    }
    test fn b(self) {
        assert true
    }
}
"#,
        r"ERROR S::a (c07_test.chz:2:5) suite construction failed: ctor boom
  at mk (called at c07_test.chz:6:14)
ERROR S::b (c07_test.chz:2:5) suite construction failed: ctor boom
  at mk (called at c07_test.chz:6:14)

2 test(s): 0 passed, 0 failed, 2 errored
",
        1,
    );
}

// Cell 8: `before_all` faults on its own: one row per test, with the phase prefix.
#[test]
fn c08_before_all_own() {
    cell(
        "c08_test.chz",
        &[],
        r#"struct S {
    n: int = 0
    fn before_all(self) {
        panic("setup boom")
    }
    test fn a(self) {
        assert true
    }
    test fn b(self) {
        assert true
    }
}
"#,
        r"ERROR S::a (c08_test.chz:4:9) before_all failed: setup boom
ERROR S::b (c08_test.chz:4:9) before_all failed: setup boom

2 test(s): 0 passed, 0 failed, 2 errored
",
        1,
    );
}

// Cell 9: a file daemon `before_all` started faults while the hook waits: one row per test, named
// by the daemon's fault, no prefix, no `(executor job)` row.
#[test]
fn c09_before_all_file_daemon() {
    cell(
        "c09_test.chz",
        &[],
        r#"import std.time
fn nap(ms: int) {
    _ := time.timer(ms).recv()
}
fn boom() {
    nap(10)
    panic("file daemon in before_all")
}
struct S {
    fn before_all(self) {
        spawn boom()
        nap(200)
        print("before_all end")
    }
    test fn t1(self) {
        print("t1")
    }
    test fn t2(self) {
        print("t2")
    }
}
"#,
        r"ERROR S::t1 (c09_test.chz:7:5) file daemon in before_all
  at boom (called at c09_test.chz:11:15)
ERROR S::t2 (c09_test.chz:7:5) file daemon in before_all
  at boom (called at c09_test.chz:11:15)

2 test(s): 0 passed, 0 failed, 2 errored
",
        1,
    );
}

// Cell 10: `before_each` faults on its own: the body is skipped, `after_each` runs.
#[test]
fn c10_before_each_own() {
    cell(
        "c10_test.chz",
        &[],
        r#"struct S {
    n: int = 0
    fn before_each(self) {
        panic("setup boom")
    }
    test fn body(self) {
        print("BODY RAN")
    }
    fn after_each(self) {
        print("AFTER_EACH RAN")
    }
}
"#,
        r"ERROR S::body (c10_test.chz:4:9) before_each failed: setup boom
    AFTER_EACH RAN

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 11: a daemon `before_each` started cuts the hook: the body is skipped, the fault is the
// daemon's own message, no prefix.
#[test]
fn c11_before_each_test_daemon() {
    cell(
        "c11_test.chz",
        &[],
        r#"import std.time
struct S {
    conn: int = 0
    fn before_each(self) {
        spawn {
            panic("daemon boom")
        }
        _ := time.timer(300).recv()
        print("before_each finished")
        self.conn = 42
    }
    test fn body(self) {
        print("BODY RAN with conn={self.conn}")
    }
    fn after_each(self) {
        print("AFTER_EACH RAN")
    }
}
"#,
        r"ERROR S::body (c11_test.chz:6:13) daemon boom
  at <spawned task> (called at c11_test.chz:5:9)
    AFTER_EACH RAN

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 12: a suite test's own assert.
#[test]
fn c12_suite_body_assert() {
    cell(
        "c12_test.chz",
        &[],
        "struct S {\n    n: int = 0\n    test fn body(self) {\n        assert 1 == 2\n    }\n}\n",
        r"FAIL S::body (c12_test.chz:4:9) assertion failed: 1 == 2

1 test(s): 0 passed, 1 failed, 0 errored
",
        1,
    );
}

// Cell 13: `after_each` faults on its own after a passing body.
#[test]
fn c13_after_each_own() {
    cell(
        "c13_test.chz",
        &[],
        r#"struct S {
    n: int = 0
    test fn body(self) {
        assert true
    }
    fn after_each(self) {
        panic("teardown boom")
    }
}
"#,
        r"ERROR S::body (c13_test.chz:7:9) after_each failed: teardown boom

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

/// Cells 14, 25 and 28: the body fails its assert, then `after_each` faults on its own.
const AFTER_EACH_AFTER_FAIL: &str = r#"struct S {
    n: int = 0
    test fn body(self) {
        assert 1 == 2
    }
    fn after_each(self) {
        panic("teardown boom")
    }
}
"#;

// Cell 14: the teardown's fault is listed under the body's verdict.
#[test]
fn c14_after_each_own_after_fail() {
    cell(
        "c14_test.chz",
        &[],
        AFTER_EACH_AFTER_FAIL,
        r"FAIL S::body (c14_test.chz:4:9) assertion failed: 1 == 2
  also ERROR (c14_test.chz:7:9) after_each failed: teardown boom

1 test(s): 0 passed, 1 failed, 0 errored
",
        1,
    );
}

// Cell 15: the body's daemon faults while `after_each` waits: the fault is the daemon's, not
// `after_each`'s, and the cleanup still runs to its end.
#[test]
fn c15_after_each_body_daemon() {
    cell(
        "c15_test.chz",
        &[],
        r#"import std.time
struct S {
    n: int = 0
    test fn body(self) {
        spawn {
            _ := time.timer(50).recv()
            panic("late daemon boom")
        }
    }
    fn after_each(self) {
        print("after_each start")
        _ := time.timer(300).recv()
        print("after_each CLEANUP DONE")
    }
}
"#,
        r"ERROR S::body (c15_test.chz:7:13) late daemon boom
  at <spawned task> (called at c15_test.chz:5:9)
    after_each start
    after_each CLEANUP DONE

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 16: as cell 15, and `after_each` then faults on its own: both are listed.
#[test]
fn c16_after_each_daemon_then_own() {
    cell(
        "c16_test.chz",
        &[],
        r#"import std.time
struct S {
    n: int = 0
    test fn body(self) {
        spawn {
            _ := time.timer(50).recv()
            panic("late daemon boom")
        }
    }
    fn after_each(self) {
        _ := time.timer(200).recv()
        panic("teardown boom")
    }
}
"#,
        r"ERROR S::body (c16_test.chz:7:13) late daemon boom
  at <spawned task> (called at c16_test.chz:5:9)
  also ERROR (c16_test.chz:12:9) after_each failed: teardown boom

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 17: the body fails its assert, then its daemon faults while `after_each` waits.
#[test]
fn c17_after_each_test_daemon_after_fail() {
    cell(
        "c17_test.chz",
        &[],
        r#"import std.time
struct S {
    n: int = 0
    test fn body(self) {
        spawn {
            _ := time.timer(50).recv()
            panic("late test daemon boom")
        }
        assert 1 == 2
    }
    fn after_each(self) {
        _ := time.timer(200).recv()
        print("cleanup done")
    }
}
"#,
        r"FAIL S::body (c17_test.chz:9:9) assertion failed: 1 == 2
  also ERROR (c17_test.chz:7:13) late test daemon boom
  at <spawned task> (called at c17_test.chz:5:9)
    cleanup done

1 test(s): 0 passed, 1 failed, 0 errored
",
        1,
    );
}

// Cell 18: `S::a` fails, then its `after_each` wakes a file daemon that faults: the fault goes
// under `S::a`, `S::b` does not run, no `(file daemon)` row. 40 runs at the default worker count.
#[test]
fn c18_after_each_file_daemon_after_fail() {
    cell(
        "c18_test.chz",
        &[],
        r#"trigger := Channel[int](1)
never := Channel[int](1)

fn server() {
    _ := trigger.recv()
    panic("server boom")
}

spawn server()

struct S {
    n: int = 0
    test fn a(self) {
        assert false, "plain failure"
    }
    fn after_each(self) {
        trigger.send(1)
        _ := never.recv()
    }
    test fn b(self) {
        assert true, "x"
    }
}
"#,
        r"FAIL S::a (c18_test.chz:14:9) assertion failed: plain failure
  also ERROR (c18_test.chz:6:5) server boom
  at server (called at c18_test.chz:9:7)

1 test(s): 0 passed, 1 failed, 0 errored (1 not run: a file daemon faulted)
",
        40,
    );
}

// Cell 19: the body panics, then `after_each` faults on its own.
#[test]
fn c19_after_each_own_after_error() {
    cell(
        "c19_test.chz",
        &[],
        r#"struct S {
    n: int = 0
    test fn body(self) {
        panic("body boom")
    }
    fn after_each(self) {
        panic("teardown boom")
    }
}
"#,
        r"ERROR S::body (c19_test.chz:4:9) body boom
  also ERROR (c19_test.chz:7:9) after_each failed: teardown boom

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 20: `after_all` faults on its own: its own `S::after_all` row.
#[test]
fn c20_after_all_own() {
    cell(
        "c20_test.chz",
        &[],
        r#"struct S {
    n: int = 0
    test fn a(self) {
        assert true
    }
    fn after_all(self) {
        panic("after_all boom")
    }
}
"#,
        r"PASS S::a (c20_test.chz)
ERROR S::after_all (c20_test.chz:7:9) after_all failed: after_all boom

2 test(s): 1 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 23: a module-level pool's job never gets to allocate: the file-end reap cancels a file
// daemon that has not run (Go), so the last test passes with no `(executor job)` row.
#[test]
fn c23_file_end_job_cancelled() {
    let src = format!(
        "{OVER_MEMORY_JOB}ex := Executor.new(1)\n_ := ex.submit(fn(_): bad())\ntest fn t() {{\n    assert true\n}}\n"
    );
    cell_pass(
        "c23_test.chz",
        MAX_HEAP,
        &src,
        r"PASS t (c23_test.chz)

1 test(s): 1 passed, 0 failed, 0 errored
",
    );
}

// Cell 24: a free test deadlocks: the verdict and its listing, no `also`.
#[test]
fn c24_free_body_deadlock() {
    cell(
        "c24_test.chz",
        &[],
        "never := Channel[int](1)\ntest fn t() {\n    _ := never.recv()\n}\n",
        r"ERROR t (c24_test.chz:3:10) deadlock: every task is blocked
  task 1: recv() on an empty channel at c24_test.chz:3:10

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 25: `--fail-fast` on cell 14's suite plus a second method: the row keeps its `also`, the
// second method does not run, and the stop counts no `not run`. 40 runs at the default count.
#[test]
fn c25_fail_fast_keeps_also() {
    // The second method goes inside the struct body.
    let suite = AFTER_EACH_AFTER_FAIL
        .strip_suffix("}\n")
        .expect("a struct body");
    let src = format!("{suite}    test fn second(self) {{\n        assert true\n    }}\n}}\n");
    cell(
        "c25_test.chz",
        &["--fail-fast"],
        &src,
        r"FAIL S::body (c25_test.chz:4:9) assertion failed: 1 == 2
  also ERROR (c25_test.chz:7:9) after_each failed: teardown boom

1 test(s): 0 passed, 1 failed, 0 errored
",
        40,
    );
}

// Cell 26: `-k` keeps two of three tests and a file daemon faults in the first: `not run` counts
// only the kept test it stopped.
#[test]
fn c26_filter_file_daemon() {
    cell(
        "c26_test.chz",
        &["-k", "t_"],
        r#"trigger := Channel[int](1)
never := Channel[int](1)
fn server() {
    _ := trigger.recv()
    panic("server boom")
}
spawn server()
test fn t_a() {
    trigger.send(1)
    _ := never.recv()
}
test fn t_b() {
    assert true
}
test fn other_c() {
    assert true
}
"#,
        r"ERROR t_a (c26_test.chz:5:5) server boom
  at server (called at c26_test.chz:7:7)

1 test(s): 0 passed, 0 failed, 1 errored (1 not run: a file daemon faulted) (1 filtered out)
",
        1,
    );
}

/// `out` with each `"duration_ms":<digits>` value replaced by `N`.
fn strip_durations(out: &str) -> String {
    let key = "\"duration_ms\":";
    let mut s = String::new();
    let mut rest = out;
    while let Some(i) = rest.find(key) {
        s.push_str(&rest[..i + key.len()]);
        s.push('N');
        rest = rest[i + key.len()..].trim_start_matches(|c: char| c.is_ascii_digit());
    }
    s.push_str(rest);
    s
}

// Cell 28: `--errors=json` on cell 14. The test object holds the one `also` entry (its key's place
// in the object is not pinned); everything else is today's object, and the totals count one fail.
#[test]
fn c28_json_also() {
    let also =
        r#""also":[{"line":7,"status":"error","message":"after_each failed: teardown boom"}]"#;
    let rest = r#"{"tests":[{"name":"S::body","file":"c14_test.chz","line":4,"status":"fail","message":"assertion failed: 1 == 2","duration_ms":N}],"file_errors":[],"totals":{"total":1,"passed":0,"failed":1,"errored":0,"over_memory":0,"timed_out":0,"filtered_out":0,"not_run":0,"file_errors":0}}
"#;
    for threads in ["t1", "t2", "tdefault"] {
        let got = exec(
            &["test", "--errors=json"],
            "c14_test.chz",
            AFTER_EACH_AFTER_FAIL,
            threads,
        );
        let out = strip_durations(&got.out);
        let without = out
            .replacen(&format!(",{also}"), "", 1)
            .replacen(&format!("{also},"), "", 1);
        assert!(
            got.code == Some(1)
                && out.matches(also).count() == 1
                && without == rest
                && got.err.is_empty(),
            "json x {threads}\ncode={:?}\n--- want {also} in\n{rest}--- got\n{}--- stderr\n{}",
            got.code,
            got.out,
            got.err,
        );
    }
}

// Cell 30: a file daemon faults while the module's top level waits: the fault names its source
// (an ownerless `(file daemon)` row with its frames), and both tests are `not run`. Only init's
// own fault keeps the `error initializing test module:` file error.
#[test]
fn c30_module_top_file_daemon() {
    cell(
        "c30_test.chz",
        &[],
        r#"import std.time as time

fn server() {
    panic("server boom")
}

spawn server()
_ := time.timer(100).recv()

test fn a() {
    assert true
}

test fn b() {
    assert true
}
"#,
        r"ERROR (file daemon) (c30_test.chz:4:5) server boom
  at server (called at c30_test.chz:7:7)

1 test(s): 0 passed, 0 failed, 1 errored (2 not run: a file daemon faulted)
",
        1,
    );
}

// Cell 31: a test daemon's fault cuts the body, and the body's `defer` faults while the cut
// unwinds it: the daemon's fault is the verdict, the `defer`'s is listed under it. A cut's unwind
// captures no trace, so that line has no frames.
#[test]
fn c31_test_daemon_cut_then_defer_fault() {
    cell(
        "c31_test.chz",
        &[],
        r#"import std.time
test fn t() {
    spawn {
        _ := time.timer(50).recv()
        panic("daemon boom")
    }
    defer {
        panic("defer boom")
    }
    _ := time.timer(300).recv()
    print("body finished")
}
"#,
        r"ERROR t (c31_test.chz:5:9) daemon boom
  at <spawned task> (called at c31_test.chz:3:5)
  also ERROR (c31_test.chz:8:9) defer boom

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 32: as cell 31, with a file daemon: the fault also ends the file, so `u` does not run.
#[test]
fn c32_file_daemon_cut_then_defer_fault() {
    cell(
        "c32_test.chz",
        &[],
        r#"import std.time
trigger := Channel[int](1)
fn server() {
    _ := trigger.recv()
    _ := time.timer(50).recv()
    panic("server boom")
}
spawn server()
test fn t() {
    defer {
        panic("defer boom")
    }
    trigger.send(1)
    _ := time.timer(300).recv()
    print("body finished")
}
test fn u() {
    assert true
}
"#,
        r"ERROR t (c32_test.chz:6:5) server boom
  at server (called at c32_test.chz:8:7)
  also ERROR (c32_test.chz:11:9) defer boom

1 test(s): 0 passed, 0 failed, 1 errored (1 not run: a file daemon faulted)
",
        1,
    );
}

// Cell 33: as cell 31, after a `recover:` caught an earlier fault of the body. The caught fault
// is handled, so it leaves no stamp: the daemon's fault still came first and is the verdict.
#[test]
fn c33_recovered_fault_leaves_no_stamp() {
    cell(
        "c33_test.chz",
        &[],
        r#"import std.time
fn f() {
    defer {
        panic("in defer")
    }
}
test fn t() {
    spawn {
        _ := time.timer(50).recv()
        panic("daemon boom")
    }
    r := recover {
        f()
    }
    match r {
        ?_: print("ok")
        !e: print("recovered")
    }
    defer {
        panic("defer boom")
    }
    _ := time.timer(300).recv()
}
"#,
        r"ERROR t (c33_test.chz:10:9) daemon boom
  at <spawned task> (called at c33_test.chz:8:5)
  also ERROR (c33_test.chz:20:9) defer boom
    recovered

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 34: the body's own fault `X` unwinds first, and a `recover:` inside its `defer` catches
// another fault. That catch handles only its own fault: `X` keeps its frames and its stamp, so it
// stays the verdict ahead of the later daemon fault.
#[test]
fn c34_recover_in_defer_keeps_outer_fault() {
    cell(
        "c34_test.chz",
        &[],
        r#"import std.time
fn g() {
    panic("inner")
}
fn h() {
    defer {
        _r := recover {
            g()
        }
        _ := time.timer(300).recv()
    }
    panic("X")
}
test fn t() {
    spawn {
        _ := time.timer(50).recv()
        panic("daemon boom")
    }
    h()
}
"#,
        r"ERROR t (c34_test.chz:12:5) X
  at h (called at c34_test.chz:19:5)
  also ERROR (c34_test.chz:17:9) daemon boom
  at <spawned task> (called at c34_test.chz:15:5)

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 35: as cell 34, with `X` raised two calls below `h`: the catch in `h`'s `defer` still
// handles only its own fault, so `X` keeps its frames and stays the verdict.
#[test]
fn c35_recover_in_defer_keeps_deeper_outer_fault() {
    cell(
        "c35_test.chz",
        &[],
        r#"import std.time
fn g() {
    panic("inner")
}
fn m() {
    panic("X")
}
fn k() {
    m()
}
fn h() {
    defer {
        _r := recover {
            g()
        }
        _ := time.timer(300).recv()
    }
    k()
}
test fn t() {
    spawn {
        _ := time.timer(50).recv()
        panic("daemon boom")
    }
    h()
}
"#,
        r"ERROR t (c35_test.chz:6:5) X
  at m (called at c35_test.chz:9:5)
  at k (called at c35_test.chz:18:5)
  at h (called at c35_test.chz:25:5)
  also ERROR (c35_test.chz:23:9) daemon boom
  at <spawned task> (called at c35_test.chz:21:5)

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 36: a `parallel:` child's fault cuts `h`, and a `recover:` in `h`'s `defer` catches another
// fault: the child's fault keeps its frames.
#[test]
fn c36_recover_in_defer_keeps_delivered_fault() {
    cell(
        "c36_test.chz",
        &[],
        r#"import std.time
fn g() {
    panic("inner")
}
fn boom() {
    _ := time.timer(20).recv()
    panic("child boom")
}
fn h() {
    defer {
        _r := recover {
            g()
        }
    }
    parallel {
        spawn: boom()
        _ := time.timer(300).recv()
    }
}
test fn t() {
    h()
}
"#,
        r"ERROR t (c36_test.chz:7:5) child boom
  at boom (called at c36_test.chz:16:16)
  at <spawned task> (called at c36_test.chz:16:9)

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 37: as cell 34, with the caught fault raised in a `hash` hook (a nested loop): the hook's
// fault is caught by the newer `recover:`, so it never replaces `X`'s frames or its place.
#[test]
fn c37_recover_in_defer_hook_fault_keeps_outer_fault() {
    cell(
        "c37_test.chz",
        &[],
        r#"import std.time
import Hashable from std.cmp
struct P(Hashable) {
    x: int
    fn hash(self) -> int {
        panic("inner")
    }
    fn eq(self, other: P) -> bool {
        return self.x == other.x
    }
}
fn h() {
    defer {
        _r := recover {
            m: Map[P, int] = {}
            m[P(1)] = 2
        }
        _ := time.timer(300).recv()
    }
    panic("X")
}
test fn t() {
    spawn {
        _ := time.timer(50).recv()
        panic("daemon boom")
    }
    h()
}
"#,
        r"ERROR t (c37_test.chz:20:5) X
  at h (called at c37_test.chz:27:5)
  also ERROR (c37_test.chz:25:9) daemon boom
  at <spawned task> (called at c37_test.chz:23:5)

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 38: a `parallel:` child faults at 20 ms and a daemon at 100 ms, while a `recover:` in `h`'s
// `defer` catches another fault: the delivered child fault keeps its place ahead of the daemon's.
#[test]
fn c38_delivered_fault_keeps_its_place() {
    cell(
        "c38_test.chz",
        &[],
        r#"import std.time
fn g() {
    panic("inner")
}
fn boom() {
    _ := time.timer(20).recv()
    panic("child boom")
}
fn h() {
    defer {
        _r := recover {
            g()
        }
        _ := time.timer(300).recv()
    }
    parallel {
        spawn: boom()
        _ := time.timer(300).recv()
    }
}
test fn t() {
    spawn {
        _ := time.timer(100).recv()
        panic("daemon boom")
    }
    h()
}
"#,
        r"ERROR t (c38_test.chz:7:5) child boom
  at boom (called at c38_test.chz:17:16)
  at <spawned task> (called at c38_test.chz:17:9)
  also ERROR (c38_test.chz:24:9) daemon boom
  at <spawned task> (called at c38_test.chz:22:5)

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 39: as cell 38, with the caught fault's recover block running a `defer` that panics too.
#[test]
fn c39_delivered_fault_keeps_its_place_past_a_recover_block_defer() {
    cell(
        "c39_test.chz",
        &[],
        r#"import std.time
fn g() {
    panic("inner")
}
fn boom() {
    _ := time.timer(20).recv()
    panic("child boom")
}
fn h() {
    defer {
        _r := recover {
            defer {
                panic("inner2")
            }
            g()
        }
        _ := time.timer(300).recv()
    }
    parallel {
        spawn: boom()
        _ := time.timer(300).recv()
    }
}
test fn t() {
    spawn {
        _ := time.timer(100).recv()
        panic("daemon boom")
    }
    h()
}
"#,
        r"ERROR t (c39_test.chz:7:5) child boom
  at boom (called at c39_test.chz:20:16)
  at <spawned task> (called at c39_test.chz:20:9)
  also ERROR (c39_test.chz:27:9) daemon boom
  at <spawned task> (called at c39_test.chz:25:5)

1 test(s): 0 passed, 0 failed, 1 errored
",
        1,
    );
}

// Cell 40: the body goes over `--max-heap` in a callee (so the abort drops the list), then its
// daemon panics while the body's `defer` waits. The trip came first, so it is the verdict and the
// daemon's later fault is an `also`: the abort takes its stamp at the trip, not when it is ranked.
// Margins (debug binary): the trip lands by ~40 ms, the panic at 250 ms, the `defer` ends at 600 ms.
#[test]
fn c40_over_memory_then_test_daemon_during_defer() {
    cell(
        "c40_test.chz",
        MAX_HEAP,
        r#"import std.time

fn boom() {
    time.sleep_ms(250)
    panic("daemon boom")
}

fn grow() -> int {
    xs := [0].repeat(2000000)
    return xs.len()
}

test fn t() {
    spawn boom()
    defer {
        time.sleep_ms(600)
        print("defer done")
    }
    print(grow())
}
"#,
        r"OVER-MEMORY t (c40_test.chz) test exceeded --max-heap (8000000 bytes)
  also ERROR (c40_test.chz:5:5) daemon boom
  at boom (called at c40_test.chz:14:11)
    defer done

1 test(s): 0 passed, 0 failed, 0 errored, 1 over-memory
",
        1,
    );
}
