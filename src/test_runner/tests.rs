//! `chezzi test` runner unit tests. Moved out of `src/test_runner.rs`; `super::*` is that module.

use super::*;

/// Process-wide lock serializing the `--max-heap` tests that submit hundreds of jobs to a real
/// `Executor` (the run's workers come from one process-wide worker count and runner budget,
/// `width::RUNNERS`, shared by every test in the process — same shape as
/// `native::rand::TEST_RNG_LOCK` / `vm::TEST_WORKER_LOCK`). Two of these tests running concurrently
/// (the default under `cargo test`'s multi-threaded harness) both flood the ONE shared runner
/// budget at once, so a job that would normally dispatch and finish almost immediately instead
/// queues behind a SIBLING test's few hundred jobs. That queue backlog is real, accounted memory
/// (`ExecutorCore::pending`), not a measurement bug — and it is
/// indistinguishable in total bytes from the retention regression these tests exist to catch
/// (both are `job_count × payload_size`), so no cap value or payload size can tell them apart
/// while they race. Measured: `executor_results_are_not_retained` alone passes 100% (10/10, both
/// `--test-threads=1` and full suite in isolation); run concurrently with its siblings below
/// (`cargo test --lib -- executor`, `--test-threads=4`, this file's shared pool under
/// contention) it failed **10/10**, OVER-MEMORY, even at 4× (32 MB) and did not clear until the
/// cap was widened to within shouting distance of the full 300 MB backlog (350 MB) — at which
/// point the cap can no longer catch a real regression either, so widening the margin was not a
/// fix, it was hiding the same failure at a bigger number. Serializing the family below is what
/// keeps the cap tight AND deterministic.
static EXEC_MEM_CAP_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

use crate::test_support::TmpDir;

#[path = "../../tests/support/host_call.rs"]
mod host_call;

use host_call::HOST_CALL;

