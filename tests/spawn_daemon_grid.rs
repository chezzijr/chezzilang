//! The daemon grid: where a `spawn` sits x what happens next x worker count.
//!
//! The rule (Go's `go f()`): a `spawn` directly in a `parallel` block joins at the block's end. A
//! `spawn` anywhere else is a daemon: nothing waits for it, its fault ends the run, its parent's
//! fault does not reach it, and it dies with `main` without running its `defer`s. Each cell is one
//! generated program run through the built binary, judged by a literal stdout, stderr fragments
//! and an exit code. Channels order the events, so a cell does not depend on timing.

#[path = "support/grid_tests.rs"]
#[macro_use]
mod grid_tests;

#[cfg(unix)]
#[path = "support/child_rusage.rs"]
mod child_rusage;

use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

const DEADLOCK: &str = "deadlock: every task is blocked";

/// Every cell's channels. `gate` releases the child, `started` and `done` report back to main, and
/// nobody ever sends on `never`.
const PRELUDE: &str = "gate := Channel[int](1)\nstarted := Channel[int](1)\ndone := Channel[int](1)\nnever := Channel[int](1)\n\n";

/// A child that waits for main, prints, and reports that it finished.
const CHILD_GATED: &str =
    "fn child() {\n    _ := gate.recv()\n    print(\"child done\")\n    done.send(1)\n}\n\n";

/// Main's half of [`CHILD_GATED`]: the child can only finish after main has passed the site.
const MAIN_RELEASES: &str =
    "print(\"after site\")\ngate.send(1)\n_ := done.recv()\nprint(\"end\")\n";

/// Catches the parent's fault at the site and prints it.
const MATCH_RECOVERED: &str =
    "match r {\n    ?_: print(\"no fault\")\n    !e: print(\"recovered: {e.error()}\")\n}\n";

struct Got {
    code: Option<i32>,
    out: String,
    err: String,
}

struct Want {
    out: &'static str,
    err: &'static [&'static str],
    code: i32,
}

/// Runs `chezzi <args> <file>` on `src` at the row's worker count. `timeout` bounds a hung child.
fn exec(args: &[&str], file: &str, src: &str, threads: &str) -> Got {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chz-daemon-{}-{n}", std::process::id()));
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

fn judge(name: &str, src: &str, got: &Got, want: &Want) {
    let err_ok = want.err.iter().all(|f| got.err.contains(f));
    let no_false_deadlock = want.err.contains(&DEADLOCK) || !got.err.contains(DEADLOCK);
    assert!(
        got.code == Some(want.code) && got.out == want.out && err_ok && no_false_deadlock,
        "{name}\nwant code={} stdout={:?} stderr has {:?}\ngot code={:?}\n--stdout--\n{}--stderr--\n{}--program--\n{src}",
        want.code,
        want.out,
        want.err,
        got.code,
        got.out,
        got.err,
    );
}

/// The `spawn` at `indent`, then the parent's fault when the event asks for one.
fn spawn_stmts(indent: usize, parent_faults: bool) -> String {
    let pad = " ".repeat(indent);
    let fault = if parent_faults {
        format!("{pad}panic(\"parent boom\")\n")
    } else {
        String::new()
    };
    format!("{pad}spawn child()\n{fault}")
}

/// The declarations a place needs, and the statements at `pad` that run its `spawn`.
fn place_code(place: &str, indent: usize, parent_faults: bool) -> (String, String) {
    let pad = " ".repeat(indent);
    let stmts = |extra: usize| spawn_stmts(indent + extra, parent_faults);
    let call = format!("{pad}site()\n");
    let body = |at: usize| spawn_stmts(at, parent_faults);
    match place {
        "fn_body" => (format!("fn site() {{\n{}\n}}\n", body(4)), call),
        "closure" => (
            format!(
                "fn site() {{\n    tag := 1\n    fn inner() {{\n        if tag == 1 {{\n{}        }}\n    }}\n    inner()\n}}\n\n",
                body(12)
            ),
            call,
        ),
        "spawn_body" => (
            format!(
                "fn site() {{\n    parallel {{\n        spawn {{\n{}\n        }}\n    }}\n}}\n",
                body(12)
            ),
            call,
        ),
        "defer_body" => (
            format!("fn site() {{\n    defer {{\n{}\n    }}\n}}\n", body(8)),
            call,
        ),
        "module_top" => (String::new(), stmts(0)),
        "helper" => (
            format!("fn helper() {{\n{}\n}}\n", body(4)),
            format!("{pad}parallel {{\n{pad}    helper()\n{pad}}}\n"),
        ),
        "if_for" => (
            String::new(),
            format!(
                "{pad}parallel {{\n{pad}    if true {{\n{pad}        for _i in 0..1 {{\n{}{pad}        }}\n{pad}    }}\n{pad}}}\n",
                stmts(12)
            ),
        ),
        "direct" => (
            String::new(),
            format!("{pad}parallel {{\n{}{pad}}}\n", stmts(4)),
        ),
        other => panic!("unknown place {other}"),
    }
}

/// A `spawn` at this place joins at the end of its `parallel` block.
fn joins(place: &str) -> bool {
    matches!(place, "if_for" | "direct")
}

/// The child, main's statements after the site, and the verdict for one event. A place's `call`
/// is already in `main`.
fn program(place: &str, event: &str) -> (String, Want) {
    // The module's top level has no function to return from: its "return" is main's end.
    let event = if place == "module_top" && event == "returns" {
        "main_ends"
    } else {
        event
    };
    let parent_faults = event == "parent_faults";
    let (decls, call) = place_code(place, if parent_faults { 4 } else { 0 }, parent_faults);
    let site = if parent_faults {
        format!("r := recover {{\n{call}}}\n{MATCH_RECOVERED}")
    } else {
        call
    };
    let (child, tail, want) = if joins(place) {
        match event {
            "returns" => (
                "fn child() {\n    print(\"child done\")\n}\n\n",
                "print(\"after site\")\nprint(\"end\")\n",
                Want {
                    out: "child done\nafter site\nend\n",
                    err: &[],
                    code: 0,
                },
            ),
            "main_ends" => (
                "fn child() {\n    defer: print(\"d\")\n    print(\"child done\")\n}\n\n",
                "print(\"after site\")\n",
                Want {
                    out: "child done\nd\nafter site\n",
                    err: &[],
                    code: 0,
                },
            ),
            "faults" => (
                "fn child() {\n    panic(\"boom\")\n}\n\n",
                "print(\"after site\")\n",
                Want {
                    out: "",
                    err: &["boom"],
                    code: 1,
                },
            ),
            "parent_faults" => (
                "fn child() {\n    _ := gate.recv()\n    print(\"child done\")\n}\n\n",
                "print(\"after site\")\nprint(\"end\")\n",
                Want {
                    out: "recovered: parent boom\nafter site\nend\n",
                    err: &[],
                    code: 0,
                },
            ),
            "deadlock" => (
                "fn child() {\n    _ := never.recv()\n}\n\n",
                "print(\"after site\")\n",
                Want {
                    out: "",
                    err: &[DEADLOCK, "task 1:", "task 2:"],
                    code: 1,
                },
            ),
            other => panic!("unknown event {other}"),
        }
    } else {
        match event {
            "returns" => (
                CHILD_GATED,
                MAIN_RELEASES,
                Want {
                    out: "after site\nchild done\nend\n",
                    err: &[],
                    code: 0,
                },
            ),
            "main_ends" => (
                "fn child() {\n    defer: print(\"d\")\n    started.send(1)\n    _ := gate.recv()\n    print(\"child done\")\n}\n\n",
                "_ := started.recv()\nprint(\"after site\")\n",
                Want {
                    out: "after site\n",
                    err: &[],
                    code: 0,
                },
            ),
            "faults" => (
                "fn child() {\n    _ := gate.recv()\n    panic(\"boom\")\n}\n\n",
                "print(\"after site\")\ngate.send(1)\n_ := never.recv()\nprint(\"unreachable\")\n",
                Want {
                    out: "after site\n",
                    err: &["boom"],
                    code: 1,
                },
            ),
            "parent_faults" => (
                CHILD_GATED,
                MAIN_RELEASES,
                Want {
                    out: "recovered: parent boom\nafter site\nchild done\nend\n",
                    err: &[],
                    code: 0,
                },
            ),
            "deadlock" => (
                "fn child() {\n    started.send(1)\n    _ := never.recv()\n}\n\n",
                "_ := started.recv()\nprint(\"after site\")\n_ := never.recv()\nprint(\"unreachable\")\n",
                Want {
                    out: "after site\n",
                    err: &[DEADLOCK, "task 1:", "task 2:"],
                    code: 1,
                },
            ),
            other => panic!("unknown event {other}"),
        }
    };
    (format!("{PRELUDE}{child}{decls}{site}{tail}"), want)
}

fn cell(place: &str, event: &str, threads: &str) {
    let (src, want) = program(place, event);
    let got = exec(&["run"], "main.chz", &src, threads);
    judge(&format!("{place} x {event} x {threads}"), &src, &got, &want);
}

grid_tests!(PLACES x EVENTS x WORKERS:
    [fn_body, closure, spawn_body, defer_body, module_top, helper, if_for, direct]
    x [returns, main_ends, faults, parent_faults, deadlock]
    x [t1, t2, tdefault]
    => crate::cell);

/// A `spawn` that reports on `done`, at `indent`.
fn task_block(indent: usize) -> String {
    let pad = " ".repeat(indent);
    format!("{pad}spawn {{\n{pad}    print(\"task\")\n{pad}    done.send(1)\n{pad}}}\n")
}

/// A `spawn` inside a `recover` runs wherever the `recover` sits. It is a daemon there, so each
/// program waits for it on `done`.
fn recover_program(name: &str) -> (String, &'static str) {
    let body = match name {
        "in_module" => format!(
            "r := recover {{\n{}    1\n}}\n_ := done.recv()\nmatch r {{\n    ?_: print(\"ok\")\n    !_: print(\"fault\")\n}}\n",
            task_block(4)
        ),
        "in_fn" => format!(
            "fn f() -> int {{\n    r := recover {{\n{}        1\n    }}\n    _ := done.recv()\n    match r {{\n        ?_: print(\"ok\")\n        !_: print(\"fault\")\n    }}\n    return 7\n}}\n\nprint(f())\n",
            task_block(8)
        ),
        "in_field_default" => format!(
            "struct S {{\n    n: ! = recover {{\n{}\n    }}\n}}\ns := S()\n_ := done.recv()\nmatch s.n {{\n    ?_: print(\"ok\")\n    !_: print(\"fault\")\n}}\n",
            task_block(8)
        ),
        "in_closure" => format!(
            "f := fn() -> !: recover {{\n{}\n}}\nr := f()\n_ := done.recv()\nmatch r {{\n    ?_: print(\"ok\")\n    !_: print(\"fault\")\n}}\n",
            task_block(4)
        ),
        "after_caught_fault" => format!(
            "fn f(z: int) {{\n    r := recover {{\n{}        x := 1 / z\n        print(\"{{x}}\")\n    }}\n    _ := done.recv()\n    print(\"r={{r}}\")\n}}\n\nf(0)\n",
            task_block(8)
        ),
        other => panic!("unknown recover program {other}"),
    };
    let want = match name {
        "in_module" | "in_field_default" | "in_closure" => "task\nok\n",
        "in_fn" => "task\nok\n7\n",
        "after_caught_fault" => "task\nr=!division by zero\n",
        other => panic!("unknown recover program {other}"),
    };
    (format!("done := Channel[int](1)\n\n{body}"), want)
}

fn recover_cell(name: &str, threads: &str) {
    let (src, out) = recover_program(name);
    let got = exec(&["run"], "main.chz", &src, threads);
    let want = Want {
        out,
        err: &[],
        code: 0,
    };
    judge(&format!("recover {name} x {threads}"), &src, &got, &want);
}

mod spawn_in_recover {
    grid_tests!(RECOVERS x RECOVER_WORKERS:
        [in_module, in_fn, in_field_default, in_closure, after_caught_fault]
        x [t1, t2, tdefault]
        => crate::recover_cell);
}

const SLEEPER: &str =
    "import std.time\n\nfn g() {\n    time.sleep_ms(400)\n    print(\"child done\")\n}\n\n";

/// One Acceptance program from the plan: its source, how it runs, and the verdict.
fn acceptance(name: &str) -> (String, &'static [&'static str], &'static str, Want) {
    const RUN: &[&str] = &["run"];
    const TEST: &[&str] = &["test", "--show-output"];
    match name {
        "a1_child_outlives_f" => (
            format!("{SLEEPER}fn f() {{\n    spawn g()\n    print(\"f returned\")\n}}\n\nf()\nprint(\"after f\")\n"),
            RUN,
            "main.chz",
            Want { out: "f returned\nafter f\n", err: &[], code: 0 },
        ),
        "a2_main_outlives_child" => (
            "import std.time\n\nfn g() {\n    time.sleep_ms(100)\n    print(\"child done\")\n}\n\nfn f() {\n    spawn g()\n    print(\"f returned\")\n}\n\nf()\nprint(\"after f\")\ntime.sleep_ms(1200)\nprint(\"main end\")\n".to_string(),
            RUN,
            "main.chz",
            Want { out: "f returned\nafter f\nchild done\nmain end\n", err: &[], code: 0 },
        ),
        "a3_parallel_joins" => (
            format!("{SLEEPER}parallel {{\n    spawn g()\n}}\nprint(\"after parallel\")\n"),
            RUN,
            "main.chz",
            Want { out: "child done\nafter parallel\n", err: &[], code: 0 },
        ),
        "a4_helper_does_not_join" => (
            format!("{SLEEPER}fn helper() {{\n    spawn g()\n}}\n\nparallel {{\n    helper()\n}}\nprint(\"after parallel\")\n"),
            RUN,
            "main.chz",
            Want { out: "after parallel\n", err: &[], code: 0 },
        ),
        "a5_daemon_fault_ends_run" => (
            "import std.time\n\nfn boomer() {\n    time.sleep_ms(200)\n    panic(\"boom\")\n}\n\nfn start() {\n    spawn boomer()\n}\n\nstart()\nprint(\"started\")\ntime.sleep_ms(3000)\nprint(\"unreachable\")\n".to_string(),
            RUN,
            "main.chz",
            Want { out: "started\n", err: &["boom"], code: 1 },
        ),
        "a6_defer_skipped_at_main_end" => (
            "import std.time\n\nstarted := Channel[int](1)\n\nfn g() {\n    defer: print(\"d\")\n    started.send(1)\n    time.sleep_ms(3000)\n}\n\nfn start() {\n    spawn g()\n}\n\nstart()\n_ := started.recv()\nprint(\"main end\")\n".to_string(),
            RUN,
            "main.chz",
            Want { out: "main end\n", err: &[], code: 0 },
        ),
        "a6_parked_daemon_no_deadlock" => (
            "never := Channel[int](1)\nstarted := Channel[int](1)\n\nfn g() {\n    started.send(1)\n    _ := never.recv()\n}\n\nfn start() {\n    spawn g()\n}\n\nstart()\n_ := started.recv()\nprint(\"main end\")\n".to_string(),
            RUN,
            "main.chz",
            Want { out: "main end\n", err: &[], code: 0 },
        ),
        "a7_deadlock_lists_both" => (
            "never := Channel[int](1)\nother := Channel[int](1)\nstarted := Channel[int](1)\n\nfn g() {\n    started.send(1)\n    _ := other.recv()\n}\n\nfn start() {\n    spawn g()\n}\n\nstart()\n_ := started.recv()\nprint(\"blocked\")\n_ := never.recv()\nprint(\"unreachable\")\n".to_string(),
            RUN,
            "main.chz",
            Want { out: "blocked\n", err: &[DEADLOCK, "task 1:", "task 2:"], code: 1 },
        ),
        "a7_pool_job_does_not_hold_exit" => (
            // Go's exit rule: nothing waits for a pool that was not shut down, so `main`'s end
            // kills the worker and the 200 ms job never prints. The idiom is `defer ex.shutdown()`.
            "import Executor from std.concurrency.executor\nimport std.time\n\nfn job() {\n    time.sleep_ms(200)\n    print(\"job done\")\n}\n\nex := Executor.new(1)\n_ := ex.submit(fn(_): job())\nprint(\"main end\")\n".to_string(),
            RUN,
            "main.chz",
            Want { out: "main end\n", err: &[], code: 0 },
        ),
        "a8_test_daemon_ends_with_test" => (
            // `--show-output` hides a passing test's output, so the daemon also leaves a mark that
            // test B reads: it must have ended with test A, before its 50 ms sleep was over.
            "import std.time\n\nleaked := Channel[int](1)\n\nfn leak() {\n    time.sleep_ms(50)\n    print(\"leaked line\")\n    leaked.send(1)\n}\n\ntest fn a_leaks() {\n    spawn leak()\n}\n\ntest fn b_sleeps() {\n    time.sleep_ms(120)\n    assert leaked.len() == 0, \"A's daemon outlived test A\"\n}\n".to_string(),
            TEST,
            "daemon_test.chz",
            Want { out: "", err: &[], code: 0 },
        ),
        "a8_module_daemon_serves_tests" => (
            "reqs := Channel[int](1)\nresps := Channel[int](1)\n\nfn server() {\n    for v in reqs {\n        resps.send(v + 1)\n    }\n}\n\nspawn server()\n\nfn ask(n: int) -> int {\n    reqs.send(n)\n    v := resps.recv() else: panic(\"closed\")\n    return v\n}\n\ntest fn first() {\n    assert ask(1) == 2, \"served\"\n}\n\ntest fn second() {\n    assert ask(10) == 11, \"served\"\n}\n".to_string(),
            TEST,
            "server_test.chz",
            Want { out: "", err: &[], code: 0 },
        ),
        other => panic!("unknown acceptance program {other}"),
    }
}