#[test]
fn b4_happy_path_all_pass() {
    let d = TmpDir::new();
    let f = d.write(
            "math_test.chz",
            "test fn one() {\n    assert 1 + 1 == 2\n}\ntest fn two() {\n    assert \"a\" + \"b\" == \"ab\"\n}\n",
        );
    let report = run_tests(&f);
    assert!(
        report.passed,
        "all tests should pass; report:\n{}",
        report.text
    );
    assert!(report.text.contains("PASS one"), "report:\n{}", report.text);
    assert!(report.text.contains("PASS two"), "report:\n{}", report.text);
    assert!(
        report.text.contains("2 test(s): 2 passed, 0 failed"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn b5_failure_reports_file_and_line() {
    let d = TmpDir::new();
    // The failing `assert` is on line 3.
    let f = d.write(
        "fail_test.chz",
        "test fn boom() {\n    x := 1\n    assert x == 2, \"x must be two\"\n}\n",
    );
    let report = run_tests(&f);
    assert!(
        !report.passed,
        "the run must fail; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("FAIL boom"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("fail_test.chz:3"),
        "report must carry file:line; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("x must be two"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn dir_walk_collects_test_files_only() {
    let d = TmpDir::new();
    d.write("a_test.chz", "test fn a() {\n    assert true\n}\n");
    d.write("b_test.chz", "test fn b() {\n    assert true\n}\n");
    d.write("not_a_test.chz", "print(\"ignored\")\n"); // no `_test.chz` suffix
    let report = run_tests(&d.0);
    assert!(report.passed, "report:\n{}", report.text);
    assert!(report.text.contains("PASS a"), "report:\n{}", report.text);
    assert!(report.text.contains("PASS b"), "report:\n{}", report.text);
    assert!(
        report.text.contains("2 test(s): 2 passed, 0 failed"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn compile_error_in_test_file_reports_once() {
    let d = TmpDir::new();
    // A type error (assert on a non-bool) fails the whole file before any test runs. It must be
    // reported ONCE as ERROR, not as a phantom `FAIL …:0`, and must not inflate the test count.
    let f = d.write("broken_test.chz", "test fn t() {\n    assert 1\n}\n");
    let report = run_tests(&f);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(report.text.contains("ERROR"), "report:\n{}", report.text);
    assert!(
        !report.text.contains(":0)"),
        "no phantom :0 line; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("0 test(s)"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("file error(s)"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn clean_test_file_with_zero_tests_fails() {
    // A `*_test.chz` that compiles cleanly but declares no `test fn` (e.g. the `test` keyword was
    // forgotten) must NOT pass with exit 0 — that would be indistinguishable from a green run.
    let d = TmpDir::new();
    let f = d.write(
        "empty_test.chz",
        "fn helper() {\n    print(\"not a test\")\n}\n",
    );
    let report = run_tests(&f);
    assert!(
        !report.passed,
        "zero discovered tests must fail; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("no tests discovered"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn w8_37_fault_verdict_drops_stack_frames() {
    // `chezzi run` on the same fault prints the callee frame:
    //   runtime error (g.chz:4:12): index 9 out of bounds (len 1)
    //     at boom (called at g.chz:5:5)
    // `chezzi test` must show the same frame line for a faulting `test fn` — it currently
    // drops it (docs/contributing/gaps.md W8-37).
    let d = TmpDir::new();
    let f = d.write(
            "f37_test.chz",
            "fn boom(xs: List[int]) -> int {\n    return xs[9]\n}\n\ntest fn t() {\n    xs := [1]\n    boom(xs)\n}\n",
        );
    let report = run_tests(&f);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("at boom"),
        "expect: report must carry the callee frame 'at boom (called at ...)' \
             like `chezzi run` does; report:\n{}",
        report.text
    );
}

#[test]
fn w8_37_fault_verdict_carries_line_and_col() {
    // Same repro as `w8_37_fault_verdict_drops_stack_frames`; this pins the position half:
    // the fault's own span must render as `line:col`, not `line` alone.
    let d = TmpDir::new();
    let f = d.write(
            "f37_test.chz",
            "fn boom(xs: List[int]) -> int {\n    return xs[9]\n}\n\ntest fn t() {\n    xs := [1]\n    boom(xs)\n}\n",
        );
    let report = run_tests(&f);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("f37_test.chz:2:12)"),
        "report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("f37_test.chz:2)"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn w8_37_file_type_error_carries_line_and_col() {
    let d = TmpDir::new();
    let f = d.write(
        "h37_test.chz",
        "test fn t() {\n    x: int = \"s\"\n    assert true\n}\n",
    );
    let report = run_tests(&f);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("type error ("),
        "report:\n{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("h37_test.chz:2:14): cannot assign str to variable of type int"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn w8_37_failing_assert_renders_no_frame_line() {
    // A plain failing `assert` in the test body itself captures exactly ONE frame: the invoke
    // frame `Vm::invoke_test` pushes with `Span::RUNTIME` (file 0). `traced_fault_site` must drop it
    // (`## Digest` gotchas 9 and 10), or every failing test would spuriously render
    // `  at t (called at line 1, col 1)`.
    let d = TmpDir::new();
    let f = d.write("a_test.chz", "test fn t() {\n    assert 1 == 2\n}\n");
    let report = run_tests(&f);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("a_test.chz:2:5)"),
        "report:\n{}",
        report.text
    );
    assert!(!report.text.contains("  at "), "report:\n{}", report.text);
}

#[test]
fn non_test_file_path_errors() {
    let d = TmpDir::new();
    let f = d.write("plain.chz", "print(\"hi\")\n");
    let report = run_tests(&f);
    assert!(!report.passed);
    assert!(
        report.text.contains("not a *_test.chz file"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn c3_suite_lifecycle_order_and_shared_fixture() {
    let d = TmpDir::new();
    // A suite with a shared `log` fixture (a list) mutated by hooks + tests. Each test asserts
    // the hook order it should observe, and after_each runs even when a test fails.
    let src = "\
struct Suite {
    log: List[str] = []
    fn before_all(self) {
        self.log.push(\"before_all\")
    }
    fn after_all(self) {
        self.log.push(\"after_all\")
    }
    fn before_each(self) {
        self.log.push(\"before_each\")
    }
    fn after_each(self) {
        self.log.push(\"after_each\")
    }

    test fn first(self) {
        # before_all once, then before_each for this test
        assert self.log == [\"before_all\", \"before_each\"], \"first ordering\"
    }

    test fn second(self) {
        # first ran: before_all, before_each, (test), after_each, then before_each again
        assert self.log == [\"before_all\", \"before_each\", \"after_each\", \"before_each\"], \"second ordering\"
    }
}
";
    let f = d.write("suite_test.chz", src);
    let report = run_tests(&f);
    assert!(
        report.passed,
        "suite ordering should hold; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("PASS Suite::first"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("PASS Suite::second"),
        "report:\n{}",
        report.text
    );
}

// `chz_suite_passes` moved to `tests/chz_suite.rs` (Task 7b): `vm::pool` was one process-wide
// `OnceLock` (since deleted; the worker count and the runner budget `width::RUNNERS` are
// process-wide the same way), and running the whole `tests/chz` dogfood suite inside this shared
// lib-test binary meant it contended with ~4150 unrelated tests for that one pool under
// `RUST_TEST_THREADS=4` — measured 8/8 failures on `cancel_interrupts_a_sleeping_job`'s wall-clock
// bound (`tests/chz/stdlib/sleep_cancel_test.chz:45`). A dedicated integration-test binary gets the
// pool to itself (cargo runs test binaries one at a time), matching the same fix already applied to
// `executor_results_not_retained.rs` / `executor_reentrant_shutdown.rs` / `chezzi_threads_cli.rs`.

#[test]
fn error_bucket_for_non_assert_fault() {
    // A test whose body faults on something OTHER than `assert` (here an out-of-bounds index) is
    // an unexpected fault → the ERROR bucket, not FAIL. Indexing is dynamic, so it faults at
    // runtime rather than being caught by the checker.
    let d = TmpDir::new();
    let f = d.write(
        "boom_test.chz",
        "test fn boom() {\n    xs := [1]\n    y := xs[5]\n    print(y)\n}\n",
    );
    let report = run_tests(&f);
    assert!(
        !report.passed,
        "an errored test fails the run; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("ERROR boom"),
        "non-assert fault must render ERROR; report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("FAIL boom"),
        "must NOT be a FAIL; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("1 errored"),
        "summary must count the ERROR bucket; report:\n{}",
        report.text
    );
}

#[test]
fn fail_bucket_for_assert_false() {
    // A plain `assert false` is the intended failure signal → FAIL, never ERROR.
    let d = TmpDir::new();
    let f = d.write(
        "af_test.chz",
        "test fn boom() {\n    assert false, \"nope\"\n}\n",
    );
    let report = run_tests(&f);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("FAIL boom"),
        "report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("ERROR boom"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("1 failed, 0 errored"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn passing_test_is_pass_and_report_passed() {
    let d = TmpDir::new();
    let f = d.write(
        "ok_test.chz",
        "test fn one() {\n    assert true\n}\ntest fn two() {\n    assert true\n}\n",
    );
    let report = run_tests(&f);
    assert!(report.passed, "report:\n{}", report.text);
    assert!(
        report
            .text
            .contains("2 test(s): 2 passed, 0 failed, 0 errored"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn hook_fault_is_error_not_fail() {
    // A fault in a setup hook (here `before_each`) means the fixture crashed — that is ERROR-class
    // (the test itself never got to run its assertions), regardless of whether the hook used
    // `assert` or faulted some other way.
    let d = TmpDir::new();
    let src = "\
struct Suite {
    fn before_each(self) {
        xs := [1]
        y := xs[5]
        print(y)
    }

    test fn t(self) {
        assert true
    }
}
";
    let f = d.write("hook_test.chz", src);
    let report = run_tests(&f);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("ERROR Suite::t"),
        "hook fault is ERROR-class; report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("FAIL Suite::t"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn over_memory_bucket_for_runaway_alloc() {
    // A test that grows an unbounded list under a LOW cap must land in the OverMemory bucket —
    // the trip is deterministic-in-VM, not OS RSS.
    let d = TmpDir::new();
    // Push a fresh heap list each iteration: the cap is checked only at GC boundaries, and GC
    // fires on `Obj`-count growth — a loop pushing inline ints (no `Obj` alloc) would never
    // trigger a sweep and so never trip the cap (the documented GC-granularity limit).
    let f = d.write(
            "boom_test.chz",
            "test fn boom() {\n    xs: List[List[int]] = []\n    for i in 0..1000000 {\n        xs.push([i])\n    }\n}\n",
        );
    {
        let report = run_tests_capped(&f, 1_000_000);
        assert!(
            !report.passed,
            "over-memory must fail the run; report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("OVER-MEMORY boom"),
            "runaway alloc must render OVER-MEMORY; report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("over-memory"),
            "summary must count the bucket; report:\n{}",
            report.text
        );
        assert!(
            !report.text.contains("FAIL boom") && !report.text.contains("ERROR boom"),
            "must be OVER-MEMORY, not FAIL/ERROR; report:\n{}",
            report.text
        );
    }
}

/// gaps.md W6-10 — the natural *concurrent* runaway — an unbounded channel backlog, or data
/// parked in `Shared` boxes — trips the cap like any other. M3.2: a channel holds its values
/// themselves, so a backlog of 200000 distinct 8-int lists is heap objects the slot walk counts
/// (Go `membacklog.go`, M3.2 report: `distinct_lists_x200000 20.4 MB`, past the 8 MB cap).
#[test]
fn over_memory_counts_offheap_wire_payload() {
    let d = TmpDir::new();
    const CAP: usize = 8_000_000;
    let d2 = TmpDir::new();
    let backlog = d.write(
        "backlog_test.chz",
        "test fn backlog() {\n    ch := Channel[List[int]](200000)\n    \
             for i in 0..200000 {\n        ch.send([i, i, i, i, i, i, i, i])\n    }\n}\n",
    );
    // The sibling single-value path: data parked in `Shared` boxes. A 150000-item list is 1.2
    // MB. M3.3: a box holds what it is given by handle, so each `update` parks its own copy
    // (`xs.copy()`, Go: `append(acc, slices.Clone(xs))`) and a box holds ~3.6 MB: one box is under
    // the cap (`one` below PASSes), three are over it (the slot walk reaches each box's value).
    const BOXES: &str = "import Shared from std.concurrency\n\n\
             fn keep(acc: List[List[int]], xs: List[int]) -> List[List[int]] {\n    \
             acc.push(xs)\n    return acc\n}\n\n\
             fn fill(n: int) -> List[Shared[List[List[int]]]] {\n    \
             xs: List[int] = []\n    for i in 0..150000 {\n        xs.push(i)\n    }\n    \
             boxes: List[Shared[List[List[int]]]] = []\n    for _b in 0..n {\n        \
             s: Shared[List[List[int]]] = Shared([])\n        for _k in 0..3 {\n            \
             s.update(fn(acc): keep(acc, xs.copy()))\n        }\n        boxes.push(s)\n    }\n    return boxes\n}\n\n";
    let parked = d2.write(
        "parked_test.chz",
        &format!(
            "{BOXES}test fn parked() {{\n    boxes := fill(3)\n    \
                 zs: List[int] = []\n    for i in 0..2000 {{\n        zs = [i]\n    }}\n    \
                 assert boxes.len() == 3 and zs.len() == 1\n}}\n"
        ),
    );
    let d3 = TmpDir::new();
    let one = d3.write(
        "one_test.chz",
        &format!(
            "{BOXES}test fn one() {{\n    boxes := fill(1)\n    \
                 zs: List[int] = []\n    for i in 0..2000 {{\n        zs = [i]\n    }}\n    \
                 assert boxes.len() == 1 and zs.len() == 1\n}}\n"
        ),
    );
    let report = run_tests_capped(&one, CAP);
    assert!(
        report.text.contains("PASS one"),
        "one box of the three is under the cap; report:\n{}",
        report.text
    );
    // TICKET-246 — the `RwShared` twins: the same programs, `write` for `update`. Three
    // boxes trip the cap only when the accounting walk reads each box's value.
    for (n, want) in [(3, "OVER-MEMORY rw"), (1, "PASS rw")] {
        let d = TmpDir::new();
        let src = format!(
            "{BOXES}test fn rw() {{\n    boxes := fill({n})\n    \
                 zs: List[int] = []\n    for i in 0..2000 {{\n        zs = [i]\n    }}\n    \
                 assert boxes.len() == {n} and zs.len() == 1\n}}\n"
        )
        .replace("Shared", "RwShared")
        .replace("s.update(", "s.write(");
        let report = run_tests_capped(&d.write("rw_test.chz", &src), CAP);
        assert!(
            report.text.contains(want),
            "import RwShared from std.concurrency\n{n} RwShared box(es): want {want}; report:\n{}",
            report.text
        );
    }
    for (label, f) in [("backlog", &backlog), ("parked", &parked)] {
        {
            let report = run_tests_capped(f, CAP);
            assert!(
                report.text.contains(&format!("OVER-MEMORY {label}")),
                "a channel backlog or parked boxes must trip the cap ({label}); \
                     report:\n{}",
                report.text
            );
            assert!(
                !report.text.contains(&format!("FAIL {label}"))
                    && !report.text.contains(&format!("ERROR {label}")),
                "must be OVER-MEMORY, not FAIL/ERROR ({label}); \
                     report:\n{}",
                report.text
            );
        }
    }
}

/// W7-26 — the same backlog held by an `Executor`'s finished jobs. `--max-heap` read only the
/// core's `inner` queue, the lazy half: `submit` runs eagerly, so `inner` stays empty and each
/// finished job's outcome lands in `eager` instead, reached by `live_bytes` nowhere.
///
/// W7-27 re-base: the backlog is the jobs' buffered OUTPUT, not their return values. Return
/// values are no longer retained at all (nothing can read them — see
/// `executor_results_are_not_retained`), so `out`/`stderr` are what the eager accounting still
/// has to count: they are held to the job's task-order slot for the W7-5c flush, unbounded.
/// Re-measured on the release binary for the program BELOW, not inherited from the pre-re-base
/// one: `chezzi test --max-heap=8000000` → **OVER-MEMORY, rc=1, peak RSS 30 MB**, and the
/// generous-cap control → **PASS, rc=0, peak 67 MB**.
///
/// The negative direction is in the same test: a generous cap must still PASS, or the fix is
/// just a way to fail everything.
#[test]
fn over_memory_counts_an_executor_result_backlog() {
    // Serialize against the other heavy `Executor` `--max-heap` tests — see the lock's doc.
    let _lock = EXEC_MEM_CAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    const CAP: usize = 8_000_000;
    let d = TmpDir::new();
    // ~100 KB blob built once, CAPTURED by 300 jobs that each print it — 30 MB of buffered
    // output held until `shutdown()`. The capture is load-bearing: wiring it at each submit is
    // what paces the parent's sweeps (a job building its own payload leaves the parent with
    // nothing to trigger a GC on; see the W7-26r sampling residual on the gaps.md row).
    let ex = d.write(
        "ex_test.chz",
        "import Executor from std.concurrency.executor\n\ntest fn execres() {\n    parts: List[str] = []\n    \
             for i in 0..10000 {\n        parts.push(\"0123456789\")\n    }\n    \
             blob := \"\".join(parts)\n    ex := Executor.new(1)\n    for i in 0..300 {\n        \
             ex.submit(fn(_): print(blob))\n    }\n    ex.shutdown()\n    assert true\n}\n",
    );
    {
        let report = run_tests_capped(&ex, CAP);
        assert!(
            report.text.contains("OVER-MEMORY execres"),
            "an executor's buffered-output backlog must trip the cap; \
                 report:\n{}",
            report.text
        );
        assert!(
            !report.text.contains("FAIL execres") && !report.text.contains("ERROR execres"),
            "must be OVER-MEMORY, not FAIL/ERROR; report:\n{}",
            report.text
        );
        let generous = run_tests_capped(&ex, 4_000_000_000);
        assert!(
            generous.text.contains("PASS execres"),
            "the same program under a generous cap must still PASS; \
                 report:\n{}",
            generous.text
        );
    }
}

// W7-27 — an `Executor` job's RETURN VALUE is not retained (`submit` returns nil, Chezzi has no
// futures, and `reduce_task_slots` reads only `out`/`stderr`). MOVED to its own process:
// `tests/executor_results_not_retained.rs`. At this test's 8 MB cap and ~1 MB per job, as few
// as 8 of its OWN 300 submissions sitting queued-but-not-dispatched trips the cap — genuine,
// correctly-accounted memory, not a measurement bug — so sharing this binary's ONE process-wide
// `vm::pool` (since deleted; the runner budget is process-wide the same way) with its ~65
// `executor`-named lib-test siblings made it fail 10/10 under `RUST_TEST_THREADS=4`, and widening
// the cap only hid that (still 10/10 at 4× the cap; it did not clear until the cap was within
// shouting distance of the FULL backlog, at which point a genuine regression could no longer trip
// it either). See the new file's header for the full evidence and the `EXEC_MEM_CAP_LOCK` doc
// above for the sibling family this paired with before the move.

/// W7-26r — the cap must be observed while the parent fiber is BLOCKED IN A JOIN, where it
/// reaches no instruction boundary and so never sweeps. Both programs below build their payload
/// inside the task (nothing is captured, so the parent hands over ~nothing at spawn/submit and has
/// nothing to trigger a GC on) and hold it as buffered OUTPUT, which is retained to the join for
/// the task-order flush (W7-5c). Measured on the release binary against an 8 MB cap, ~1 MB × 300:
/// **PASS at 622 MB** (executor) and **PASS at 733 MB** (nursery) — the nursery half was counted
/// NOWHERE at all, its slots living outside every `Heap`.
///
/// The fix puts the observation on the producer, which is where both owning ancestors put it
/// (measured 2026-08-06): CPython's `ThreadPoolExecutor` under a 300 MB `RLIMIT_AS` raised
/// `MemoryError` in the WORKER at job 57/500 while `main` sat in `ex.shutdown()`; Go 1.26 under
/// `GOMEMLIMIT=32MiB` ran 7 GC cycles while `main` was blocked in `wg.Wait()`.
///
/// Payload here is ~100 KB × 300 = ~30 MB of backlog against the same 8 MB cap — enough to trip
/// several times over without making the test suite carry the 700 MB repro.
#[test]
fn over_memory_trips_while_the_parent_is_blocked_in_a_join() {
    // Serialize against the other heavy `Executor` `--max-heap` tests — see the lock's doc.
    let _lock = EXEC_MEM_CAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    const CAP: usize = 8_000_000;
    // `noisy()` captures NOTHING: it builds ~100 KB and prints it, so the retained bytes appear
    // only after the parent has already blocked in its join.
    let noisy = "fn noisy() {\n    parts: List[str] = []\n    \
                     for k in 0..10000 {\n        parts.push(\"0123456789\")\n    }\n    \
                     print(\"\".join(parts))\n}\n\n";
    let d = TmpDir::new();
    let ex = d.write(
        "join_test.chz",
        &format!(
            "import Executor from std.concurrency.executor\n\n{noisy}test fn exjoin() {{\n    ex := Executor.new(1)\n    \
                 for i in 0..300 {{\n        ex.submit(fn(_): noisy())\n    }}\n    ex.shutdown()\n    assert true\n}}\n"
        ),
    );
    let d2 = TmpDir::new();
    let nursery = d2.write(
        "nurs_test.chz",
        &format!(
            "{noisy}test fn nursjoin() {{\n    parallel {{\n        for i in 0..300 {{\n            \
                 spawn noisy()\n        }}\n    }}\n    assert true\n}}\n"
        ),
    );
    for (label, f) in [("exjoin", &ex), ("nursjoin", &nursery)] {
        let report = run_tests_capped(f, CAP);
        assert!(
            report.text.contains(&format!("OVER-MEMORY {label}")),
            "a backlog grown entirely while the parent is blocked in its join must trip the cap \
                 ({label}); report head:\n{}",
            &report.text[..report.text.len().min(2000)]
        );
        assert!(
            !report.text.contains(&format!("FAIL {label}"))
                && !report.text.contains(&format!("ERROR {label}")),
            "must be OVER-MEMORY, not FAIL/ERROR ({label}); report head:\n{}",
            &report.text[..report.text.len().min(2000)]
        );
        // The negative direction: the trip needs the RETAINED BACKLOG ALONE to exceed the whole
        // cap, so the identical program under a generous one must still run to completion.
        let generous = run_tests_capped(f, 4_000_000_000);
        assert!(
            generous.text.contains(&format!("PASS {label}")),
            "the same program under a generous cap must still PASS ({label}); report head:\n{}",
            &generous.text[..generous.text.len().min(2000)]
        );
    }
}

/// A job's own live payload counts against `--max-heap` while it runs. `Executor.new(60)` runs all
/// 60 concurrently, and each builds its own ~1 MB `own`, so ~60 MB live trips an 8 MB cap. A job
/// that builds nothing (`captured`) holds only the submitter's ~1 MB string by handle (M3.4, Go:
/// a goroutine shares the captured string), so any number of them pass; the control shrinks the
/// capture so even a fully backed-up queue cannot trip.
///
/// The job body OUTLASTS the submit loop, so the payloads are live while the cap is read. The
/// 1 s absolute deadline is sized from the old measurement window (idle trip ~0.1 s, 24 background
/// spinners ~0.3 s); it is 10x that margin so the test is not green-but-vacuous.
#[test]
fn over_memory_counts_a_jobs_live_payload() {
    // Serialize against the other heavy `Executor` `--max-heap` tests — see the lock's doc.
    let _lock = EXEC_MEM_CAP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    const CAP: usize = 8_000_000;
    // Every job that has NOT FINISHED counts (TICKET-205), so the trip needs the jobs to outlast
    // the submit loop — hence a body that spins past it.
    let prog = |blob_len: usize, n: usize, body: &str| {
        format!(
            "import Executor from std.concurrency.executor\nimport std.time\n\ntest fn queued() {{\n    \
                 parts: List[str] = []\n    \
                 for i in 0..{blob_len} {{\n        parts.push(\"0123456789\")\n    }}\n    \
                 blob := \"\".join(parts)\n    deadline := time.monotonic() + 1.0\n    \
                 fn job() -> int {{\n{body}\n    }}\n    \
                 ex := Executor.new({n})\n    for i in 0..60 {{\n        ex.submit(fn(_): job())\n    }}\n    \
                 ex.shutdown()\n    assert true\n}}\n"
        )
    };
    let d = TmpDir::new();
    // The job body is a CPU SPIN on a shared absolute deadline. A job is charged to the submitter
    // until it finishes (TICKET-205), whether it is queued, running or preempted, so the spin
    // only needs to outlast the submit loop. (Before TICKET-205 only a job that had not STARTED
    // was charged, and the spin was what kept a pool slot held.)
    //
    // The deadline is ABSOLUTE and captured before the submit loop, so every job stops at the same
    // instant however many rounds the pool needs — and it stops WITHOUT being told, which is the
    // point: the OVER-MEMORY verdict aborts the submitter, so a flag-driven spin would never be
    // released and would burn 12 cores for the rest of this test process.
    //
    // 1.0 s is sized from the measured window between the first submit and the trip: ~0.06-0.10 s
    // idle (a 0.05 s deadline PASSED 3/3 — the queue drained first — and 0.10 s tripped 3/3) and
    // ~0.15-0.30 s under 24 background CPU spinners on a 12-core box (0.15 s passed 3/3, 0.30 s
    // tripped 3/3). Under that window the test goes green-but-vacuous, which is why the margin is
    // 10x idle and not 2x.
    let slow = d.write(
            "slow_test.chz",
            // ~1 MB that each job builds for itself × the unfinished ones — many times the cap.
            &prog(
                100_000,
                60,
                "        own := blob + \"!\"\n        while time.monotonic() < deadline {}\n        return own.len()",
            ),
        );
    // M3.4: the same 60 jobs over the ONE captured ~1 MB `blob` and nothing of their own hold
    // ~1 MB: the capture is the submitter's string, not a copy per job.
    let dc = TmpDir::new();
    let captured = dc.write(
        "captured_test.chz",
        &prog(
            100_000,
            1,
            "        while time.monotonic() < deadline {}\n        return blob.len()",
        ),
    );
    let report = run_tests_capped(&captured, CAP);
    assert!(
        report.text.contains("PASS queued"),
        "60 jobs sharing one captured ~1 MB string hold ~1 MB; report head:\n{}",
        &report.text[..report.text.len().min(2000)]
    );
    let report = run_tests_capped(&slow, CAP);
    assert!(
        report.text.contains("OVER-MEMORY queued"),
        "what jobs submitted but not finished hold must count against the cap; report head:\n{}",
        &report.text[..report.text.len().min(2000)]
    );
    let generous = run_tests_capped(&slow, 4_000_000_000);
    assert!(
        generous.text.contains("PASS queued"),
        "the same program under a generous cap must still PASS; report head:\n{}",
        &generous.text[..generous.text.len().min(2000)]
    );
    // Control: the same 60 queued jobs holding the same pool threads, but a ~10 KB capture — the
    // whole queue is well under the cap however the scheduler orders it, so this run may never
    // trip. It is what proves the charge above is a MEASUREMENT and not "an executor with a
    // queue is over the cap".
    let d2 = TmpDir::new();
    let small = d2.write(
        "small_test.chz",
        &prog(
            1_000,
            1,
            "        while time.monotonic() < deadline {}\n        return blob.len()",
        ),
    );
    let report = run_tests_capped(&small, CAP);
    assert!(
        report.text.contains("PASS queued"),
        "a queue whose whole contents fit under the cap must not trip; report head:\n{}",
        &report.text[..report.text.len().min(2000)]
    );
    // A captured `Shared` is ONE allocation: 60 jobs holding the same ~1 MB box hold ~1 MB, so an
    // ~1 MB heap with a 20 MB cap passes.
    let d3 = TmpDir::new();
    let shared = d3.write(
        "shared_test.chz",
        "import Shared from std.concurrency\nimport Executor from std.concurrency.executor\nimport std.time\n\ntest fn queued() {\n    \
             parts: List[str] = []\n    for i in 0..100000 {\n        \
             parts.push(\"0123456789\")\n    }\n    box := Shared(\"\".join(parts))\n    \
             deadline := time.monotonic() + 1.0\n    \
             fn job() -> int {\n        while time.monotonic() < deadline {}\n        return box.get().len()\n    }\n    \
             ex := Executor.new(1)\n    for i in 0..60 {\n        ex.submit(fn(_): job())\n    }\n    \
             ex.shutdown()\n    assert true\n}\n",
    );
    let report = run_tests_capped(&shared, 20_000_000);
    assert!(
        report.text.contains("PASS queued"),
        "60 queued jobs sharing ONE ~1 MB box hold ~1 MB, not ~60 MB; report head:\n{}",
        &report.text[..report.text.len().min(2000)]
    );
    // A job that captures its own executor must not deadlock its own `submit`: the handle is a
    // value (channels and atomics), so copying it into the closure takes no pool lock.
    let d4 = TmpDir::new();
    let selfcap = d4.write(
        "selfcap_test.chz",
        "import Executor from std.concurrency.executor\n\ntest fn queued() {\n    ex := Executor.new(1)\n    \
             fn job() -> int {\n        mine := ex\n        return 1\n    }\n    \
             ex.submit(fn(_): job())\n    ex.shutdown()\n    assert true\n}\n",
    );
    let report = run_tests_capped(&selfcap, CAP);
    assert!(
        report.text.contains("PASS queued"),
        "a job capturing its own executor must not deadlock the submit; report head:\n{}",
        &report.text[..report.text.len().min(2000)]
    );
}

/// W6-10r — a backlog reachable only through a channel held in a box. Before M3.2 the channel's
/// bytes were counted nowhere once `make()`'s frame died (PASS at peak RSS 304 MB against an
/// 8 MB cap). M3.2: the queued strings are heap objects, rooted through the box's state and the
/// channel, so the slot walk counts them. Each send is a fresh ~1 MB string (Go
/// `membacklog.go`: a backlog of distinct values holds each of them).
#[test]
fn over_memory_counts_a_nested_core_backlog() {
    const CAP: usize = 8_000_000;
    let d = TmpDir::new();
    let nested = d.write(
        "nested_test.chz",
        "import Shared from std.concurrency\n\nfn make() -> Shared[Channel[str]] {\n    \
             ch := Channel[str](100000)\n    return Shared(ch)\n}\n\n\
             test fn nested() {\n    s := make()\n    parts: List[str] = []\n    \
             for i in 0..100000 {\n        parts.push(\"0123456789\")\n    }\n    \
             blob := \"\".join(parts)\n    for i in 0..300 {\n        \
             s.get().send(blob + \"{i}\")\n    }\n    assert true\n}\n",
    );
    {
        let report = run_tests_capped(&nested, CAP);
        assert!(
            report.text.contains("OVER-MEMORY nested"),
            "a backlog behind a nested core must trip the cap; \
                 report:\n{}",
            report.text
        );
        assert!(
            !report.text.contains("FAIL nested") && !report.text.contains("ERROR nested"),
            "must be OVER-MEMORY, not FAIL/ERROR; report:\n{}",
            report.text
        );
    }
    // TICKET-246 — the `RwShared` twin: a channel held only inside the box grows through
    // `s.get().send(..)` with no write to the box, so only the walk of the box's value sees it.
    let d = TmpDir::new();
    let src = std::fs::read_to_string(&nested)
        .unwrap()
        .replace("Shared", "RwShared");
    let report = run_tests_capped(&d.write("nested_test.chz", &src), CAP);
    assert!(
        report.text.contains("OVER-MEMORY nested"),
        "import RwShared from std.concurrency\na backlog behind a core nested in a RwShared must trip the cap; report:\n{}",
        report.text
    );
}

/// W6-10 review / M3.2 — both shapes build their payload ONCE and then only re-send it. Before
/// M3.2 each send copied it off the heap (peak RSS 304 MB and 3369 MB against an 8 MB cap), so
/// the cap had to pace a sweep without object churn. M3.2: a send moves one word, so 300 sends
/// of one 1 MB string and 100 sends of one 200k-int list hold one payload, well under the cap
/// (Go `membacklog.go`, M3.2 report: `resent_blob_x300 1.2 MB`, `resent_list_x100 2.8 MB`).
#[test]
fn a_resent_payload_is_one_object_under_the_cap() {
    const CAP: usize = 8_000_000;
    let d = TmpDir::new();
    let d2 = TmpDir::new();
    // ~1 MB string built once, 300 sends = ~300 MB off-heap (peak RSS 304 MB pre-fix).
    let msg = d.write(
        "msg_test.chz",
        "test fn msg() {\n    parts: List[str] = []\n    \
             for i in 0..100000 {\n        parts.push(\"0123456789\")\n    }\n    \
             blob := \"\".join(parts)\n    ch := Channel[str](10000)\n    \
             for i in 0..300 {\n        ch.send(blob)\n    }\n    assert true\n}\n",
    );
    // The sibling shape: a 200k-int list built once, sent 100 times (3369 MB RSS pre-fix).
    let ints = d2.write(
        "ints_test.chz",
        "test fn ints() {\n    big: List[int] = []\n    \
             for i in 0..200000 {\n        big.push(i)\n    }\n    \
             ch := Channel[List[int]](1000)\n    for i in 0..100 {\n        ch.send(big)\n    }\n    \
             assert true\n}\n",
    );
    for (label, f) in [("msg", &msg), ("ints", &ints)] {
        let report = run_tests_capped(f, CAP);
        assert!(
            report.text.contains(&format!("PASS {label}")),
            "a re-sent payload is one object, under the cap ({label}); report:\n{}",
            report.text
        );
    }
}

/// W6-10s — a task's payload arrives as BYTES, not as `Obj`s, so nobody looks at the cap.
///
/// `should_collect()` counts objects, and a `List[int]` of any size rebuilds into a worker heap
/// as ONE `Obj::List`. A heap can therefore be BORN over the cap in ~7 allocations, never reach
/// `next_gc`, never `sweep()` — and `over_cap` is assigned nowhere else. The pair below is the
/// whole proof: **identical memory, and pre-fix the verdict flipped on who ALLOCATED**. `quiet`
/// (`return xs.len()`) PASSED; `noisy`, the same program plus one allocating loop, correctly
/// reported OVER-MEMORY at the same RSS. Both trip today, but NOT for the reason this test was
/// written to prove — since W7-28 it is the PARENT that samples and trips first for both, which
/// is what the `nospawn` control below (no `spawn` at all, same payload, OVER-MEMORY) measures.
/// See the attribution proof further down; do not credit these verdicts to the worker-side
/// mechanisms (`Vm::sample_mem_cap` at the fiber door, the per-worker `Heap::request_collect`
/// that M5 deleted).
///
/// **W7-28 re-base — the worker path can no longer be ATTRIBUTED, and that is a proof, not a
/// gap.** The `nospawn` control below did exactly the job it was written for: the parent-side
/// sampling fix landed (byte-paced `should_collect`, W7-28) and it failed LOUDLY. There is no
/// re-basing that restores the attribution, because the two properties are mutually exclusive
/// by construction:
///
/// - to isolate the worker, the worker heap must be over the cap while the parent's is under it;
/// - a task's payload is the parent's OWN live value (values cross by handle), so for a
///   low-`Obj`-count payload the worker's share is never larger (`push` over-allocates, so the parent's
///   `Vec::capacity()` is up to 2× the worker's exact-sized rebuild);
/// - the only wire path that AMPLIFIES is one that allocates more `Obj`s in the worker than the
///   parent held — the wire string carried no identity id, so N aliases of one interned string
///   become N fresh `Obj::Str`. Measured: 20 K × 100-char const → parent ~160 KB (PASS), worker
///   ~3.4 MB (OVER-MEMORY) at a 1 MB cap. But that amplification IS extra allocations, so
///   `since_gc` alone trips it — verified by deleting `spawn_worker`'s `request_collect` flag:
///   the shape still reported OVER-MEMORY. It proves nothing about the born-big path.
///
/// Consequence, stated plainly rather than papered over: the worker-side mechanisms are
/// **belt-and-braces behind the parent's trip** for the shapes HERE (a worker born over the cap
/// implies the parent that built the payload was over it too, and now samples), and NO test in
/// this pair can isolate them. `nospawn` is kept, with the same payload, asserting the new truth
/// — that is what keeps the assertions above honest about WHY they are green. The one shape
/// where the worker's heap really is over the cap while the parent's is under it needs a copy
/// that amplifies, and values cross by handle (`a_spawned_payload_is_the_producers_and_costs_no_heap`). The eager-`Executor` job door has no in-tree witness at all;
/// its guard is documented at `Vm::spawn_worker` rather than tested.
#[test]
fn over_memory_trips_on_a_worker_payload_with_no_task_allocation() {
    // The payload holds ~1.6 MB (200k inline ints) against a 1 MB cap — built by the PARENT
    // by `push`, which since W7-28 samples the heap and trips first.
    const CAP: usize = 1_000_000;
    // `{name}` is the test-fn name, so the report line is greppable per shape.
    let body = |name: &str| {
        format!(
            "test fn {name}() {{\n    blob: List[int] = []\n    \
                 for i in 0..200000 {{\n        blob.push(i)\n    }}\n    \
                 parallel {{\n        spawn use(blob)\n    }}\n}}\n\n"
        )
    };
    let d = TmpDir::new();
    let d2 = TmpDir::new();
    // The spawned fn allocates NOTHING — this is the shape that used to pass.
    let quiet = d.write(
        "quiet_test.chz",
        &format!(
            "{}fn use(xs: List[int]) -> int {{\n    return xs.len()\n}}\n",
            body("quiet")
        ),
    );
    // Control: same payload, same cap, but the task churns — this tripped even pre-fix, so a
    // regression that breaks the FIX (not the guard) shows up as `quiet` alone going green.
    let noisy = d2.write(
        "noisy_test.chz",
        &format!(
            "{}fn use(xs: List[int]) -> int {{\n    junk: List[int] = []\n    \
                 for i in 0..3000 {{\n        junk = [i]\n    }}\n    return xs.len()\n}}\n",
            body("noisy")
        ),
    );
    // Control: the SAME payload and cap with no `spawn` at all. It used to PASS — the parent was
    // over the cap and never sampled — which is what made the two assertions above attributable
    // to the worker path. W7-28 put the sample on every heap, so it now trips, and the
    // attribution is gone for good (see the proof in the doc comment). Kept, and flipped to the
    // new truth: it is the regression guard for parent-side sampling of a `range`-driven `push`
    // loop, and the standing record that `quiet`/`noisy` above are green for a parent reason.
    let d3 = TmpDir::new();
    // `while`, NOT `for i in range(200000)`: `range()` materialises its own 1.6 MB `List[int]`
    // before a single push, so the range version was over the 1 MB cap no matter what the loop
    // body did (verified: with an empty body it still printed OVER-MEMORY). The
    // assertion has to be about the `push` growth its message names.
    let nospawn = d3.write(
        "nospawn_test.chz",
        "test fn nospawn() {\n    blob: List[int] = []\n    i := 0\n    \
             while i < 200000 {\n        blob.push(i)\n        i = i + 1\n    }\n    \
             assert blob.len() == 200000\n}\n",
    );
    for (label, f) in [("quiet", &quiet), ("noisy", &noisy)] {
        let report = run_tests_capped(f, CAP);
        assert!(
            report.text.contains(&format!("OVER-MEMORY {label}")),
            "a worker heap born over the cap must be SAMPLED even though the task allocates \
                 nothing ({label}); report:\n{}",
            report.text
        );
    }
    let report = run_tests_capped(&nospawn, CAP);
    assert!(
        report.text.contains("OVER-MEMORY nospawn"),
        "a parent heap grown over the cap by `push` alone must sample and trip (W7-28); \
             report:\n{}",
        report.text
    );
    // …and the same shape under a generous cap must still PASS, so the line above is a
    // measurement and not "a `push` loop trips".
    let generous = run_tests_capped(&nospawn, 4_000_000_000);
    assert!(
        generous.text.contains("PASS nospawn"),
        "the same payload under a generous cap must still PASS; report:\n{}",
        generous.text
    );
}

/// W6-10s residual (a) — a task whose ENTIRE body is one native call (`spawn xs.len()`) is
/// sampled: `Vm::start_task` samples the cap before dispatch (`Vm::sample_mem_cap`).
///
/// A spawn hands the task the producer's own list, so the task holds no copy and both bodies
/// (the native one and the bytecode control) stay under the cap. Go: a slice
/// passed to a goroutine copies no element. The generous-cap run pins that the program itself is
/// fine.
#[test]
fn a_spawned_payload_is_the_producers_and_costs_no_heap() {
    const CAP: usize = 1_000_000;
    let src = |name: &str, body: &str| {
        format!(
            "fn use(ys: List[str]) -> int {{\n    return ys.len()\n}}\n\n\
                 fn build() -> List[str] {{\n    xs: List[str] = []\n    i := 0\n    \
                 while i < 8000 {{\n        xs.push(\"{}\")\n        i = i + 1\n    }}\n    return xs\n}}\n\n\
                 fn inner() {{\n    xs := build()\n    parallel {{\n        spawn {body}\n    }}\n}}\n\n\
                 test fn {name}() {{\n    parallel {{\n        spawn inner()\n    }}\n}}\n",
            "a".repeat(100)
        )
    };
    let d = TmpDir::new();
    let d2 = TmpDir::new();
    let nat = d.write("nat_test.chz", &src("nat", "xs.len()"));
    let bc = d2.write("bc_test.chz", &src("bc", "use(xs)"));
    for (label, f) in [("nat", &nat), ("bc", &bc)] {
        let report = run_tests_capped(f, CAP);
        assert!(
            report.text.contains(&format!("PASS {label}")),
            "a task holds the producer's list, no copy ({label}); report:\n{}",
            report.text
        );
    }
    let generous = run_tests_capped(&nat, 4_000_000_000);
    assert!(
        generous.text.contains("PASS nat"),
        "the same program under a generous cap must PASS; report:\n{}",
        generous.text
    );
}

/// W7-28 — the cap must count BYTES, not events. `over_cap` is assigned only in `sweep()`, and
/// `sweep()` only runs when `should_collect()` fires, so any growth that moves no trigger rides
/// past the cap unbounded. Every proxy trigger has such a shape, and each row below is one:
///
/// | shape | why the old triggers missed it | measured at `--max-heap=8000000` |
/// |---|---|---|
/// | `xs.push(i)` ×2 M / 20 M / 80 M | appends into an existing `Vec`: no `Obj`, no wire | PASS at 22.7 / 160 / **617.8 MB (77× the cap)** |
/// | `m[i] = i` ×2 M, `s.insert(i)` ×2 M | same, `Map`/`Set` backing | PASS at 199.5 / 185.5 MB |
/// | `big.extend(chunk)` ×150 | **unbounded bytes in ONE instruction** — kills an instruction tick | PASS at ~240 MB in ~1200 instructions |
/// | `s = s + s` ×22 | 41 MB in 22 allocations — under the 256-object threshold | PASS at 127.7 MB |
/// | `"x".repeat(20000000)` | 20 MB in ONE allocation | PASS |
///
/// The accounting was always right (`obj_bytes_shallow` charges `Vec::capacity()`); nobody ever
/// looked. The fix charges bytes at the three funnels every byte must pass through — `alloc`,
/// `write` and `charge_bytes` — so the shape of the growth stops mattering.
///
/// `while`, not `for i in range(...)`: `range()` materialises its own `List[int]`, which would
/// trip the cap by itself and confound what this proves.
#[test]
fn over_memory_trips_on_inline_scalar_growth() {
    // Sized for a 1 MB cap rather than the 8 MB the repros used: the generous-cap controls have
    // to run to completion on the DEBUG VM, so the suite pays for every iteration.
    const CAP: usize = 1_000_000;
    // 500 K inline ints = ~4 MB of `Vec<Value>` backing; the map's 100 K entries are ~2.4 MB —
    // several times the cap either way, while the byte counter samples every 64 KB of growth.
    let list = "test fn listgrow() {\n    xs: List[int] = []\n    i := 0\n    \
                    while i < 500000 {\n        xs.push(i)\n        i = i + 1\n    }\n    \
                    assert xs.len() == 500000\n}\n";
    let map = "test fn mapgrow() {\n    m: Map[int, int] = {}\n    i := 0\n    \
                   while i < 100000 {\n        m[i] = i\n        i = i + 1\n    }\n    \
                   assert m.len() == 100000\n}\n";
    // THE bulk shape: one `extend` moves 50 K values into an existing `Vec`, so 60 iterations is
    // ~3 M ints (~24 MB) in a few hundred instructions. No event-counting trigger can bound it.
    let ext = "test fn extgrow() {\n    chunk: List[int] = []\n    i := 0\n    \
                   while i < 50000 {\n        chunk.push(i)\n        i = i + 1\n    }\n    \
                   big: List[int] = []\n    j := 0\n    \
                   while j < 60 {\n        big.extend(chunk)\n        j = j + 1\n    }\n    \
                   assert big.len() == 3000000\n}\n";
    // Few-allocation shapes: 21 doublings = ~10 MB of live `str` in 21 `Obj`s, and a single
    // `repeat` call that is 4 MB in ONE. Both are far under the 256-object GC threshold.
    let dbl = "test fn dblgrow() {\n    s := \"0123456789\"\n    i := 0\n    \
                   while i < 21 {\n        s = s + s\n        i = i + 1\n    }\n    \
                   assert s.len() > 0\n}\n";
    let rep = "test fn repgrow() {\n    blob := \"x\".repeat(4000000)\n    \
                   assert blob.len() == 4000000\n}\n";
    let d = TmpDir::new();
    let d2 = TmpDir::new();
    let d4 = TmpDir::new();
    let d5 = TmpDir::new();
    let d6 = TmpDir::new();
    let listf = d.write("listgrow_test.chz", list);
    let mapf = d2.write("mapgrow_test.chz", map);
    let extf = d4.write("extgrow_test.chz", ext);
    let dblf = d5.write("dblgrow_test.chz", dbl);
    let repf = d6.write("repgrow_test.chz", rep);
    for (label, f) in [
        ("listgrow", &listf),
        ("mapgrow", &mapf),
        ("extgrow", &extf),
        ("dblgrow", &dblf),
        ("repgrow", &repf),
    ] {
        {
            let report = run_tests_capped(f, CAP);
            assert!(
                report.text.contains(&format!("OVER-MEMORY {label}")),
                "inline-scalar container growth must PACE a sweep so the cap is sampled \
                     ({label}); report:\n{}",
                report.text
            );
            assert!(
                !report.text.contains(&format!("FAIL {label}"))
                    && !report.text.contains(&format!("ERROR {label}")),
                "must be OVER-MEMORY, not FAIL/ERROR ({label}); \
                     report:\n{}",
                report.text
            );
        }
        // The negative direction: the same program under a generous cap must still PASS — the
        // trip is a MEASUREMENT, not "a loop that pushes is over the cap".
        let generous = run_tests_capped(f, 4_000_000_000);
        assert!(
            generous.text.contains(&format!("PASS {label}")),
            "the same program under a generous cap must still PASS ({label}); report:\n{}",
            generous.text
        );
    }
}

/// W6-10 review — the NEGATIVE direction, which matters just as much: a program comfortably
/// UNDER the cap must still PASS while holding a shared core. A core's payload is ONE `Arc`
/// allocation: bytes are charged once per CORE per heap, so 50 receives of the same handle never
/// charge that payload 50 times (a spurious OVER-MEMORY whose false-positive rate grows with
/// fan-out).
#[test]
fn under_cap_still_passes_with_many_handles_to_one_core() {
    let d = TmpDir::new();
    // ~1 MB parked off-heap, 50 live reconstructed handles to that ONE core, 8 MB cap.
    let f = d.write(
            "alias_test.chz",
            "import Shared from std.concurrency\n\ntest fn alias() {\n    xs: List[int] = []\n    \
             for i in 0..20000 {\n        xs.push(i)\n    }\n    s := Shared(xs)\n    \
             ch := Channel[Shared[List[int]]](100)\n    for i in 0..50 {\n        ch.send(s)\n    }\n    \
             hs: List[Shared[List[int]]] = []\n    for i in 0..50 {\n        h := ch.recv() else: panic(\"ch closed\")\n        hs.push(h)\n    }\n    \
             junk: List[int] = []\n    for i in 0..5000 {\n        junk = [i]\n    }\n    \
             assert hs.len() == 50\n}\n",
        );
    {
        let report = run_tests_capped(&f, 8_000_000);
        assert!(
            report.text.contains("PASS alias"),
            "50 handles to one core must not multiply its payload; \
                 report:\n{}",
            report.text
        );
    }
}

// ---- `--timeout` wall-clock cap (M:N-engine-only; tests run parallel=true) ----
// Robust to CI timing: a CLEARLY-infinite loop under a SHORT timeout, or a CLEARLY-fast test
// under a GENEROUS timeout — never near-boundary.

#[test]
fn timed_out_bucket_for_infinite_loop() {
    // THE regression test for the prior hang bug: a top-level `while true {}` runs OUTSIDE the
    // fiber scheduler (`invoke_test → run_proto → run_until`), so the reds checkpoint never gates
    // it — only the loop back-edge does. Under a 50ms cap it MUST terminate and bucket TimedOut.
    let d = TmpDir::new();
    let f = d.write("spin_test.chz", "test fn spin() {\n    while true {}\n}\n");
    let report = run_tests_timed(&f, 0, 50);
    assert!(
        !report.passed,
        "an infinite loop must fail the run; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("TIMED-OUT spin"),
        "infinite loop must render TIMED-OUT; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("timed out"),
        "summary must count the bucket; report:\n{}",
        report.text
    );
}

#[test]
fn timeout_control_passes_under_generous_timeout() {
    // A trivially-fast test under a 60s cap passes normally — the throttled back-edge check never
    // false-trips a fast test.
    let d = TmpDir::new();
    let f = d.write(
        "fast_test.chz",
        "test fn quick() {\n    assert 1 + 1 == 2\n}\n",
    );
    let report = run_tests_timed(&f, 0, 60_000);
    assert!(report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("PASS quick"),
        "report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("timed out"),
        "a fast test must not surface the timeout clause; report:\n{}",
        report.text
    );
}

#[test]
fn recover_does_not_catch_timeout() {
    // The wall-clock abort unwinds PAST `recover`: `r := recover: <infinite loop>` cannot swallow
    // it, so control never reaches the trailing `assert false` and the test lands TimedOut.
    let d = TmpDir::new();
    let f = d.write(
        "rectimeout_test.chz",
        "test fn t() {\n    r: ! = recover {\n        while true {}\n    }\n    assert false\n}\n",
    );
    let report = run_tests_timed(&f, 0, 50);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("TIMED-OUT t"),
        "recover: must NOT catch a timeout abort; report:\n{}",
        report.text
    );
}

#[test]
fn recover_inside_defer_does_not_catch_timeout() {
    // W7-3 boundary: the cancel-bypass carve-out is (a)-ONLY. A `recover` installed inside a
    // `defer` body now catches a CANCEL-time fault, but a `--timeout` wall-clock abort is still
    // recover-proof there too — `is_timed_out` is not gated on `in_defer()`.
    //
    // The TimedOut BUCKET alone does not discriminate: the outer `--timeout` fires in the test
    // body (`!in_defer()`), takes the unconditional bypass, and the funnel re-stamps
    // `.timed_out()` onto whatever error emerges (exec.rs), so the bucket is TimedOut either way.
    // The load-bearing assertion is therefore the SWALLOWED marker: it can only appear if the
    // in-defer `recover` caught the abort and execution continued past it.
    let d = TmpDir::new();
    let f = d.write(
            "recdefertimeout_test.chz",
            "test fn t() {\n    defer {\n        r: ! = recover {\n            while true {}\n        }\n        assert false, \"SWALLOWED-{r}\"\n    }\n    while true {}\n}\n",
        );
    let report = run_tests_timed(&f, 0, 50);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        !report.text.contains("SWALLOWED"),
        "a recover: INSIDE a defer CAUGHT the timeout abort — execution continued past it; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("TIMED-OUT t"),
        "a recover: INSIDE a defer must NOT catch a timeout abort; report:\n{}",
        report.text
    );
}

#[test]
fn timed_out_across_spawn() {
    // A hang inside a `spawn`ed task must bucket TimedOut on the M:N engine: the worker runs on its
    // own VM, so the absolute deadline must be threaded onto it, and its loop's back-edge trips the
    // cap. The `is_timed_out` marker crosses the worker→parent fault boundary.
    let d = TmpDir::new();
    let f = d.write(
            "spawnspin_test.chz",
            "fn spin() -> int {\n    while true {}\n    return 0\n}\ntest fn t() {\n    parallel {\n        spawn spin()\n    }\n}\n",
        );
    let report = run_tests_timed(&f, 0, 50);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("TIMED-OUT t"),
        "a spawned task's hang must bucket TIMED-OUT; report:\n{}",
        report.text
    );
    // The worker must inherit the parent's `timeout_ms`, not the `Vm::new` default 0 — the abort
    // message reads the raw cap, so a spawned-task timeout must render the real "(50ms)", not "(0ms)".
    assert!(
        report.text.contains("(50ms)") && !report.text.contains("(0ms)"),
        "spawned-task timeout message must show the real cap, not 0ms; report:\n{}",
        report.text
    );
}

#[test]
fn a_job_fault_does_not_end_a_test_so_its_spinning_sibling_times_out() {
    // TICKET-289 — job 0's fault is its Task's outcome: it cancels no sibling and cuts no `recover`.
    // Job 1's spin keeps `ex.shutdown()` waiting, so the wall-clock cap ends the test, and the
    // job fault never reaches the report. (TICKET-208 had the fault end the run at once.)
    let d = TmpDir::new();
    let f = d.write(
            "exhalt_test.chz",
            "import Executor from std.concurrency.executor\nfn boom() {\n    panic(\"ordinary\")\n}\nfn spin() {\n    while true {}\n}\ntest fn t() {\n    ex := Executor.new(1)\n    _ := ex.submit(fn(_): boom())\n    _ := ex.submit(fn(_): spin())\n    r := recover: ex.shutdown()\n    assert false, \"SWALLOWED\"\n}\n",
        );
    let report = run_tests_timed(&f, 0, 50);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        !report.text.contains("SWALLOWED"),
        "a recover: caught the timeout; report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("ordinary"),
        "a job fault stays in its Task; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("TIMED-OUT t"),
        "the cap ends the test; report:\n{}",
        report.text
    );
}

#[test]
fn timeout_reaches_a_job_blocked_on_a_channel_and_on_wait() {
    // Eager execution makes a blocking `Executor` job WAIT for a value instead of declaring a
    // deadlock, which is correct (its submitter is still running and may send) but means a job
    // waiting on a value that never comes hangs by design — decision D's accepted hang. That is
    // only tolerable because `--timeout` can still reach it. It can only reach it because the
    // eager blocking paths check the deadline THEMSELVES: a blocked job never reaches
    // `jump_checked`'s loop back-edge, where every other path observes it.
    //
    // Both blocking shapes are covered because they use different mechanisms — `recv` waits on the
    // one channel's condvar, while `wait` has N arms and no single condvar to wait on, so it
    // bounded-polls. The `wait` arm is the one that would silently spin forever if the shared
    // halt check were dropped from it.
    //
    // The SPINNING sibling job is load-bearing since W7-12: with the blocked job alone, the
    // deadlock verdict fires and the job faults instead of hanging, so the fixture would stop
    // testing the deadline at all. A second, never-parked job stays awake, so the run's awake count
    // never reaches 0 (plan 2026-11-17: a partial deadlock hangs, as in Go), which restores the
    // accepted hang this test exists for.
    //
    // Honest limit, verified by mutation (stub out the deadline read in `Vm::block_halts` and
    // this still passes): what it now pins is the END-TO-END guarantee — a test whose `shutdown()`
    // is blocked still reaches a verdict, and control never falls through — not the eager path's
    // OWN deadline read in isolation. The spinner hard-halts on the deadline at its back-edge,
    // which trips the executor's cancel flag, and the blocked job can exit through THAT arm of the
    // same check. Isolating the eager read again needs a one-worker pool so the sibling never runs
    // at all, and `chezzi test` has no `--threads` (the worker count is a process-wide `OnceLock`,
    // so it cannot be resized in-process either) — see gaps.md `W7-12r`.
    for (name, body) in [
        (
            "blockrecv_test.chz",
            "import Executor from std.concurrency.executor\nch: Channel[int] = Channel[int](1)\nfn w() {\n    print(ch.recv())\n}\nfn spin() {\n    while true {}\n}\ntest fn t() {\n    ex := Executor.new(2)\n    ex.submit(fn(_): w())\n    ex.submit(fn(_): spin())\n    ex.shutdown()\n    assert false, \"SWALLOWED\"\n}\n",
        ),
        (
            "blockwait_test.chz",
            "import Executor from std.concurrency.executor\na: Channel[int] = Channel[int](1)\nb: Channel[int] = Channel[int](1)\nfn w() {\n    wait {\n        v := a.recv(): print(v)\n        v := b.recv(): print(v)\n    }\n}\nfn spin() {\n    while true {}\n}\ntest fn t() {\n    ex := Executor.new(2)\n    ex.submit(fn(_): w())\n    ex.submit(fn(_): spin())\n    ex.shutdown()\n    assert false, \"SWALLOWED\"\n}\n",
        ),
    ] {
        let d = TmpDir::new();
        let f = d.write(name, body);
        let report = run_tests_timed(&f, 0, 300);
        assert!(!report.passed, "{name} report:\n{}", report.text);
        assert!(
            report.text.contains("TIMED-OUT t"),
            "import Executor from std.concurrency.executor\n{name}: --timeout must reach a job blocked in an eager Executor; report:\n{}",
            report.text
        );
        assert!(
            !report.text.contains("SWALLOWED"),
            "{name}: control must never fall through the blocked shutdown; report:\n{}",
            report.text
        );
        assert!(
            !report.text.contains("deadlock"),
            "{name}: the deadlock verdict must stay silent while a sibling job is still \
                 runnable — this shape is the accepted hang the deadline exists to reach; \
                 report:\n{}",
            report.text
        );
    }
}

/// The **netpoller** park — a nursery `l.accept()` with no op timeout — is covered separately, by
/// the `timeout_aborts_a_netpoller_*` fences below (`gaps.md` **W7-18**, fixed). It cannot live
/// here: a regression there HANGS rather than fails, so those fixtures need a watchdog thread,
/// which this test deliberately does not have.
#[test]
fn timeout_aborts_a_sleeping_test_everywhere() {
    // W7-16 — `--timeout` is documented as a HARD abort, and it reached NO timer wait anywhere.
    // Measured pre-fix with `--timeout=200` against three tests that each sleep 3 s: all three
    // reported **PASS** after running the full 3 s (only a busy `while` loop bucketed TIMED-OUT).
    // A guard that silently does not guard is worse than no guard.
    //
    // The fixtures are DIFFERENT mechanisms, which is why one is not enough: the top-level sleep
    // blocks the test's own thread inline, the nursery sleep rides the M:N timer offload (its own
    // re-arm loop), and the executor sleep runs on an eager job with no scheduler under it.
    // `shutdown()` is graceful ON PURPOSE — `cancel()` would end the job by CANCEL and stop
    // testing the deadline at all.
    //
    // W7-17 — the last two fixtures are the PARK mechanism, the one W7-16 left open and this test
    // was once named `..._on_every_block_in_place_path` to fence by omission: a `timer(ms)` wait
    // inside a `parallel` nursery does not block in place, it snapshot-parks (`chan_recv_step`'s
    // M:N timer branch, and `op_wait_poll`'s timer arm), so it reaches neither `block_halts`
    // nor a loop back-edge. Measured pre-fix: 3004 ms under `--timeout=300` for BOTH, with the
    // post-wait `assert false` running. **No runnable sibling in either fixture** — a spinning
    // sibling's own back-edge trips the deadline at 303 ms and hides the bug entirely, which is
    // exactly how it survived W7-16's test pass.
    //
    // The deadline is the only mid-sleep halt available to a party with no runnable sibling, which
    // is what these two fixtures are: `run_tests_timed` is the regression fence for it.
    for (name, body) in [
        (
            "toplevelsleep_test.chz",
            "import std.time\ntest fn t() {\n    time.sleep_ms(3000)\n    assert false, \"SWALLOWED\"\n}\n",
        ),
        (
            "nurserysleep_test.chz",
            "import std.time\nfn nap() {\n    time.sleep_ms(3000)\n}\ntest fn t() {\n    parallel {\n        spawn nap()\n    }\n    assert false, \"SWALLOWED\"\n}\n",
        ),
        (
            "execsleep_test.chz",
            "import std.time\nimport Executor from std.concurrency.executor\nfn nap() {\n    time.sleep_ms(3000)\n}\ntest fn t() {\n    ex := Executor.new(1)\n    ex.submit(fn(_): nap())\n    ex.shutdown()\n    assert false, \"SWALLOWED\"\n}\n",
        ),
        (
            "exectimer_test.chz",
            "import std.time\nimport Executor from std.concurrency.executor\nfn nap() {\n    tm := time.timer(3000)\n    _ := tm.recv()\n}\ntest fn t() {\n    ex := Executor.new(1)\n    ex.submit(fn(_): nap())\n    ex.shutdown()\n    assert false, \"SWALLOWED\"\n}\n",
        ),
        // W7-17 — the single-`recv` park (`chan_recv_step`'s M:N timer branch).
        (
            "nurserytimer_test.chz",
            "import std.time\nfn nap() {\n    tm := time.timer(3000)\n    _ := tm.recv()\n}\ntest fn t() {\n    parallel {\n        spawn nap()\n    }\n    assert false, \"SWALLOWED\"\n}\n",
        ),
        // W7-17 — the `wait` timer-ARM park (`op_wait_poll`), a second `submit_at` site with its
        // own arm-once CAS. The sibling arm's channel is never sent to, so only the timer is live.
        (
            "nurserywaittimer_test.chz",
            "import std.time\nch: Channel[int] = Channel[int](1)\nfn nap() {\n    wait {\n        v := ch.recv(): print(v)\n        _ := time.timer(3000).recv(): print(\"tick\")\n    }\n}\ntest fn t() {\n    parallel {\n        spawn nap()\n    }\n    assert false, \"SWALLOWED\"\n}\n",
        ),
    ] {
        {
            let d = TmpDir::new();
            let f = d.write(name, body);
            let t0 = std::time::Instant::now();
            let report = run_tests_timed(&f, 0, 300);
            let elapsed = t0.elapsed();
            assert!(!report.passed, "{name}:\n{}", report.text);
            assert!(
                report.text.contains("TIMED-OUT t"),
                "{name}: --timeout must abort a SLEEPING test, not wait out \
                     its deadline; report:\n{}",
                report.text
            );
            assert!(
                !report.text.contains("SWALLOWED"),
                "{name}: control must never fall through the aborted sleep; \
                     report:\n{}",
                report.text
            );
            assert!(
                !report.text.contains("deadlock"),
                "{name}: a sleeper must never be judged a deadlock — its \
                     wait always ends, so it is deliberately unregistered as a blocked party; \
                     report:\n{}",
                report.text
            );
            assert!(
                elapsed < std::time::Duration::from_millis(1500),
                "{name}: the 300ms cap took {elapsed:?} (pre-fix: the full \
                     3s sleep, reported PASS)"
            );
        }
    }
}

/// W7-17 — the aborted task must also CLEAN UP, not merely stop promptly. This is W7-16's own
/// lesson (its fix shipped green while silently skipping every `defer`, because "did it stop
/// promptly" is satisfied just as well by a task that skipped its cleanup); the wake-and-re-check
/// mechanism preserves it because the fiber faults from INSIDE the VM and unwinds normally, where
/// the run's deadlock verdict ends a task without draining its `defer`s.
///
/// `show_output` because a timed-out test's buffered stdout is hidden by default like any other
/// test's — the `defer` output is there, it just needs the flag (verified: the same fixture also
/// writes a marker file from its `defer` under the plain CLI).
#[test]
fn a_timer_parked_task_aborted_by_the_deadline_still_runs_its_defers() {
    let d = TmpDir::new();
    let f = d.write(
            "deferpark_test.chz",
            "import std.time\nfn nap() {\n    defer print(\"cleanup ran\")\n    tm := time.timer(3000)\n    _ := tm.recv()\n}\ntest fn t() {\n    parallel {\n        spawn nap()\n    }\n    assert false, \"SWALLOWED\"\n}\n",
        );
    {
        let report = run_tests_opts(
            &f,
            opts_with(|o| {
                o.timeout_ms = 300;
                o.show_output = true;
            }),
        );
        assert!(
            report.text.contains("TIMED-OUT t"),
            "report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("cleanup ran"),
            "a task the deadline aborted mid-park must still unwind its \
                 `defer`s — stopping promptly is not the same as cleaning up; report:\n{}",
            report.text
        );
    }
}

/// W7-17 review fix — the `--timeout` checkpoint the fix added to `chan_recv_step`/`op_wait_poll`
/// must NOT preempt a channel op that completes without blocking. Its first cut sat at the top of
/// both fns, ungated, and silently truncated a cleanup body at a `recv` whose value was **already
/// queued** (the `DEFER-RECV` line below simply vanished) — the same "stopped promptly ≠ cleaned up"
/// failure W7-16 was caught on, re-introduced by its own fix. It is now suppressed by the same
/// `in_defer()` term `halt_requested` uses, and the checkpoint that matters sits at the PARK.
///
/// Mutation-verified: hoisting `deadline_halt` back above the pop turns this red.
#[test]
fn the_deadline_does_not_truncate_a_defer_whose_recv_can_complete() {
    let d = TmpDir::new();
    let f = d.write(
            "deferrecv_test.chz",
            "import std.time\nch: Channel[int] = Channel[int](4)\ntest fn t() {\n    defer {\n        print(\"DEFER-ENTERED\")\n        v := ch.recv()\n        print(\"DEFER-RECV {v}\")\n    }\n    ch.send(7)\n    time.sleep_ms(3000)\n}\n",
        );
    {
        let report = run_tests_opts(
            &f,
            opts_with(|o| {
                o.timeout_ms = 300;
                o.show_output = true;
            }),
        );
        assert!(
            report.text.contains("TIMED-OUT t"),
            "report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("DEFER-RECV 7"),
            "the `--timeout` abort must not preempt a cleanup `recv` whose \
                 value is already queued — it does not block, so there is nothing for a hard halt to \
                 rescue; report:\n{}",
            report.text
        );
    }
}

/// A test that spends its life inside a `Kind::Blocking` native cannot be aborted — the call is
/// offloaded to the dirty pool and has no checkpoint until it returns — so the deadline never
/// fires and the invoke returns `Ok`. Pre-fix it was reported **PASS** after blowing a 300ms cap
/// by ~3×; the post-hoc check must bucket it `TimedOut` instead, with a message that names the
/// could-not-abort reason so it is distinguishable from a real abort.
#[test]
fn a_test_that_overran_inside_an_uninterruptible_blocking_native_reports_timed_out() {
    let d = TmpDir::new();
    let f = d.write(
        "blockingoverrun_test.chz",
        &format!("import std.io\nimport std.process\ntest fn t() {{\n    host_call(\"1\")\n}}\n{HOST_CALL}"),
    );
    {
        let report = run_tests_timed(&f, 0, 300);
        assert!(
            report.text.contains("TIMED-OUT t"),
            "a test that overran its --timeout must not report PASS just \
                 because the blocking native could not be interrupted; report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("could not be aborted"),
            "the post-hoc bucket must read differently from the abort \
                 path; report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("1 timed out") && !report.passed,
            "summary/exit must treat it exactly like an aborted timeout; \
                 report:\n{}",
            report.text
        );
    }
}

/// Fences for the post-hoc check: it must fire ONLY on an over-cap pass. A quick test under the
/// same cap still PASSes; the same over-cap test with NO `--timeout` is untouched; and a test that
/// fails an assert AND overruns keeps its FAIL bucket (the assertion says more than "also slow").
#[test]
fn the_post_hoc_timeout_check_only_upgrades_an_over_cap_pass() {
    let d = TmpDir::new();

    let quick = d.write(
        "quick_test.chz",
        "test fn q() {\n    assert 1 + 1 == 2\n}\n",
    );
    let r = run_tests_timed(&quick, 0, 300);
    assert!(r.passed && r.text.contains("PASS q"), "report:\n{}", r.text);

    let slow = d.write(
        "slowuncapped_test.chz",
        &format!("import std.io\nimport std.process\ntest fn t() {{\n    host_call(\"1\")\n}}\n{HOST_CALL}"),
    );
    let r = run_tests_timed(&slow, 0, 0);
    assert!(
        r.passed && r.text.contains("PASS t"),
        "no --timeout must be unaffected; report:\n{}",
        r.text
    );

    let slow_fail = d.write(
            "slowfail_test.chz",
            &format!("import std.io\nimport std.process\ntest fn t() {{\n    host_call(\"1\")\n    assert false, \"boom\"\n}}\n{HOST_CALL}"),
        );
    let r = run_tests_timed(&slow_fail, 0, 300);
    assert!(
        r.text.contains("FAIL t") && r.text.contains("boom"),
        "a failing assert keeps its own bucket even when the test also overran; report:\n{}",
        r.text
    );
}

/// W7-17 companion — the OTHER direction of the same clamp: with the cap unexpired,
/// `min(own deadline, run deadline)` must resolve to the timer's OWN deadline and the job must
/// still deliver `true` there. A clamp that armed for the run deadline unconditionally, or that
/// dropped the delivery, fails here.
///
/// **Scope, honestly:** these fixtures never execute the early-wake arm — `fire_at` is always the
/// timer's own deadline, by construction. They fence the unclamped path, not the clamp's own gap
/// handling; that gap is a sub-millisecond submit-to-park window (`deadline_gap_wake`'s doc) with
/// no deterministic trigger, so it is argued and documented rather than timing-tested.
#[test]
fn a_live_timer_still_delivers_under_a_generous_timeout() {
    for (name, body) in [
        // The single-`recv` park: the timer's own deadline is what wakes it.
        (
            "livetimer_test.chz",
            "import std.time\nfn nap() {\n    tm := time.timer(120)\n    assert tm.recv() == ?()\n}\ntest fn t() {\n    parallel {\n        spawn nap()\n    }\n}\n",
        ),
        // The `wait` timer-arm park with NO competing value: the timer arm is taken.
        (
            "livewaittimer_test.chz",
            "import std.time\nch: Channel[int] = Channel[int](1)\nfn nap() {\n    wait {\n        v := ch.recv() { assert false, \"NOVALUE\" }\n        _ := time.timer(120).recv() {}\n    }\n}\ntest fn t() {\n    parallel {\n        spawn nap()\n    }\n}\n",
        ),
        // W7-14's shape: a sibling value at 30ms must still beat the 3s timer arm.
        (
            "valuebeatstimer_test.chz",
            "import std.time\nch: Channel[int] = Channel[int](1)\nfn nap() {\n    wait {\n        v := ch.recv() { assert v == ?9 }\n        _ := time.timer(3000).recv() { assert false, \"TIMERWON\" }\n    }\n}\nfn feed() {\n    time.sleep_ms(30)\n    ch.send(9)\n}\ntest fn t() {\n    parallel {\n        spawn nap()\n        spawn feed()\n    }\n}\n",
        ),
    ] {
        let d = TmpDir::new();
        let f = d.write(name, body);
        let report = run_tests_timed(&f, 0, 5000);
        assert!(
            report.passed,
            "{name}: a live timer must be unaffected by an unexpired `--timeout`; report:\n{}",
            report.text
        );
    }
}

/// W7-18 — run a `--timeout`ed suite under a WATCHDOG and return `(text, passed)`.
///
/// Every other fence in this module calls `run_tests_*` inline, which is fine when a regression
/// FAILS. A netpoller-park regression does not fail, it HANGS (measured pre-fix: no verdict at
/// all, killed by an external `timeout 10` at 10001 ms) — inline, that wedges `cargo test`
/// itself. Same shape as `golden_tests::run_net_timeout_watchdog`, one layer up: that helper
/// drives `run_file_with`, which has no `--timeout` at all.
fn run_tests_timed_watchdog(tag: &str, path: &std::path::Path, timeout_ms: u64) -> (String, bool) {
    let owned = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        // `show_output` so a fixture's `defer` prints land in `text` (the W7-17 defer fences do
        // the same); the abort itself is `timeout_ms`.
        let opts = opts_with(|o| {
            o.timeout_ms = timeout_ms;
            o.show_output = true;
        });
        let r = run_tests_opts(&owned, opts);
        let _ = tx.send((r.text, r.passed));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(10)) {
        Ok(v) => v,
        Err(_) => panic!(
            "{tag}: hung — W7-18 regressed. `--timeout` did not reach the netpoller-parked \
                 fiber, so the run never ends (it does not merely report the wrong verdict)."
        ),
    }
}

/// W7-18 — **the gap itself**: `--timeout` must reach a fiber parked on the NETPOLLER.
///
/// A `parallel` nursery `spawn`s an `accept()` with no `timeout_ms` on a listener nothing ever
/// connects to. Pre-fix `PollPark.deadline` carried only the socket op's own D6c budget, so
/// `None` was invisible to both `next_timeout` and `fire_due_socket_timeouts` and the run's wall
/// clock had no path to the park at all: measured **10001 ms, no verdict, no output**. Go is the
/// ancestor and aborts — `go test -timeout 300ms` against a goroutine on `net.Listener.Accept()`
/// panics `test timed out after 300ms` and never runs the following `t.Fatal`.
///
/// Two fixtures: a wait to read (`accept`) and a wait to write (`connect`). The connect fixture is
/// deliberately straight-line — no back-edge, no later blocking op — because that is what makes
/// merely CLEARING the flag at the resume insufficient: the fiber would finish normally, the
/// nursery would join, and `assert false` would report `FAIL … SWALLOWED`, W7-17's original
/// symptom re-created by the fix meant to close it. `192.0.2.1` is TEST-NET-1 (RFC 5737): the SYN
/// gets no reply, so the non-blocking connect stays `EINPROGRESS` forever — the same address
/// `golden_tests::net_connect_parks_and_is_drained_on_fault` relies on.
///
/// Port `0` throughout — the fixed port in the original gap repro is a flake waiting to happen.
#[test]
fn timeout_aborts_a_netpoller_parked_test() {
    for (name, body) in [
        (
            "netaccept_test.chz",
            "import std.net\n\
                 fn serve(server: net.Listener) {\n    \
                     _ := server.accept()\n}\n\
                 test fn t() {\n    \
                     match net.listen(\"127.0.0.1:0\") {\n        \
                         ?server {\n            \
                             parallel {\n                \
                                 spawn serve(server)\n            }\n        }\n        \
                         !e: print(\"NOLISTEN\")\n    }\n    \
                     assert false, \"SWALLOWED\"\n}\n",
        ),
        (
            "netconnect_test.chz",
            "import std.net\n\
                 fn dial() {\n    \
                     match net.connect(\"192.0.2.1:9\") {\n        \
                         ?s: print(\"CONNECTED\")\n        \
                         !e: print(\"REFUSED\")\n    }\n}\n\
                 test fn t() {\n    \
                     parallel {\n        \
                         spawn dial()\n    }\n    \
                     assert false, \"SWALLOWED\"\n}\n",
        ),
    ] {
        let d = TmpDir::new();
        let f = d.write(name, body);
        let started = std::time::Instant::now();
        let (text, passed) = run_tests_timed_watchdog(name, &f, 300);
        let elapsed = started.elapsed();
        assert!(!passed, "{name} report:\n{text}");
        assert!(
            text.contains("TIMED-OUT t"),
            "{name}: --timeout must reach a netpoller-parked fiber; report:\n{text}"
        );
        assert!(
            !text.contains("SWALLOWED"),
            "{name}: the park must ABORT the test, not fall through it; report:\n{text}"
        );
        assert!(
            !text.contains("deadlock"),
            "{name}: a socket park is `inflight` and must never fire the deadlock verdict — the \
                 OS could still wake it; report:\n{text}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(1500),
            "{name}: aborted at the deadline, not after it ({elapsed:?}); report:\n{text}"
        );
    }
}

/// W7-18 — **stopped promptly is not the same as cleaned up.** The aborted netpoller-parked task
/// must still unwind through its `defer`s, AND a socket write inside that `defer` must actually
/// go out.
///
/// The fixture: one fiber accepts a real loopback connection, registers a `defer` that writes on
/// it, then parks on an untimed `read(64)` the peer never feeds. On abort, `DEFER-WROTE 3`.
///
/// This is the only fence for the two orderings inside `poll_timeout_check`, and both were wrong
/// in the obvious version of this fix. Halting with `?` *before* consuming `poll_timed_out`
/// leaves the flag set for the unwind, so this `defer`'s `write` — an op that was never given a
/// `timeout_ms` — consumes it and reports `DEFER-ERR:timeout` instead of writing. Every
/// neighbouring W7-17 fence is blind to that, because their `defer`s only call `print`; that is
/// precisely how W7-17's own first cut shipped fully green and still skipped a defer's `recv`.
#[test]
fn a_netpoller_aborted_task_still_runs_its_defers() {
    let d = TmpDir::new();
    let f = d.write(
        "netdefer_test.chz",
        "import std.net\n\
             fn serve(server: net.Listener) {\n    \
                 match server.accept() {\n        \
                     ?conn {\n            \
                         defer {\n                \
                             match conn.write(\"bye\") {\n                    \
                                 ?n: print(\"DEFER-WROTE {n}\")\n                    \
                                 !e: print(\"DEFER-ERR:\" + e.error())\n                }\n            }\n            \
                         _ := conn.read(64)\n        }\n        \
                     !e: print(\"NOACCEPT\")\n    }\n}\n\
             fn client(addr: str) {\n    \
                 match net.connect(addr) {\n        \
                     ?sock { _ := sock.read(64) }\n        \
                     !e: print(\"NOCONNECT\")\n    }\n}\n\
             fn body() {\n    \
                 match net.listen(\"127.0.0.1:0\") {\n        \
                     ?server {\n            \
                         match server.addr() {\n                \
                             ?addr {\n                    \
                                 parallel {\n                        \
                                     spawn serve(server)\n                        \
                                     spawn client(addr)\n                    }\n                }\n                \
                             !e: print(\"NOADDR\")\n            }\n        }\n        \
                     !e: print(\"NOLISTEN\")\n    }\n}\n\
             test fn t() {\n    \
                 body()\n    \
                 assert false, \"SWALLOWED\"\n}\n",
    );
    let (text, passed) = run_tests_timed_watchdog("netdefer_test.chz", &f, 300);
    assert!(!passed, "report:\n{text}");
    assert!(
        text.contains("TIMED-OUT t"),
        "the read park must be aborted by the deadline; report:\n{text}"
    );
    assert!(
        // The byte count, not just the marker: a short or 0-byte write is a `defer` that ran but
        // did not clean up, which is the failure this fence exists to catch.
        text.contains("DEFER-WROTE 3"),
        "the aborted task's `defer` must run AND its socket write must succeed — a \
             `DEFER-ERR:timeout` here means the abort leaked `poll_timed_out` into the cleanup \
             (halt-before-take), which silently skips it; report:\n{text}"
    );
}

/// A `--timeout` join waits for the jobs it cancelled, so their `defer`s run before the test ends,
/// and a job inside a blocking host call delays that end until the call returns, as a `parallel`
/// task does (owner, 2026-11-25, plan `2026-11-25-timeout-executor-settle`;
/// `docs/reference/syntax/11-testing-and-entry.md`). This reverses W7-60 (`919cd9d6`), whose join
/// left at the deadline (509 ms) and freed the job unrun.
///
/// **[`HOST_CALL`] is the point, not a detail.** It has no cancellation checkpoint until it
/// returns, so only the join's wait can end the test before
/// it. The job's `defer` runs after the call returns, so its line in the report shows the join
/// waited. Kept SHORT (2 s): the test waits the call out.
#[test]
fn timeout_join_waits_out_a_job_in_a_host_call() {
    let d = TmpDir::new();
    let f = d.write(
        "joinnocp_test.chz",
        &format!(
            "import Executor from std.concurrency.executor\n\
             import std.io\n\
             import std.process\n\
             fn uninterruptible() {{\n    \
                 defer: print(\"job defer\")\n    \
                 _ := recover: host_call(\"2\")\n}}\n\
             test fn t() {{\n    \
                 ex := Executor.new(1)\n    \
                 _ := ex.submit(fn(_): uninterruptible())\n    \
                 ex.shutdown()\n    \
                 assert true\n}}\n{HOST_CALL}"
        ),
    );
    let (text, passed) = run_tests_timed_watchdog("joinnocp_test.chz", &f, 500);
    assert!(!passed, "report:\n{text}");
    assert!(text.contains("TIMED-OUT t"), "report:\n{text}");
    assert!(
        text.contains("job defer"),
        "the join must wait out the host call, so the cut job's `defer` runs before the test \
         ends; report:\n{text}"
    );
}

/// W7-60 review, charge A2 — a job that ALREADY FINISHED must not lose its buffered output when
/// the join it was part of bails.
///
/// The bail cannot `take_slots()` (jobs still outstanding hold indices into that vector and will
/// `finish` into them), and the first cut therefore returned `Vec::new()` and skipped
/// `reduce_task_slots` entirely — which is the ONLY writer of a finished job's buffered bytes
/// (W7-5c). So a `print` that ran to completion at 50 ms simply never reached stdout. Measured
/// pre-fix: this fixture reported `BODY OUT` alone; post-fix `BODY OUT` + `QUICK DONE`.
/// `MnSched::take_finished_streams` is the length-preserving flush that fixes it.
///
/// This is the same loss the `join_daemons` doc cites when explaining the `os.exit` rung — so
/// leaving it in the deadline path would have been the very inconsistency that doc warns about.
#[test]
fn a_finished_jobs_output_survives_a_timeout_bail() {
    let d = TmpDir::new();
    let f = d.write(
        "bailflush_test.chz",
        &format!(
            "import Executor from std.concurrency.executor\n\
             import std.io\n\
             import std.process\n\
             import std.time\n\
             fn quick() {{\n    \
                 print(\"QUICK DONE\")\n}}\n\
             fn slow() {{\n    \
                 r := recover: host_call(\"2\")\n}}\n\
             test fn t() {{\n    \
                 print(\"BODY OUT\")\n    \
                 ex := Executor.new(1)\n    \
                 ex.submit(fn(_): quick())\n    \
                 time.sleep_ms(150)\n    \
                 ex.submit(fn(_): slow())\n    \
                 ex.shutdown()\n    \
                 assert true\n}}\n{HOST_CALL}"
        ),
    );
    let (text, passed) = run_tests_timed_watchdog("bailflush_test.chz", &f, 500);
    assert!(!passed, "report:\n{text}");
    assert!(text.contains("TIMED-OUT t"), "report:\n{text}");
    assert!(
        text.contains("BODY OUT"),
        "the test body's own output must survive; report:\n{text}"
    );
    assert!(
        text.contains("QUICK DONE"),
        "a job that finished BEFORE the bail must still have its output flushed; report:\n{text}"
    );
}

/// W7-60 review, charge A1 — the bail must ASK THE WORK TO STOP, not merely stop waiting for it.
///
/// Every other `--timeout` observation happens inside a job, where `run_outcome` trips the
/// executor's cancel; this one is on the JOINER. Without a `core.cancel` store the abandoned jobs
/// never learn, and `Vm::do_call`'s blocking-native offload gates on `cancel_requested()` — so a
/// job part-way through a sequence of blocking calls STARTS THE NEXT ONE after the run has already
/// reported TIMED-OUT. Measured pre-fix: the marker file below was created ~1 s after a
/// `--timeout=300` run reported TIMED-OUT. The executor is already `shut`, so
/// `drain_live_executors` never revisits it — the bail is the last chance to ask.
///
/// The first call is deliberately uninterruptible ([`HOST_CALL`] runs to completion either way); the assertion is
/// about the SECOND one, which must never start.
#[test]
fn a_bailed_join_stops_its_jobs_from_starting_new_work() {
    let d = TmpDir::new();
    let marker = d.0.join("started_after_abort");
    let f = d.write(
        "bailcancel_test.chz",
        &format!(
            "import Executor from std.concurrency.executor\n\
                 import std.io\n\
                 import std.process\n\
                 fn two_blocking() {{\n    \
                     r1 := recover: host_call(\"1\")\n    \
                     r2 := recover: process.run(\"touch {}\")\n}}\n\
                 test fn t() {{\n    \
                     ex := Executor.new(1)\n    \
                     ex.submit(fn(_): two_blocking())\n    \
                     ex.shutdown()\n    \
                     assert true\n}}\n{HOST_CALL}",
            marker.display()
        ),
    );
    let (text, passed) = run_tests_timed_watchdog("bailcancel_test.chz", &f, 300);
    assert!(!passed, "report:\n{text}");
    assert!(text.contains("TIMED-OUT t"), "report:\n{text}");
    // Outlive the first (uninterruptible) call of 1 s, so the second call would have had time to run.
    std::thread::sleep(std::time::Duration::from_millis(2500));
    assert!(
        !marker.exists(),
        "the abandoned job started a NEW blocking call after the run reported TIMED-OUT"
    );
}

/// W7-60 FALSE-FAULT FENCE — the counter-direction of the test above, and the one the 503-run
/// fence campaign could not supply: a job that is **slow but perfectly healthy**, joined at the
/// program-EXIT drain, under a generous cap and under no cap at all.
///
/// This is the shape the new rungs are most likely to break. `Vm::drain_live_executors` calls
/// `join_daemons` at every clean program end, so `--timeout` and cancel are now evaluated
/// there on every run — and every pre-existing exit-drain fence completes in under 10 ms, i.e.
/// they exercise the rungs against near-instant completion rather than against a job that
/// legitimately outlives a poll interval. A wrongly-armed deadline (or a cancel flag that
/// reaches `main`, which holds none) would show up here as a `TIMED-OUT`/error on a program
/// whose only sin is taking 800 ms.
///
/// Go's exit rule for a test: a pool a test leaves running is cancelled at the test's end (its
/// daemons), so the test passes at once; `defer ex.shutdown()` makes it wait for the job instead.
/// Neither case aborts a healthy job under `--max-heap`.
#[test]
fn a_tests_pool_is_cancelled_at_its_end_unless_a_defer_joins_it() {
    let d = TmpDir::new();
    let write = |name: &str, tail: &str| {
        d.write(
            name,
            &format!(
                "import Executor from std.concurrency.executor\n\
                 import std.time\n\
                 fn slow() {{\n    \
                     time.sleep_ms(800)\n    \
                     print(\"job done\")\n}}\n\
                 test fn t() {{\n    \
                     ex := Executor.new(1)\n    \
                     ex.submit(fn(_): slow())\n    \
                     {tail}\n}}",
            ),
        )
    };
    for cap in [30_000, 0] {
        let f = write("slowdrain_test.chz", "assert true\n");
        let started = std::time::Instant::now();
        let (text, passed) = run_tests_timed_watchdog("slowdrain_test.chz", &f, cap);
        let elapsed = started.elapsed();
        assert!(
            passed,
            "cap={cap}: a pool a test leaves running must not fail it; report:\n{text}"
        );
        assert!(
            !text.contains("TIMED-OUT"),
            "cap={cap}: cancelling the test's daemons must not time it out; report:\n{text}"
        );
        assert!(
            elapsed < std::time::Duration::from_millis(700),
            "cap={cap}: the test must not wait for a pool it never shut down (took {elapsed:?}); \
             report:\n{text}"
        );

        let f = write(
            "slowdefer_test.chz",
            "defer ex.shutdown()\n    assert true\n",
        );
        let started = std::time::Instant::now();
        let (text, passed) = run_tests_timed_watchdog("slowdefer_test.chz", &f, cap);
        let elapsed = started.elapsed();
        assert!(
            passed,
            "cap={cap}: defer ex.shutdown() must join a healthy 800 ms job; report:\n{text}"
        );
        assert!(
            elapsed >= std::time::Duration::from_millis(700),
            "cap={cap}: the defer must WAIT, not abandon the job (took {elapsed:?}); report:\n{text}"
        );
    }
}

/// W7-18 — the THIRD socket-block path: a `net.connect` on the test body itself, which parks on
/// nothing at all. `mn` is set only on worker shells, so a body-level connect blocks in place
/// (through `demote_block_socket` since `W7-59`) rather than on the netpoller.
///
/// Bounding that wait by the run deadline is necessary but NOT sufficient, and the difference is
/// the whole fence: the wait returns a `Value`, so a `--timeout` expiry came back as a catchable
/// `Err("connect failed: timed out")` and the body carried on to report **`FAIL … SWALLOWED` at
/// 304 ms** — a `--timeout` a `match` arm swallowed. The hard abort is raised at the call site
/// instead, where there is still a `Result` to fault through. Since `W7-59` the demote loop's own
/// `deadline_halt` rung raises it first, within `DEMOTE_POLL_BACKOFF`, and the call-site raise is
/// kept as the fence against that ever being reordered or re-clamped.
///
/// The body is straight-line on purpose: `jump_checked`'s back-edge is the only generic
/// checkpoint, so with no loop there is no later place for the halt to land.
#[test]
fn timeout_aborts_a_top_level_connect() {
    let d = TmpDir::new();
    let f = d.write(
        "netconnecttop_test.chz",
        "import std.net\n\
             test fn t() {\n    \
                 match net.connect(\"192.0.2.1:9\") {\n        \
                     ?s: print(\"CONNECTED\")\n        \
                     !e: print(\"ERR:\" + e.error())\n    }\n    \
                 assert false, \"SWALLOWED\"\n}\n",
    );
    let (text, passed) = run_tests_timed_watchdog("netconnecttop_test.chz", &f, 300);
    assert!(!passed, "report:\n{text}");
    assert!(
        text.contains("TIMED-OUT t"),
        "a `--timeout` must never come back as a value a `match` arm can consume; report:\n{text}"
    );
    assert!(
        !text.contains("SWALLOWED"),
        "the abort must end the test, not be caught as a connect error; report:\n{text}"
    );
}

/// W7-18 counter-fence — the other direction of the clamp. A socket op's OWN D6c `timeout_ms`
/// must still expire at its own deadline and still surface as an ordinary CATCHABLE
/// `Err("timeout")` when the run's `--timeout` is generous. The clamp only ever *shortens* a park,
/// and the resume tells the two causes apart by re-reading the clock; a `poll_timeout_check` that
/// halted whenever `self.deadline` is `Some` would turn every socket timeout into a hard abort.
///
/// The fixture asserts in Chezzi (per the testing policy) so PASS itself carries the meaning: a
/// wrong hard halt reports TIMED-OUT, a wrong message reports FAIL.
///
/// **Scope, honestly:** `accept(150)` under a 5000 ms cap means the op deadline is always the
/// sooner one, so this never exercises the early-wake arm — same limit
/// `a_live_timer_still_delivers_under_a_generous_timeout` records for W7-17. Nor does it cover the
/// few-ms window where an honest op timeout is scheduled after the run deadline has also passed
/// and is converted to a hard halt: that has no deterministic trigger and is argued in
/// `poll_timeout_check`'s doc instead.
#[test]
fn a_socket_timeout_is_still_catchable_under_a_generous_timeout() {
    let d = TmpDir::new();
    let f = d.write(
        "netcatch_test.chz",
        "import std.net\n\
             fn serve(server: net.Listener, out: Channel[str]) {\n    \
                 match server.accept(?150) {\n        \
                     ?conn: out.send(\"UNEXPECTED CONNECTION\")\n        \
                     !e: out.send(\"ERR:\" + e.error())\n    }\n}\n\
             test fn t() {\n    \
                 out := Channel[str](1)\n    \
                 match net.listen(\"127.0.0.1:0\") {\n        \
                     ?server {\n            \
                         parallel {\n                \
                             spawn serve(server, out)\n            }\n        }\n        \
                     !e: out.send(\"NOLISTEN\")\n    }\n    \
                 assert out.recv() == ?\"ERR:timeout\"\n}\n",
    );
    let (text, passed) = run_tests_timed_watchdog("netcatch_test.chz", &f, 5000);
    assert!(
        passed,
        "an unexpired `--timeout` must not disturb the op's own D6c timeout, which stays a \
             catchable `Err(\"timeout\")`; report:\n{text}"
    );
    assert!(
        !text.contains("TIMED-OUT"),
        "the op's own deadline fired, not the run's; report:\n{text}"
    );
}

#[test]
fn over_memory_control_passes_under_generous_cap() {
    // A small alloc under a generous cap passes normally — the cap only trips on runaway growth.
    let d = TmpDir::new();
    let f = d.write(
            "ctl_test.chz",
            "test fn small() {\n    xs: List[int] = []\n    for i in 0..100 {\n        xs.push(i)\n    }\n    assert xs.len() == 100\n}\n",
        );
    let report = run_tests_capped(&f, 100_000_000);
    assert!(report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("PASS small"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn recover_does_not_catch_over_memory() {
    // The hard-abort unwinds PAST `recover` — a `r := recover: <runaway>` cannot swallow it, so
    // the test still lands OverMemory (control never reaches the trailing assert).
    let d = TmpDir::new();
    let f = d.write(
            "rec_test.chz",
            "fn boom() -> int {\n    xs: List[List[int]] = []\n    for i in 0..1000000 {\n        xs.push([i])\n    }\n    return 0\n}\ntest fn t() {\n    r := recover: boom()\n    assert true\n}\n",
        );
    let report = run_tests_capped(&f, 1_000_000);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("OVER-MEMORY t"),
        "recover: must NOT catch the over-memory abort; report:\n{}",
        report.text
    );
}

#[test]
fn recover_does_not_catch_over_memory_via_native_reentry() {
    // The hard-abort must bypass `recover` even when the runaway alloc trips inside a NATIVE
    // RE-ENTRY (a HOF callback) — a nested `run_until` whose `Err` bubbles to the outer loop. The
    // outer Err funnel must recognise the over-memory marker and keep bypassing `recover`, or the
    // guard is defeated by `r := recover: <list>.map(<runaway closure>)` and the test wrongly PASSES.
    let d = TmpDir::new();
    let f = d.write(
            "recnat_test.chz",
            "fn grow(x: int) -> int {\n    ys: List[List[int]] = []\n    for j in 0..1000000 {\n        ys.push([j])\n    }\n    return 0\n}\ntest fn t() {\n    r := recover: [1].map(grow)\n    assert true\n}\n",
        );
    {
        let report = run_tests_capped(&f, 1_000_000);
        assert!(!report.passed, "report:\n{}", report.text);
        assert!(
            report.text.contains("OVER-MEMORY t"),
            "recover: must NOT catch an over-memory abort raised inside a HOF callback; report:\n{}",
            report.text
        );
    }
}

#[test]
fn over_memory_buckets_across_spawn() {
    // A runaway alloc inside a `spawn`ed task must bucket OverMemory. The task runs on a worker
    // VM over the run's one heap, so the cap must reach the worker and the over-memory
    // marker must cross the worker→parent fault boundary.
    let d = TmpDir::new();
    let f = d.write(
            "spawnmem_test.chz",
            "fn runaway() -> int {\n    ys: List[List[int]] = []\n    for j in 0..1000000 {\n        ys.push([j])\n    }\n    return 0\n}\ntest fn t() {\n    parallel {\n        spawn runaway()\n    }\n}\n",
        );
    {
        let report = run_tests_capped(&f, 1_000_000);
        assert!(!report.passed, "report:\n{}", report.text);
        assert!(
            report.text.contains("OVER-MEMORY t"),
            "a spawned task's runaway alloc must bucket OVER-MEMORY; report:\n{}",
            report.text
        );
    }
}

#[test]
fn over_memory_concurrent_under_cap_passes() {
    // The cap's guaranteed envelope on the low side: a CONCURRENT test whose tasks together stay
    // well under a generous cap must PASS — no false trip. (M1.7: the cap is run-wide, so the
    // aggregate over the cap trips: `max_heap_caps_the_run_not_each_task`.)
    let d = TmpDir::new();
    let f = d.write(
        "concpass_test.chz",
        "fn work() -> int {\n\
            \x20   ys: List[List[int]] = []\n\
            \x20   for j in 0..2000 {\n\
            \x20       ys.push([j])\n\
            \x20   }\n\
            \x20   return ys.len()\n\
            }\n\
             test fn t() {\n\
            \x20   parallel {\n\
            \x20       spawn work()\n\
            \x20       spawn work()\n\
            \x20   }\n\
            }\n",
    );
    {
        let report = run_tests_capped(&f, 100_000_000);
        assert!(
            report.passed,
            "a concurrent test well under a generous cap must pass; report:\n{}",
            report.text
        );
        assert!(report.text.contains("PASS t"), "report:\n{}", report.text);
    }
}

/// M1.7 — `--max-heap` caps the whole run: three tasks each hold about 4.2 MB, under a 10 MB cap
/// alone, and all three are live at once (each waits on `go` until `gate` saw every `ready`). The
/// sum is over the cap, so the test is OVER-MEMORY. With one heap per task each task was measured
/// alone and the test passed.
#[test]
fn max_heap_caps_the_run_not_each_task() {
    let d = TmpDir::new();
    let f = d.write(
        "runcap_test.chz",
        "fn work(ready: Channel[int], go: Channel[int]) -> int {\n\
            \x20   ys: List[int] = []\n\
            \x20   for j in 0..300000 {\n\
            \x20       ys.push(j)\n\
            \x20   }\n\
            \x20   ready.send(1)\n\
            \x20   go.recv()\n\
            \x20   return ys.len()\n\
            }\n\
             fn gate(ready: Channel[int], go: Channel[int]) -> int {\n\
            \x20   for _ in 0..3 {\n\
            \x20       ready.recv()\n\
            \x20   }\n\
            \x20   for _ in 0..3 {\n\
            \x20       go.send(1)\n\
            \x20   }\n\
            \x20   return 0\n\
            }\n\
             test fn t() {\n\
            \x20   ready := Channel[int](3)\n\
            \x20   go := Channel[int](3)\n\
            \x20   parallel {\n\
            \x20       spawn work(ready, go)\n\
            \x20       spawn work(ready, go)\n\
            \x20       spawn work(ready, go)\n\
            \x20       spawn gate(ready, go)\n\
            \x20   }\n\
            }\n",
    );
    let report = run_tests_capped(&f, 10_000_000);
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("OVER-MEMORY t"),
        "three live 4.2 MB tasks must trip a 10 MB run-wide cap; report:\n{}",
        report.text
    );
}

#[test]
fn over_memory_defer_is_still_capped_during_unwind() {
    // A `defer` that itself allocates runaway must ALSO be hard-aborted — the cap stays armed
    // through the abort's own cleanup unwind. Regression: an over-broad latch disabled the guard
    // for the whole unwind, so a runaway defer ran completely UNCAPPED (could OOM the process the
    // guard exists to protect). Observable proof: the defer's post-alloc statement (a push into a
    // module-global list) must NOT execute — the defer is cut short at its first GC boundary while
    // the tripped test's data is still rooted (heap still over cap). A follow-up test reads the
    // sentinel: len stays 1 iff the defer was bounded.
    let d = TmpDir::new();
    let f = d.write(
        "defermem_test.chz",
        "sentinel := [0]\n\
             fn leak() {\n\
            \x20   defer {\n\
            \x20       junk: List[List[int]] = []\n\
            \x20       for j in 0..200000 {\n\
            \x20           junk.push([j])\n\
            \x20       }\n\
            \x20       sentinel.push(1)\n\
            \x20   }\n\
            \x20   xs: List[List[int]] = []\n\
            \x20   for i in 0..1000000 {\n\
            \x20       xs.push([i])\n\
            \x20   }\n\
            }\n\
             test fn trip() {\n\
            \x20   leak()\n\
            }\n\
             test fn defer_was_bounded() {\n\
            \x20   assert sentinel.len() == 1\n\
            }\n",
    );
    {
        let report = run_tests_capped(&f, 1_000_000);
        assert!(
            report.text.contains("OVER-MEMORY trip"),
            "the tripping test must bucket OVER-MEMORY; report:\n{}",
            report.text
        );
        assert!(
            report.text.contains("PASS defer_was_bounded"),
            "the runaway defer must be cut short by the still-armed cap, so its post-alloc push \
                 never runs; report:\n{}",
            report.text
        );
    }
}

/// A `--max-heap` abort drains its `defer`s on frames, so a wait in that drain parks. One that can
/// never complete is a deadlock: the run's one verdict ends it like any other asleep task, and the
/// test stays over memory (plan 2026-11-07-defer-drain-frames, Task 4).
#[test]
fn a_wait_in_a_max_heap_defer_drain_is_judged() {
    let d = TmpDir::new();
    let f = d.write(
        "heapdefer_test.chz",
        "ch: Channel[int] = Channel[int](4)\n\
             test fn t() {\n\
            \x20   defer {\n\
            \x20       v := ch.recv()\n\
            \x20       print(\"GOT {v}\")\n\
            \x20   }\n\
            \x20   xs: List[List[int]] = []\n\
            \x20   while true {\n\
            \x20       xs.push([1, 2, 3, 4, 5, 6, 7, 8])\n\
            \x20   }\n\
            }\n",
    );
    let (text, passed) = run_tests_halt_watchdog("heapdefer", &f, 0, 2_000_000);
    assert!(!passed, "report:\n{text}");
    // One global report (plan 2026-11-17): the test's own task is the one blocked task, listed at
    // the drain's `recv`. Go twin: a deferred `<-ch` while the program unwinds, fatal, all asleep.
    assert!(
        text.contains("OVER-MEMORY t (")
            && text.contains("heapdefer_test.chz) deadlock: every task is blocked")
            && text.contains("task 1: recv() on an empty channel at ")
            && !text.contains("task 2:"),
        "a wait in a hard-halt defer drain that nobody can satisfy is a deadlock; report:\n{text}"
    );
}

/// The `defer`s of a task that `--timeout` ends in an offloaded sleep, and a `defer` whose wait
/// can never complete, as `(file, defer body)`.
const TIMEOUT_DRAINS: [(&str, &str); 2] = [
    (
        "sleepdefer_test.chz",
        "        time.sleep_ms(5)\n        print(\"DEFER-DONE\")\n",
    ),
    (
        "stuckdefer_test.chz",
        "        v := ch.recv()\n        print(\"GOT {v}\")\n",
    ),
];

/// Runs `TIMEOUT_DRAINS[i]` under `--timeout=200` in a spawned task blocked in a sleep, and returns
/// the report and how many workers demoted. Call it in a child test binary
/// ([`crate::vm::rerun_in_child`]): the demote count is process-wide.
fn run_timeout_drain(i: usize) -> (String, bool, usize) {
    let (file, body) = TIMEOUT_DRAINS[i];
    let d = TmpDir::new();
    let f = d.write(
        file,
        &format!(
            "import std.time\nch: Channel[int] = Channel[int](0)\nfn w() {{\n    defer {{\n{body}    }}\n    \
             time.sleep_ms(60000)\n}}\ntest fn t() {{\n    parallel {{\n        spawn w()\n    }}\n}}\n"
        ),
    );
    let before = crate::vm::demote_count();
    let (text, passed) = run_tests_halt_watchdog(file, &f, 200, 0);
    (text, passed, crate::vm::demote_count() - before)
}

/// A `--timeout` unwind drains its `defer`s on frames, as a fault's does: a wait in one parks the
/// task (no worker demotes), and the test reports the timeout as the base binary does. A park past
/// the deadline is cut at the park, inside a `defer` too (TICKET-286), so the `defer`'s sleep ends
/// at once and its print never runs, as on the base binary.
#[test]
fn a_wait_in_a_timeout_defer_drain_parks() {
    if crate::vm::rerun_in_child(module_path!(), "a_wait_in_a_timeout_defer_drain_parks") {
        return;
    }
    let (text, passed, demotes) = run_timeout_drain(0);
    assert!(!passed, "report:\n{text}");
    assert!(
        text.contains("TIMED-OUT t (")
            && text.contains("sleepdefer_test.chz) test exceeded --timeout (200ms)")
            && !text.contains("DEFER-DONE")
            && !text.contains("deadlock"),
        "report:\n{text}"
    );
    assert_eq!(
        demotes, 0,
        "the defer's wait must park, not demote; report:\n{text}"
    );
}

/// A `defer` of a `--timeout` unwind that waits on a channel nobody sends to parks, and the deadline
/// cuts that park (TICKET-286): the test times out, as on the base binary, and no worker demotes.
#[test]
fn a_stuck_timeout_defer_drain_times_out() {
    if crate::vm::rerun_in_child(module_path!(), "a_stuck_timeout_defer_drain_times_out") {
        return;
    }
    let (text, passed, demotes) = run_timeout_drain(1);
    assert!(!passed, "report:\n{text}");
    assert!(
        text.contains("TIMED-OUT t (")
            && text.contains("stuckdefer_test.chz) test exceeded --timeout (200ms)")
            && !text.contains("GOT")
            && !text.contains("deadlock"),
        "report:\n{text}"
    );
    assert_eq!(
        demotes, 0,
        "the defer's wait must park, not demote; report:\n{text}"
    );
}

// ---- CLI ergonomics wave: filter / fail-fast / show-output / json / verbosity / color ----

/// A 3-free-test file used by several ergonomics tests: `alpha` passes, `beta` fails (assert
/// false), `gamma` passes — in declaration order.
fn three_test_file(d: &TmpDir) -> PathBuf {
    d.write(
            "abc_test.chz",
            "test fn alpha() {\n    assert true\n}\ntest fn beta() {\n    assert false, \"boom\"\n}\ntest fn gamma() {\n    assert true\n}\n",
        )
}

/// Like [`three_test_file`] plus a fourth test that raises a non-`assert` fault (`panic`), so a
/// caller can exercise the `error` verdict too. Appending after `gamma` keeps
/// `fail_fast_stops_at_first_failure` (which stops at `beta`, the second test) unaffected.
fn four_test_file(d: &TmpDir) -> PathBuf {
    d.write(
            "abcd_test.chz",
            "test fn alpha() {\n    assert true\n}\ntest fn beta() {\n    assert false, \"boom\"\n}\ntest fn gamma() {\n    assert true\n}\ntest fn delta() {\n    panic(\"kaboom\")\n}\n",
        )
}

fn opts_with(f: impl FnOnce(&mut RunOpts)) -> RunOpts {
    let mut o = RunOpts::default();
    f(&mut o);
    o
}

#[test]
fn filter_runs_only_matching_and_reports_count() {
    let d = TmpDir::new();
    let f = d.write(
            "abg_test.chz",
            "test fn alpha() {\n    assert true\n}\ntest fn beta() {\n    assert true\n}\ntest fn gamma() {\n    assert true\n}\n",
        );
    let report = run_tests_opts(&f, opts_with(|o| o.filter = Some("alpha".into())));
    assert!(report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("PASS alpha"),
        "report:\n{}",
        report.text
    );
    assert!(!report.text.contains("beta"), "report:\n{}", report.text);
    assert!(!report.text.contains("gamma"), "report:\n{}", report.text);
    assert!(
        report.text.contains("(2 filtered out)"),
        "summary must note the filtered count; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("1 test(s): 1 passed"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn filter_zero_match_is_clear_failure() {
    let d = TmpDir::new();
    let f = d.write(
        "abg2_test.chz",
        "test fn alpha() {\n    assert true\n}\ntest fn beta() {\n    assert true\n}\n",
    );
    let report = run_tests_opts(&f, opts_with(|o| o.filter = Some("zzz".into())));
    assert!(
        !report.passed,
        "a zero-match filter must fail; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("no tests matched 'zzz'"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn fail_fast_stops_at_first_failure() {
    let d = TmpDir::new();
    let f = three_test_file(&d);
    let report = run_tests_opts(&f, opts_with(|o| o.fail_fast = true));
    assert!(!report.passed, "report:\n{}", report.text);
    assert!(
        report.text.contains("PASS alpha"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("FAIL beta"),
        "report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("gamma"),
        "fail-fast must skip the test after the first failure; report:\n{}",
        report.text
    );
}

/// W6-9r item 4 — `--show-output` must render a failing test's captured stdout byte-exactly,
/// like `chezzi run` (W6-9) and `go test`. A `String::from_utf8_lossy`
/// decode on that path turns `\xff\xfe` into two U+FFFD.
#[test]
fn show_output_is_byte_exact_for_non_utf8_stdout() {
    let d = TmpDir::new();
    let f = d.write(
        "boom_test.chz",
        "import std.io\ntest fn boom() {\n    print(\"before\")\n    \
             io.stdout().write_bytes(b\"\\xff\\xfe\")\n    assert false\n}\n",
    );
    let report = run_tests_opts(&f, opts_with(|o| o.show_output = true));
    assert!(
        report
            .bytes
            .windows(b"    before\n    \xff\xfe\n".len())
            .any(|w| w == b"    before\n    \xff\xfe\n"),
        "report.bytes must carry the raw bytes, indented, with no trailing newline coerced away; \
             got: {:?}",
        report.bytes
    );
    assert!(
        report.text.contains('\u{fffd}'),
        "report.text stays the documented lossy embedder accessor; got:\n{}",
        report.text
    );
    assert!(
        !report.bytes.windows(3).any(|w| w == [0xef, 0xbf, 0xbd]),
        "report.bytes must NOT contain the lossy replacement-char encoding; got: {:?}",
        report.bytes
    );
}

#[test]
fn show_output_surfaces_failing_stdout() {
    let d = TmpDir::new();
    let f = d.write(
        "print_test.chz",
        "test fn boom() {\n    print(\"hello-debug\")\n    assert false\n}\n",
    );
    // Shown by default (cargo, go, pytest), and with the flag too.
    for report in [
        run_tests(&f),
        run_tests_opts(&f, opts_with(|o| o.show_output = true)),
    ] {
        assert!(
            report.text.contains("hello-debug"),
            "a failing test's stdout is shown; report:\n{}",
            report.text
        );
    }
}

#[test]
fn passing_test_output_shown_only_with_show_output() {
    let d = TmpDir::new();
    let f = d.write(
        "printok_test.chz",
        "test fn ok() {\n    print(\"secret\")\n    assert true\n}\n",
    );
    // Hidden by default; `--show-output` shows it (cargo's flag of the same name).
    let hidden = run_tests(&f);
    assert!(
        !hidden.text.contains("secret"),
        "a PASSing test's stdout is hidden by default; report:\n{}",
        hidden.text
    );
    let shown = run_tests_opts(&f, opts_with(|o| o.show_output = true));
    assert!(
        shown.text.contains("secret"),
        "--show-output shows a PASSing test's stdout; report:\n{}",
        shown.text
    );
}

#[test]
fn json_emits_parseable_per_test_and_totals() {
    let d = TmpDir::new();
    let f = four_test_file(&d);
    let report = run_tests_opts(&f, opts_with(|o| o.json = true));
    let t = &report.text;
    assert!(
        t.trim_start().starts_with('{'),
        "json must be an object; got:\n{t}"
    );
    assert!(t.contains("\"status\":\"pass\""), "got:\n{t}");
    assert!(t.contains("\"status\":\"fail\""), "got:\n{t}");
    assert!(t.contains("\"status\":\"error\""), "got:\n{t}");
    assert!(t.contains("\"duration_ms\":"), "got:\n{t}");
    assert!(t.contains("\"totals\""), "got:\n{t}");
    assert!(
        t.contains("\"failed\":1"),
        "totals must count the fail; got:\n{t}"
    );
    assert!(t.contains("\"errored\":1"), "got:\n{t}");
    assert!(t.contains("\"passed\":2"), "got:\n{t}");
    // No human PASS/FAIL lines when json (like `check --errors=json`).
    assert!(
        !t.contains("PASS "),
        "json must suppress human lines; got:\n{t}"
    );
    assert!(!t.contains("FAIL "), "got:\n{t}");
    // A fail entry carries a line; count the status occurrences by hand.
    let pass_hits = t.matches("\"status\":\"pass\"").count();
    assert_eq!(pass_hits, 2, "got:\n{t}");
    assert!(
        t.contains("\"line\":"),
        "a fail entry must carry its line; got:\n{t}"
    );
    // The fail entry (beta) carries its assertion text as "message" (the runtime prefixes the
    // custom message with "assertion failed: ", per `vm/exec.rs`'s `assert` handling).
    assert!(
        t.contains("\"message\":\"assertion failed: boom\""),
        "a fail entry must carry the assertion text; got:\n{t}"
    );
    // The error entry (delta, a `panic`) also carries "message".
    assert!(
        t.contains("\"message\":\"kaboom\""),
        "an error entry must carry its fault text; got:\n{t}"
    );
    // Negative control: a PASS entry must carry NO "message" key at all — an implementation
    // that unconditionally emits "message":"" would still pass every assertion above.
    let alpha_obj_start = t.find("\"name\":\"alpha\"").expect("alpha entry present");
    let alpha_obj_end = t[alpha_obj_start..]
        .find('}')
        .map(|i| alpha_obj_start + i)
        .expect("alpha entry closes");
    assert!(
        !t[alpha_obj_start..alpha_obj_end].contains("\"message\""),
        "a pass entry must carry no message key; got:\n{}",
        &t[alpha_obj_start..alpha_obj_end]
    );
    // Brace-balance sanity check that the object is still well-formed with the new key added
    // (this crate has no JSON parser dependency to parse the document with; the `starts_with('{')`
    // assertion above plus this balance check is the existing "it still parses" proof style).
    let opens = t.matches('{').count();
    let closes = t.matches('}').count();
    assert_eq!(
        opens, closes,
        "unbalanced braces after adding message; got:\n{t}"
    );
}

/// `verdict_msg` is the single accessor `render_json` reads for the `message` key — cover all
/// five [`Verdict`] variants directly so `OverMemory`/`TimedOut` (no dedicated json fixture here,
/// per the task brief) are still proven correct by construction.
#[test]
fn verdict_msg_covers_all_variants() {
    assert_eq!(verdict_msg(&Verdict::Pass), None);
    let site = FaultSite {
        pos: "f.chz:1:1".into(),
        line: 1,
        frames: Vec::new(),
        tasks: Vec::new(),
        tasks_json: String::new(),
    };
    assert_eq!(
        verdict_msg(&Verdict::Fail {
            site: site.clone(),
            msg: "boom".into()
        }),
        Some("boom")
    );
    assert_eq!(
        verdict_msg(&Verdict::Error {
            site,
            msg: "kaboom".into()
        }),
        Some("kaboom")
    );
    assert_eq!(
        verdict_msg(&Verdict::OverMemory {
            msg: "oom".into(),
            frames: Vec::new(),
        }),
        Some("oom")
    );
    assert_eq!(
        verdict_msg(&Verdict::TimedOut { msg: "slow".into() }),
        Some("slow")
    );
}

#[test]
fn verbose_shows_timing_default_does_not() {
    let d = TmpDir::new();
    let f = d.write("v_test.chz", "test fn quick() {\n    assert true\n}\n");
    let verbose = run_tests_opts(&f, opts_with(|o| o.verbosity = Verbosity::Verbose));
    assert!(
        verbose.text.contains("ms"),
        "-v output must carry timing; report:\n{}",
        verbose.text
    );
    let default = run_tests(&f);
    assert!(
        !default.text.contains("ms"),
        "default output must NOT carry timing (byte-identical invariant); report:\n{}",
        default.text
    );
}

#[test]
fn quiet_renders_dots() {
    let d = TmpDir::new();
    let f = d.write(
        "q_test.chz",
        "test fn a() {\n    assert true\n}\ntest fn b() {\n    assert false\n}\n",
    );
    let report = run_tests_opts(&f, opts_with(|o| o.verbosity = Verbosity::Quiet));
    assert!(
        report.text.contains(".F") || report.text.contains(".\nF"),
        "quiet must render one char per test; report:\n{}",
        report.text
    );
    assert!(
        !report.text.contains("PASS a"),
        "quiet has no per-test lines; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("2 test(s):"),
        "quiet still prints the summary; report:\n{}",
        report.text
    );
}

#[test]
fn color_absent_under_harness_present_when_forced() {
    let d = TmpDir::new();
    let f = d.write("col_test.chz", "test fn a() {\n    assert true\n}\n");
    let plain = run_tests(&f);
    assert!(
        !plain.text.contains("\x1b["),
        "default (color off) must emit no ANSI so the captured harness is stable; report:\n{:?}",
        plain.text
    );
    let colored = run_tests_opts(&f, opts_with(|o| o.color = true));
    assert!(
        colored.text.contains("\x1b[32m"),
        "color:true must green the PASS tag; report:\n{:?}",
        colored.text
    );
}

#[test]
fn c3_after_each_runs_even_on_failure() {
    let d = TmpDir::new();
    // `first` fails; `second` then asserts that after_each STILL ran for `first` (the fixture log
    // proves it), i.e. after_each fires even when the test method faulted.
    let src = "\
struct Suite {
    log: List[str] = []
    fn after_each(self) {
        self.log.push(\"ae\")
    }

    test fn first(self) {
        assert false, \"deliberate\"
    }

    test fn second(self) {
        # after_each ran once for `first` despite its failure.
        assert self.log == [\"ae\"], \"after_each must run on failure\"
    }
}
";
    let f = d.write("ae_test.chz", src);
    let report = run_tests(&f);
    assert!(!report.passed, "first must fail; report:\n{}", report.text);
    assert!(
        report.text.contains("FAIL Suite::first"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("PASS Suite::second"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn after_all_fault_is_reported_as_its_own_error_row() {
    let d = TmpDir::new();
    let f = d.write(
        "aa_test.chz",
        "struct S {\n    fn after_all(self) {\n        panic(\"after_all boom\")\n    }\n\n    \
             test fn one(self) {\n        assert true\n    }\n}\n",
    );
    let report = run_tests(&f);
    assert!(
        !report.passed,
        "a faulting after_all must fail the run; report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("ERROR S::after_all"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("after_all boom"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("1 errored"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn show_output_surfaces_failing_stderr() {
    let d = TmpDir::new();
    let f = d.write(
        "ep_test.chz",
        "import std.io\n\ntest fn boom() {\n    io.eprint(\"diag to stderr\")\n    assert false\n}\n",
    );
    // A failing test's stderr is shown by default, and with the flag too.
    for shown in [
        run_tests(&f),
        run_tests_opts(&f, opts_with(|o| o.show_output = true)),
    ] {
        assert!(
            String::from_utf8_lossy(&shown.stderr_bytes).contains("diag to stderr"),
            "a failing test's captured stderr is shown; stderr_bytes: {:?}",
            shown.stderr_bytes
        );
    }
    // Control: a passing test leaves stderr_bytes empty even under --show-output.
    let ok = d.write(
        "epok_test.chz",
        "import std.io\n\ntest fn ok() {\n    io.eprint(\"quiet\")\n    assert true\n}\n",
    );
    let hidden = run_tests(&ok);
    assert!(
        hidden.stderr_bytes.is_empty(),
        "a PASSing test's stderr is hidden by default; got: {:?}",
        hidden.stderr_bytes
    );
    let passing = run_tests_opts(&ok, opts_with(|o| o.show_output = true));
    assert!(
        String::from_utf8_lossy(&passing.stderr_bytes).contains("quiet"),
        "--show-output shows a PASSing test's stderr; got: {:?}",
        passing.stderr_bytes
    );
}

#[test]
fn json_carries_the_file_level_diagnostic() {
    let d = TmpDir::new();
    let f = d.write(
        "a_test.chz",
        "x: int = \"s\"\n\ntest fn one() {\n    assert true\n}\n",
    );
    let report = run_tests_opts(&f, opts_with(|o| o.json = true));
    assert!(
        report.text.contains("\"file_errors\":[{"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("\"severity\":\"error\""),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("\"line\":1,\"col\":10"),
        "report:\n{}",
        report.text
    );
    assert!(
        report
            .text
            .contains("cannot assign str to variable of type int"),
        "report:\n{}",
        report.text
    );
    assert!(
        report.text.contains("\"file_errors\":1"),
        "totals.file_errors must still count 1; report:\n{}",
        report.text
    );
}

#[test]
fn a_tests_detached_executor_is_joined_and_its_job_fault_stays_in_its_task() {
    // TICKET-289 — an unread job fault leaves the test passing; `t.get()` gives it as `!e`.
    let d = TmpDir::new();
    let f = d.write(
        "f7_test.chz",
        "import Executor from std.concurrency.executor\n\nfn boom() -> int {\n    return [1][9]\n}\n\n\
         test fn t() {\n    ex := Executor.new(1)\n    _ := ex.submit(fn(_): boom())\n}\n\n\
         test fn kept() {\n    ex := Executor.new(1)\n    t := ex.submit(fn(_): boom())\n    ex.shutdown()\n    \
         match t.get() {\n        ?v { assert false, \"value {v}\" }\n        !e { assert e.error().contains(\"index 9 out of bounds (len 1)\") }\n    }\n}\n",
    );
    let report = run_tests(&f);
    assert!(report.passed, "report:\n{}", report.text);
    assert!(report.text.contains("PASS t"), "report:\n{}", report.text);
    assert!(
        report.text.contains("PASS kept"),
        "report:\n{}",
        report.text
    );
}

#[test]
fn an_executor_created_before_the_first_test_is_not_joined_by_it() {
    let d = TmpDir::new();
    let f = d.write(
        "shared_ex_test.chz",
        "import Executor from std.concurrency.executor\n\nex := Executor.new(1)\n\n\
             test fn one() {\n    ex.submit(fn(_) -> int: 1)\n    assert true\n}\n\n\
             test fn two() {\n    ex.submit(fn(_) -> int: 2)\n    assert true\n}\n",
    );
    let report = run_tests(&f);
    assert!(report.passed, "report:\n{}", report.text);
    assert!(
        !report.text.contains("shut-down Executor"),
        "report:\n{}",
        report.text
    );
}

/// [`run_tests_timed_watchdog`] with a `--max-heap` cap too (`0` = OFF).
fn run_tests_halt_watchdog(
    tag: &str,
    path: &std::path::Path,
    timeout_ms: u64,
    max_heap: usize,
) -> (String, bool) {
    let owned = path.to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let opts = opts_with(|o| {
            o.timeout_ms = timeout_ms;
            o.max_heap = max_heap;
            o.show_output = true;
        });
        let r = run_tests_opts(&owned, opts);
        let _ = tx.send((r.text, r.passed));
    });
    match rx.recv_timeout(std::time::Duration::from_secs(10)) {
        Ok(v) => v,
        Err(_) => panic!("{tag}: hung, the hard halt never reached the party"),
    }
}

/// TICKET-289 — a `defer` that meets `--timeout` or `--max-heap` is a hard halt, and no `recover`
/// binds it as its `Err`, whichever route the `recover` takes to bind. `Vm::cleanup_halt` is the
/// one post-drain read every route shares. Routes:
/// - `unwind`: the `defer` is in a callee that panics; the fault unwinds past it to the handler
///   (`finish_fault`, the frames below the `recover`).
/// - `block_panic`: the `defer` is inside the `recover` block, whose body panics (`finish_fault`,
///   the handler's own drain, `DrainCont::Catch`).
/// - `block_try`: the `defer` is inside the `recover` block, whose body ends in a recover-scoped
///   `?` on an `Err` (`stmt.rs`, the inline catch).
/// - `block_clean` (negative): the same `defer`, no fault. It was already correct before the fix.
///
/// Measured on main `11a496c8` (`--timeout=300`): `unwind`, `block_panic` and `block_try` printed
/// `FAIL t ... REACHED after recover`; `block_clean` printed `TIMED-OUT t`. The `time.sleep_ms` is
/// inside the fixture source: it is the cleanup the deadline cuts, not an ordering edge of this
/// test.
#[test]
fn a_hard_halt_in_a_defer_is_never_bound_by_recover_at_every_route() {
    // (halt, the `defer` body, timeout_ms, max_heap, the bucket the report must name)
    let halts: [(&str, &str, u64, usize, &str); 2] = [
        ("timeout", "time.sleep_ms(1000)", 300, 0, "TIMED-OUT t"),
        (
            "max_heap",
            "xs: List[List[int]] = []\nfor i in 0..100000000 {\n    xs.push([i])\n}",
            0,
            1_000_000,
            "OVER-MEMORY t",
        ),
    ];
    let indent = |body: &str, n: usize| -> String {
        body.lines()
            .map(|l| format!("{}{l}\n", " ".repeat(n)))
            .collect()
    };
    let reached = "    assert false, \"REACHED after recover\"\n";
    for (halt, body, timeout_ms, max_heap, bucket) in halts {
        let routes = [
            (
                "unwind",
                format!(
                    "import std.time\nfn owner() {{\n    defer {{\n{}    }}\n    panic(\"own\")\n}}\n\
                     test fn t() {{\n    _ := recover: owner()\n{reached}}}\n",
                    indent(body, 8)
                ),
            ),
            (
                "block_panic",
                format!(
                    "import std.time\ntest fn t() {{\n    _ := recover {{\n        defer {{\n{}        }}\n        panic(\"own\")\n    }}\n{reached}}}\n",
                    indent(body, 12)
                ),
            ),
            (
                "block_try",
                format!(
                    "import std.time\nfn f() -> int!str {{\n    return !\"e\"\n}}\n\
                     test fn t() {{\n    _ := recover {{\n        defer {{\n{}        }}\n        x := f()?\n        print(x)\n    }}\n{reached}}}\n",
                    indent(body, 12)
                ),
            ),
            (
                "block_clean",
                format!(
                    "import std.time\ntest fn t() {{\n    _ := recover {{\n        defer {{\n{}        }}\n        print(1)\n    }}\n{reached}}}\n",
                    indent(body, 12)
                ),
            ),
        ];
        for (route, src) in routes {
            let d = TmpDir::new();
            let f = d.write("recover_halt_test.chz", &src);
            let tag = format!("{halt}/{route}");
            let (text, passed) = run_tests_halt_watchdog(&tag, &f, timeout_ms, max_heap);
            assert!(!passed, "{tag}: report:\n{text}\nsource:\n{src}");
            assert!(
                text.contains(bucket),
                "{tag}: report:\n{text}\nsource:\n{src}"
            );
            assert!(
                !text.contains("REACHED"),
                "{tag}: report:\n{text}\nsource:\n{src}"
            );
            assert!(
                !text.contains("FAIL t"),
                "{tag}: report:\n{text}\nsource:\n{src}"
            );
        }
    }
}

/// The neighbour of the test above: a `defer` that ends before the deadline, with a fault of its
/// own, is an ordinary superseding fault, and `recover` still catches it. Without this cell a
/// fix that rejects every `recover` over a faulting `defer` would pass the test above.
#[test]
fn a_defer_fault_before_the_deadline_is_still_caught_by_recover() {
    let d = TmpDir::new();
    let f = d.write(
        "recover_defer_fault_test.chz",
        "fn owner() {\n    \
                 defer {\n        \
                     panic(\"cleanup\")\n    }\n    \
                 panic(\"own\")\n}\n\
             test fn t() {\n    \
                 r := recover: owner()\n    \
                 match r {\n        \
                     ?_ { assert false, \"no fault\" }\n        \
                     !e { assert e.error() == \"cleanup\" }\n    }\n}\n",
    );
    let (text, passed) = run_tests_timed_watchdog("recover_defer_fault", &f, 5000);
    assert!(passed, "report:\n{text}");
    assert!(text.contains("PASS t"), "report:\n{text}");
}

/// Shared setup output (module top-level code, a suite's fields, `before_all`) goes with the first
/// test row that runs after it; a failed setup's output goes on that failure's row (the file's
/// `ERROR` line, or the suite's first `ERROR` row), as pytest does. One literal golden per row.
#[test]
fn setup_output_goes_to_its_own_row() {
    let d = TmpDir::new();
    let top = "import std.io\nprint(\"module top stdout\")\nio.eprint(\"module top stderr\")\n";
    let init_fault = d.write(
        "init_fault_test.chz",
        &format!("{top}xs := [1]\ny := xs[3]\n\ntest fn first() {{\n    assert true\n}}\n"),
    );
    let ctor_fault = d.write(
        "ctor_fault_test.chz",
        "import std.io\n\nfn mk() -> int {\n    print(\"ctor stdout\")\n    \
             io.eprint(\"ctor stderr\")\n    assert false\n    return 1\n}\n\n\
         struct S1 {\n    n: int = mk()\n    test fn a(self) {\n        assert true\n    }\n}\n\n\
         struct S2 {\n    n: int = 0\n    test fn b(self) {\n        assert false\n    }\n}\n",
    );
    let before_all_fault = d.write(
        "before_all_fault_test.chz",
        "import std.io\n\nstruct S1 {\n    n: int = 0\n    fn before_all(self) {\n        \
             print(\"S1 before_all stdout\")\n        io.eprint(\"S1 before_all stderr\")\n        \
             assert false\n    }\n    fn after_all(self) {\n        print(\"S1 after_all stdout\")\n        \
             io.eprint(\"S1 after_all stderr\")\n    }\n    test fn a(self) {\n        assert true\n    }\n    \
             test fn a2(self) {\n        assert true\n    }\n}\n\n\
         struct S2 {\n    n: int = 0\n    test fn b(self) {\n        print(\"S2 b own\")\n        \
             assert false\n    }\n}\n",
    );
    let ctor_filtered = d.write(
        "ctor_filtered_test.chz",
        "import std.io\n\nfn mk() -> int {\n    print(\"ctor stdout\")\n    \
             io.eprint(\"ctor stderr\")\n    return 1\n}\n\n\
         struct S1 {\n    n: int = mk()\n    test fn a(self) {\n        assert true\n    }\n}\n\n\
         struct S2 {\n    n: int = 0\n    test fn b(self) {\n        print(\"S2 b own\")\n        \
             assert false\n    }\n}\n",
    );
    let init_pass = d.write(
        "init_pass_test.chz",
        &format!(
            "{top}\ntest fn first() {{\n    assert true\n}}\n\ntest fn second() {{\n    assert false\n}}\n"
        ),
    );
    let (p1, p2, p3, p4, p5) = (
        init_fault.display(),
        ctor_fault.display(),
        before_all_fault.display(),
        ctor_filtered.display(),
        init_pass.display(),
    );
    let rows: Vec<(&str, &PathBuf, RunOpts, String, String)> = vec![
        (
            "1 init fails",
            &init_fault,
            RunOpts::default(),
            format!(
                "ERROR {p1}\n  error initializing test module: index 3 out of bounds (len 1) (line 5)\n    \
                 module top stdout\n\n0 test(s): 0 passed, 0 failed, 0 errored, 1 file error(s)\n"
            ),
            format!("--- captured stderr: (module init) ({p1}) ---\nmodule top stderr\n"),
        ),
        (
            "2 ctor fails",
            &ctor_fault,
            RunOpts::default(),
            format!(
                "ERROR S1::a ({p2}:6:5) suite construction failed: assertion failed\n  \
                 at mk (called at {p2}:11:14)\n    ctor stdout\n\
                 FAIL S2::b ({p2}:20:9) assertion failed\n\n\
                 2 test(s): 0 passed, 1 failed, 1 errored\n"
            ),
            format!("--- captured stderr: S1::a ({p2}) ---\nctor stderr\n"),
        ),
        (
            "3 before_all fails",
            &before_all_fault,
            RunOpts::default(),
            format!(
                "ERROR S1::a ({p3}:8:9) before_all failed: assertion failed\n    \
                 S1 before_all stdout\n\
                 ERROR S1::a2 ({p3}:8:9) before_all failed: assertion failed\n\
                 FAIL S2::b ({p3}:26:9) assertion failed\n    S2 b own\n\n\
                 3 test(s): 0 passed, 1 failed, 2 errored\n"
            ),
            format!("--- captured stderr: S1::a ({p3}) ---\nS1 before_all stderr\n"),
        ),
        (
            "4 ctor passes, its suite filtered out",
            &ctor_filtered,
            opts_with(|o| o.filter = Some("b".into())),
            format!(
                "FAIL S2::b ({p4}:20:9) assertion failed\n    S2 b own\n\n\
                 1 test(s): 0 passed, 1 failed, 0 errored (1 filtered out)\n"
            ),
            String::new(),
        ),
        (
            "5 init passes, default",
            &init_pass,
            RunOpts::default(),
            format!(
                "PASS first ({p5})\nFAIL second ({p5}:10:5) assertion failed\n\n\
                 2 test(s): 1 passed, 1 failed, 0 errored\n"
            ),
            String::new(),
        ),
        (
            "5 init passes, --show-output",
            &init_pass,
            opts_with(|o| o.show_output = true),
            format!(
                "PASS first ({p5})\n    module top stdout\n\
                 FAIL second ({p5}:10:5) assertion failed\n\n\
                 2 test(s): 1 passed, 1 failed, 0 errored\n"
            ),
            format!("--- captured stderr: first ({p5}) ---\nmodule top stderr\n"),
        ),
    ];
    let mut misses = Vec::new();
    for (row, file, opts, text, stderr) in rows {
        let report = run_tests_opts(file, opts);
        let got_err = String::from_utf8_lossy(&report.stderr_bytes);
        if report.text != text || got_err != stderr {
            misses.push(format!(
                "row {row}:\n--- want text:\n{text}--- got text:\n{}--- want stderr:\n{stderr}\
                 --- got stderr:\n{got_err}",
                report.text
            ));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}

/// One row reports the `--max-heap` cap once: its first over-memory fault, from any source, in any
/// phase. Every later copy (the reap's drained job, a later phase's stamp) is dropped; any other
/// fault is still an `also` line. One row per shape the seed sweeps found.
#[test]
fn a_row_reports_one_over_memory_per_test() {
    use crate::vm::{RuntimeError, Sourced};
    let d = TmpDir::new();
    let f = d.write("om_test.chz", "test fn t() {}\n");
    let graph = crate::resolver::build_graph(&f).expect("graph");
    let program = crate::compiler::compile_graph(&graph).expect("compile");
    let mut vm = Vm::for_program(Arc::new(program));
    let om = |source, seq| Sourced {
        err: RuntimeError {
            message: "test exceeded --max-heap (8000000 bytes)".into(),
            is_over_memory: true,
            ..RuntimeError::default()
        },
        trace: Vec::new(),
        source,
        seq,
    };
    let boom = |source, seq| Sourced {
        err: RuntimeError {
            message: "daemon boom".into(),
            is_panic: true,
            is_skip: false,
            ..RuntimeError::default()
        },
        trace: Vec::new(),
        source,
        seq,
    };
    let shape = |v: &Verdict| {
        let kind = match v {
            Verdict::Pass => "PASS",
            Verdict::Fail { .. } => "FAIL",
            Verdict::Error { .. } => "ERROR",
            Verdict::OverMemory { .. } => "OVER-MEMORY",
            Verdict::TimedOut { .. } => "TIMEOUT",
            Verdict::Skip { .. } => "SKIP",
            Verdict::Cancelled { .. } => "CANCELLED",
            Verdict::NestedFailed { .. } => "NESTED",
        };
        format!("{kind} {}", verdict_msg(v).unwrap_or(""))
    };
    use FaultSource::{Own, TestDaemon};
    let cap = "test exceeded --max-heap (8000000 bytes)";
    let grid = vec![
        (
            "(a) body own, reap daemon, one stamp",
            vec![
                (Phase::Body, vec![om(Own, 1)]),
                (Phase::Reap, vec![om(TestDaemon, 1)]),
            ],
            format!("OVER-MEMORY {cap}"),
            vec![],
        ),
        (
            "(b) suite: body own, reap daemon, a later stamp",
            vec![
                (Phase::Body, vec![om(Own, 1)]),
                (Phase::Reap, vec![om(TestDaemon, 3)]),
            ],
            format!("OVER-MEMORY {cap}"),
            vec![],
        ),
        (
            "(c) one list: own and daemon, one stamp",
            vec![(Phase::Body, vec![om(Own, 1), om(TestDaemon, 1)])],
            format!("OVER-MEMORY {cap}"),
            vec![],
        ),
        (
            "(d) before_each own, reap daemon",
            vec![
                (Phase::BeforeEach, vec![om(Own, 1)]),
                (Phase::Reap, vec![om(TestDaemon, 2)]),
            ],
            format!("ERROR before_each failed: {cap}"),
            vec![],
        ),
        (
            "(e) control: body own, a daemon panic later",
            vec![
                (Phase::Body, vec![om(Own, 1)]),
                (Phase::Reap, vec![boom(TestDaemon, 2)]),
            ],
            format!("OVER-MEMORY {cap}"),
            vec!["ERROR daemon boom".to_string()],
        ),
    ];
    let fallback = PathBuf::from("om_test.chz");
    let mut misses = Vec::new();
    for (name, phases, verdict, also) in grid {
        let mut row = RowFaults::new();
        for (phase, faults) in phases {
            row.take(&mut vm, faults, phase, &[], &fallback);
        }
        let got_verdict = shape(&row.verdict);
        let got_also: Vec<String> = row.also.iter().map(shape).collect();
        if got_verdict != verdict || got_also != also {
            misses.push(format!(
                "{name}: got {got_verdict:?} also {got_also:?}, want {verdict:?} also {also:?}"
            ));
        }
    }
    assert!(misses.is_empty(), "{}", misses.join("\n"));
}