fn accept(name: &str, threads: &str) {
    let (src, args, file, want) = acceptance(name);
    let got = exec(args, file, &src, threads);
    if args[0] == "test" {
        // A test run's stdout carries timings and paths, so it is judged by its summary line.
        let label = format!("{name} x {threads}");
        assert!(
            got.code == Some(want.code)
                && got.out.contains("2 passed, 0 failed, 0 errored")
                && !got.out.contains("leaked line")
                && !got.err.contains("leaked line"),
            "{label}\ngot code={:?}\n--stdout--\n{}--stderr--\n{}--program--\n{src}",
            got.code,
            got.out,
            got.err,
        );
    } else {
        judge(&format!("{name} x {threads}"), &src, &got, &want);
    }
}

mod acceptance_programs {
    grid_tests!(PROGRAMS x THREADS:
        [
            a1_child_outlives_f,
            a2_main_outlives_child,
            a3_parallel_joins,
            a4_helper_does_not_join,
            a5_daemon_fault_ends_run,
            a6_defer_skipped_at_main_end,
            a6_parked_daemon_no_deadlock,
            a7_deadlock_lists_both,
            a7_pool_job_does_not_hold_exit,
            a8_test_daemon_ends_with_test,
            a8_module_daemon_serves_tests,
        ]
        x [t1, t2, tdefault]
        => crate::accept);
}

/// A test file's module-level server daemon, its client and a channel nobody sends to.
macro_rules! server_file {
    () => {
        "reqs := Channel[int](1)\nresps := Channel[int](1)\nnever := Channel[int](1)\n\nfn server() {\n    for v in reqs {\n        resps.send(v + 1)\n    }\n}\n\nspawn server()\n\nfn ask(n: int) -> int {\n    reqs.send(n)\n    v := resps.recv() else: panic(\"closed\")\n    return v\n}\n\n"
    };
}

/// A file whose module-level daemon faults in its first test, before a free test and a suite
/// method could run.
const NOT_RUN_FILE: &str = "trigger := Channel[int](1)\nnever := Channel[int](1)\n\nfn server() {\n    _ := trigger.recv()\n    panic(\"server boom\")\n}\n\nspawn server()\n\ntest fn a_triggers() {\n    trigger.send(1)\n    _ := never.recv()\n}\n\ntest fn b_not_run() {\n    assert true, \"unreachable\"\n}\n\nstruct S {\n    n: int = 0\n    test fn c_not_run(self) {\n        assert true, \"unreachable\"\n    }\n}\n";

/// One `chezzi test` file whose daemon faults: its source, the lines the report must hold and the
/// lines it must not. Test A parks forever, so only the fault can end it.
fn test_fault_program(
    name: &str,
) -> (
    &'static str,
    &'static [&'static str],
    &'static [&'static str],
) {
    match name {
        // A test's daemon fails that test alone: the file's server still answers test B.
        "own_daemon_spares_file_daemon" => (
            "reqs := Channel[int](1)\nresps := Channel[int](1)\nnever := Channel[int](1)\n\nfn server() {\n    for v in reqs {\n        resps.send(v + 1)\n    }\n}\n\nspawn server()\n\nfn boom() {\n    panic(\"daemon boom\")\n}\n\ntest fn a_daemon_faults() {\n    spawn boom()\n    _ := never.recv()\n}\n\ntest fn b_uses_server() {\n    reqs.send(10)\n    v := resps.recv() else: panic(\"closed\")\n    assert v == 11, \"served\"\n}\n",
            &[
                "ERROR a_daemon_faults",
                "daemon boom",
                "PASS b_uses_server",
                "1 passed, 0 failed, 1 errored",
            ],
            &["deadlock"],
        ),
        // A file-level daemon's fault ends the file: test B starts no run and gets no verdict.
        "file_daemon_ends_file" => (
            "trigger := Channel[int](1)\nnever := Channel[int](1)\n\nfn server() {\n    _ := trigger.recv()\n    panic(\"server boom\")\n}\n\nspawn server()\n\ntest fn a_triggers() {\n    trigger.send(1)\n    _ := never.recv()\n}\n\ntest fn b_must_not_run() {\n    assert true, \"unreachable\"\n}\n",
            &["ERROR a_triggers", "server boom"],
            &[
                "deadlock",
                "PASS b_must_not_run",
                "FAIL b_must_not_run",
                "ERROR b_must_not_run",
            ],
        ),
        // A deadlock fails its test alone. The report lists the file's parked server, which lives.
        "own_deadlock_spares_file_daemon" => (
            concat!(
                server_file!(),
                "test fn a_deadlocks() {\n    _ := never.recv()\n}\n\n",
                "test fn b_uses_server() {\n    assert ask(10) == 11, \"served\"\n}\n",
            ),
            &[
                // The error sits at the test's own wait: the test's tasks come before the file's.
                "ERROR a_deadlocks (fault_test.chz:20:10)",
                DEADLOCK,
                "task 1: recv() on an empty channel at fault_test.chz:20:10",
                "task 2: recv() on an empty channel at fault_test.chz:6:14",
                "at server",
                "PASS b_uses_server",
                "1 passed, 0 failed, 1 errored",
            ],
            &["ERROR b_uses_server"],
        ),
        // The test's own parked daemon ends with it and is listed with the rest.
        "own_deadlock_with_test_daemon" => (
            concat!(
                server_file!(),
                "up := Channel[int](1)\n\n",
                "fn stuck() {\n    up.send(1)\n    _ := never.recv()\n}\n\n",
                "test fn a_deadlocks() {\n    spawn stuck()\n    _ := up.recv()\n    _ := never.recv()\n}\n\n",
                "test fn b_uses_server() {\n    assert ask(10) == 11, \"served\"\n}\n",
            ),
            &[
                "ERROR a_deadlocks",
                DEADLOCK,
                "at server",
                "at stuck",
                "task 3:",
                "PASS b_uses_server",
                "1 passed, 0 failed, 1 errored",
            ],
            &["ERROR b_uses_server"],
        ),
        // A verdict does not stay latched: a second deadlock is its own, and the server survives both.
        "two_deadlocks_then_server" => (
            concat!(
                server_file!(),
                "test fn a_deadlocks() {\n    _ := never.recv()\n}\n\n",
                "test fn b_deadlocks() {\n    _ := never.recv()\n}\n\n",
                "test fn c_uses_server() {\n    assert ask(10) == 11, \"served\"\n}\n",
            ),
            &[
                "ERROR a_deadlocks",
                "ERROR b_deadlocks",
                DEADLOCK,
                "PASS c_uses_server",
                "1 passed, 0 failed, 2 errored",
            ],
            &["ERROR c_uses_server"],
        ),
        // The file ends right after a test's verdict, with the file's server still parked.
        "last_test_deadlocks" => (
            concat!(
                server_file!(),
                "test fn a_uses_server() {\n    assert ask(1) == 2, \"served\"\n}\n\n",
                "test fn z_deadlocks() {\n    _ := never.recv()\n}\n",
            ),
            &[
                "PASS a_uses_server",
                "ERROR z_deadlocks",
                DEADLOCK,
                "at server",
                "1 passed, 0 failed, 1 errored",
            ],
            &["alive or awake", "(executor job)"],
        ),
        // A body daemon's fault while `after_each` runs is the verdict, and the hook's own deadlock is
        // listed under it: the fault cancelled the body's server, so the hook's send has no receiver.
        "after_each_failure_keeps_daemon_fault" => (
            "import std.time\n\nstruct S {\n    req: Channel[int] = Channel[int](0)\n    test fn body(self) {\n        req := self.req\n        spawn {\n            for v in req {\n                print(\"server got {v}\")\n            }\n        }\n        spawn {\n            _ := time.timer(50).recv()\n            panic(\"late daemon boom\")\n        }\n    }\n    fn after_each(self) {\n        print(\"after_each start\")\n        _ := time.timer(200).recv()\n        self.req.send(1)\n        print(\"after_each CLEANUP DONE\")\n    }\n}\n",
            &[
                "ERROR S::body (fault_test.chz:14:13) late daemon boom",
                "  also ERROR (fault_test.chz:20:9) after_each failed: deadlock: every task is blocked",
                "0 passed, 0 failed, 1 errored",
            ],
            &[],
        ),
        // A daemon's fault while the test ends cuts none of `after_each`'s own `Executor` jobs.
        "after_each_jobs_run_through_daemon_fault" => (
            "import std.time\nimport Executor from std.concurrency.executor\n\nfn slow_cleanup() -> int {\n    time.sleep_ms(300)\n    print(\"job cleanup done\")\n    return 7\n}\n\nstruct S {\n    n: int = 0\n    test fn body(self) {\n        spawn {\n            _ := time.timer(50).recv()\n            panic(\"late daemon boom\")\n        }\n    }\n    fn after_each(self) {\n        print(\"after_each start\")\n        ex := Executor.new(1)\n        t := ex.submit(fn(_): slow_cleanup())\n        r := t.get()\n        print(\"after_each got {r}\")\n        print(\"after_each CLEANUP DONE\")\n    }\n}\n",
            &[
                "ERROR S::body",
                "late daemon boom",
                "after_each got 7",
                "after_each CLEANUP DONE",
                "job cleanup done",
            ],
            &["cancelled"],
        ),
        // The tests a file daemon's fault stopped are counted, free tests and suite methods alike.
        "file_daemon_counts_not_run" => (
            NOT_RUN_FILE,
            &[
                "ERROR a_triggers",
                "server boom",
                "1 test(s): 0 passed, 0 failed, 1 errored (2 not run: a file daemon faulted)",
            ],
            &["b_not_run", "c_not_run"],
        ),
        other => panic!("unknown test-fault program {other}"),
    }
}

fn test_fault_cell(name: &str, threads: &str) {
    let (src, has, lacks) = test_fault_program(name);
    let got = exec(&["test", "--show-output"], "fault_test.chz", src, threads);
    let report = format!("{}{}", got.out, got.err);
    assert!(
        got.code == Some(1)
            && has.iter().all(|l| report.contains(l))
            && !lacks.iter().any(|l| report.contains(l)),
        "{name} x {threads}\nmust have {has:?}\nmust lack {lacks:?}\ngot code={:?}\n--report--\n{report}--program--\n{src}",
        got.code,
    );
}

mod test_daemon_fault {
    grid_tests!(FAULTS x FAULT_WORKERS:
        [
            own_daemon_spares_file_daemon,
            file_daemon_ends_file,
            own_deadlock_spares_file_daemon,
            own_deadlock_with_test_daemon,
            two_deadlocks_then_server,
            last_test_deadlocks,
            after_each_failure_keeps_daemon_fault,
            after_each_jobs_run_through_daemon_fault,
            file_daemon_counts_not_run,
        ]
        x [t1, t2, tdefault]
        => crate::test_fault_cell);
}

/// The JSON totals carry the count of tests a file daemon's fault stopped.
#[test]
fn json_totals_count_not_run() {
    let got = exec(
        &["test", "--errors=json"],
        "fault_test.chz",
        NOT_RUN_FILE,
        "t2",
    );
    assert!(
        got.code == Some(1)
            && got.out.contains("\"errored\":1,")
            && got.out.contains("\"not_run\":2,"),
        "code={:?}\n{}{}",
        got.code,
        got.out,
        got.err,
    );
}

/// After a file daemon's fault, a test `-k` drops counts as filtered out even when no loop reached
/// it.
#[test]
fn json_counts_filtered_after_file_end() {
    let src = "trigger := Channel[int](1)\nnever := Channel[int](1)\n\nfn server() {\n    _ := trigger.recv()\n    panic(\"server boom\")\n}\n\nspawn server()\n\ntest fn t_a() {\n    trigger.send(1)\n    _ := never.recv()\n}\n\ntest fn t_b() {\n    assert true, \"x\"\n}\n\ntest fn other_c() {\n    assert true, \"x\"\n}\n\nstruct S {\n    n: int = 0\n    test fn other_d(self) {\n        assert true, \"x\"\n    }\n    test fn t_e(self) {\n        assert true, \"x\"\n    }\n}\n";
    let got = exec(
        &["test", "--errors=json", "-k", "t_"],
        "fault_test.chz",
        src,
        "t2",
    );
    assert!(
        got.out.contains("\"filtered_out\":2,\"not_run\":2,"),
        "code={:?}\n{}{}",
        got.code,
        got.out,
        got.err,
    );
}

const CHURN_JOB: &str = "fn job(done: Channel[int]) {\n    done.send(1)\n}\n\n";

/// A body that starts `n` short daemons, at most 64 of them alive at once.
fn churn_body(n: usize) -> String {
    format!(
        "    done := Channel[int](64)\n    for _ in 0..64 {{\n        spawn job(done)\n    }}\n    for _ in 0..{n} {{\n        _ := done.recv()\n        spawn job(done)\n    }}\n"
    )
}

/// The lowest peak RSS of three runs of `n` short daemons, so one noisy run cannot fail the test.
#[cfg(unix)]
fn churn_rss(n: usize) -> i64 {
    let dir = std::env::temp_dir().join(format!("chz-daemon-rss-{}-{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("main.chz");
    let body = churn_body(n);
    std::fs::write(
        &path,
        format!("{CHURN_JOB}fn main() {{\n{body}    print(\"ok\")\n}}\n\nmain()\n"),
    )
    .expect("write program");
    let rss = (0..3)
        .map(|_| {
            let (kb, status, out) =
                child_rusage::run_max_rss(&["run", path.to_str().unwrap()], "2");
            assert!(status.success() && out == "ok\n", "{n}: {status:?} {out:?}");
            kb
        })
        .min()
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    rss
}

/// A long-running server starts daemons forever, so a finished one must leave nothing behind.
#[cfg(unix)]
#[test]
fn a_finished_daemon_keeps_no_memory() {
    let small = churn_rss(100_000);
    let big = churn_rss(400_000);
    assert!(
        big * 10 <= small * 11,
        "peak RSS grew with the daemon count: {small} KiB at 100k, {big} KiB at 400k"
    );
}

/// A finished daemon is not charged to `--max-heap`: 200k of them fit a cap their slots would pass.
#[test]
fn a_finished_daemon_is_not_charged_to_the_heap_cap() {
    let body = churn_body(200_000);
    let src = format!("{CHURN_JOB}test fn many_daemons() {{\n{body}\n}}");
    for threads in ["t1", "t2", "tdefault"] {
        let got = exec(
            &["test", "--max-heap=8000000"],
            "churn_test.chz",
            &src,
            threads,
        );
        assert!(
            got.code == Some(0) && got.out.contains("PASS many_daemons"),
            "{threads}: code={:?}\n{}{}",
            got.code,
            got.out,
            got.err,
        );
    }
}

/// What a finished daemon printed outlives its slot: the next daemon reuses the slot, and a test's
/// captured output still holds every line, in print order.
#[test]
fn a_reused_slot_keeps_the_output_of_the_daemon_before_it() {
    const SRC: &str = "fn say(i: int, done: Channel[int]) {\n    print(\"line {i}\")\n    done.send(1)\n}\n\ntest fn a_prints() {\n    done := Channel[int](1)\n    for i in 0..3 {\n        spawn say(i, done)\n        _ := done.recv()\n    }\n    assert false, \"show\"\n}\n";
    for threads in ["t1", "t2", "tdefault"] {
        let got = exec(&["test", "--show-output"], "print_test.chz", SRC, threads);
        assert!(
            got.code == Some(1) && got.out.contains("    line 0\n    line 1\n    line 2\n"),
            "{threads}: code={:?}\n{}{}",
            got.code,
            got.out,
            got.err,
        );
    }
}

/// A print that ran before a test ended is in that test's output, whatever became of the task that
/// made it: every task below is still alive then. A reader that waits for the task's end drops it.
#[test]
fn a_live_tasks_print_is_in_the_tests_output() {
    const HEAD: &str = "import std.os\ndone := Channel[int]()\nnever := Channel[int]()\nfn work(s: str) {\n    print(s)\n    done.send(1)\n    _ := never.recv()\n}\nfn nested() {\n    parallel {\n        spawn work(\"nested\")\n    }\n}\n";
    let cases = [
        (
            "direct",
            "test fn a() {\n    spawn work(\"direct\")\n    _ := done.recv()\n    assert false, \"show\"\n}\n",
        ),
        (
            "nested",
            "test fn a() {\n    spawn nested()\n    _ := done.recv()\n    assert false, \"show\"\n}\n",
        ),
        (
            "exit",
            "test fn a() {\n    spawn work(\"exit\")\n    _ := done.recv()\n    os.exit(3)\n}\n",
        ),
        (
            "top",
            "spawn work(\"top\")\n_ := done.recv()\ntest fn a() {\n    assert false, \"show\"\n}\n",
        ),
        (
            "file",
            "go := Channel[int]()\nfn serve() {\n    _ := go.recv()\n    work(\"file\")\n}\nspawn serve()\ntest fn a() {\n    go.send(1)\n    _ := done.recv()\n    assert false, \"show\"\n}\n",
        ),
    ];
    let mut red = Vec::new();
    for (line, body) in cases {
        for threads in ["t1", "t2", "tdefault"] {
            let src = format!("{HEAD}{body}");
            let got = exec(&["test", "--show-output"], "live_test.chz", &src, threads);
            if got.out.lines().filter(|l| l.trim() == line).count() != 1 {
                red.push(format!("{line} {threads}: {}{}", got.out, got.err));
            }
        }
    }
    assert!(red.is_empty(), "{}", red.join("\n"));
}

/// `--max-heap` counts what a daemon printed while it still runs: nothing takes that output before the
/// group ends. The tasks of a `parallel` in a daemon print into the same buffer.
#[test]
fn a_live_daemons_output_trips_the_heap_cap() {
    let mut red = Vec::new();
    for call in ["flood()", "parallel {\n        spawn flood()\n    }"] {
        let src = format!(
            "line := \"x\".repeat(100000)\nfn flood() {{\n    for _ in 0..200 {{\n        print(line)\n    }}\n    print(\"PAST THE CAP\")\n}}\nfn run(done: Channel[int]) {{\n    {call}\n    done.send(1)\n}}\ntest fn a() {{\n    done := Channel[int]()\n    spawn run(done)\n    _ := done.recv()\n}}\n"
        );
        for threads in ["t1", "t2", "tdefault"] {
            let args = ["test", "--show-output", "--max-heap=8000000"];
            let got = exec(&args, "cap_test.chz", &src, threads);
            if !got.out.contains("exceeded --max-heap") || got.out.contains("PAST THE CAP") {
                let end = got.out.len().saturating_sub(300);
                red.push(format!(
                    "{call} {threads}: {:?} {}",
                    got.code,
                    &got.out[end..]
                ));
            }
        }
    }
    assert!(red.is_empty(), "{}", red.join("\n"));
}

/// What a file daemon printed during a suite hook is on that hook's row, also when the hook fails.
#[test]
fn a_hooks_daemon_prints_on_the_hooks_row() {
    const SRC: &str = "done := Channel[int]()\nnever := Channel[int]()\nfn work(s: str) {\n    print(s)\n    done.send(1)\n    _ := never.recv()\n}\nstruct S {\n    fn HOOK(self) {\n        spawn work(\"from daemon\")\n        _ := done.recv()\n        assert false, \"hook\"\n    }\n    test fn a(self) {\n    }\n}\nstruct T {\n    test fn b(self) {\n        assert false, \"later\"\n    }\n}\n";
    let mut red = Vec::new();
    for hook in ["before_all", "after_all"] {
        for threads in ["t1", "t2", "tdefault"] {
            let src = SRC.replace("HOOK", hook);
            let got = exec(&["test", "--show-output"], "hook_test.chz", &src, threads);
            let (line, later) = (got.out.find("from daemon"), got.out.find("T::b"));
            if line.is_none() || later.is_none() || line > later {
                red.push(format!("{hook} {threads}: {}{}", got.out, got.err));
            }
        }
    }
    assert!(red.is_empty(), "{}", red.join("\n"));
}

/// The `--max-heap` abort of one daemon's prints stops its siblings, and their `defer`s still print
/// everything, also while `after_each` runs.
#[test]
fn a_flooded_groups_defers_print_to_the_end() {
    const SRC: &str = "gate := Channel[int](1)\nline := \"x\".repeat(100000)\nfn flood() {\n    for _ in 0..200 {\n        print(line)\n    }\n}\nfn cleanup() {\n    _ := gate.recv()\n    print(\"closing\")\n    print(\"closed\")\n}\nfn parked(ready: Channel[int], never: Channel[int]) {\n    defer cleanup()\n    ready.send(1)\n    _ := never.recv()\n}\nstruct S {\n    fn after_each(self) {\n        gate.send(1)\n    }\n    test fn a(self) {\n        ready := Channel[int]()\n        never := Channel[int]()\n        spawn parked(ready, never)\n        _ := ready.recv()\n        spawn flood()\n        _ := never.recv()\n    }\n}\n";
    for threads in ["t1", "t2", "tdefault"] {
        let args = ["test", "--show-output", "--max-heap=8000000"];
        let got = exec(&args, "defer_test.chz", SRC, threads);
        let seen = |want: &str| got.out.lines().any(|l| l.trim() == want);
        assert!(
            got.out.contains("exceeded --max-heap") && seen("closing") && seen("closed"),
            "{threads}: code={:?} closing={} closed={} {}",
            got.code,
            seen("closing"),
            seen("closed"),
            got.err,
        );
    }
}
