//! `chezzi test` over `test "name" { }` blocks: nested tests, cleanups, `skip`, names and filters.
//! `super::*` is `test_runner`.

use super::*;
use crate::test_support::TmpDir;

/// The report of one test file that holds `src`.
fn report_of(src: &str) -> TestReport {
    report_with(src, RunOpts::default())
}

fn report_with(src: &str, opts: RunOpts) -> TestReport {
    let d = TmpDir::new();
    let f = d.write("blocks_test.chz", src);
    run_tests_opts(&f, opts)
}

/// The report's lines with the temp directory cut out of each site.
fn lines(report: &TestReport) -> Vec<String> {
    let site = |line: &str| match line.find("blocks_test.chz") {
        Some(file) => {
            let dir = line[..file].rfind(['(', ' ']).map_or(0, |at| at + 1);
            format!("{}{}", &line[..dir], &line[file..])
        }
        None => line.to_string(),
    };
    report
        .text
        .lines()
        .map(site)
        .filter(|l| !l.is_empty())
        .collect()
}

#[test]
fn a_failed_nested_test_fails_the_outer_one_and_the_next_still_runs() {
    let report = report_of(
        "test \"users\" {\n    test \"first\" {\n        assert 1 == 2\n    }\n    test \"second\" {\n        assert true\n    }\n    print(\"after\")\n}\n",
    );
    assert!(!report.passed, "{}", report.text);
    assert_eq!(
        lines(&report),
        [
            "FAIL users (blocks_test.chz) 1 nested test did not pass",
            "    after",
            "  FAIL first (blocks_test.chz:3:9) assertion failed: 1 == 2",
            "  PASS second (blocks_test.chz)",
            "3 test(s): 1 passed, 2 failed, 0 errored",
        ],
        "{}",
        report.text
    );
}

#[test]
fn a_test_in_a_loop_is_one_row_per_case() {
    let report = report_of(
        "test \"cases\" {\n    for x in [1, 2, 3] {\n        test \"case {x}\" {\n            assert x != 2\n        }\n    }\n}\n",
    );
    assert_eq!(
        lines(&report)[1..4],
        [
            "  PASS case 1 (blocks_test.chz)",
            "  FAIL case 2 (blocks_test.chz:4:13) assertion failed: 2 != 2",
            "  PASS case 3 (blocks_test.chz)",
        ],
        "{}",
        report.text
    );
}

#[test]
fn a_cleanup_runs_after_the_defers_and_the_last_one_first() {
    let report = report_of(
        "import cleanup from std.testing\n\nfn open() {\n    cleanup(fn(): print(\"cleanup 1\"))\n    cleanup(fn(): print(\"cleanup 2\"))\n}\n\ntest \"a\" {\n    open()\n    defer print(\"defer\")\n    assert false\n}\n\ntest \"b\" {\n    test \"nested\" {\n        open()\n        defer print(\"defer\")\n        assert false\n    }\n    print(\"b goes on\")\n}\n",
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz:11:5) assertion failed: false",
            "    defer",
            "    cleanup 2",
            "    cleanup 1",
            "FAIL b (blocks_test.chz) 1 nested test did not pass",
            "    b goes on",
            "  FAIL nested (blocks_test.chz:18:9) assertion failed: false",
            "      defer",
            "      cleanup 2",
            "      cleanup 1",
            "3 test(s): 0 passed, 3 failed, 0 errored",
        ],
        "{}",
        report.text
    );
}

#[test]
fn a_skipped_test_says_why_and_does_not_fail_the_run() {
    let report = report_of(
        "import skip from std.testing\n\ntest \"top\" {\n    skip(\"needs docker\")\n}\n\ntest \"outer\" {\n    test \"backup\" {\n        skip(\"no disk\")\n    }\n}\n",
    );
    assert!(report.passed, "{}", report.text);
    assert_eq!(
        lines(&report),
        [
            "SKIP top (blocks_test.chz) needs docker",
            "PASS outer (blocks_test.chz)",
            "  SKIP backup (blocks_test.chz) no disk",
            "3 test(s): 1 passed, 0 failed, 0 errored, 2 skipped",
        ],
        "{}",
        report.text
    );
}

#[test]
fn a_name_written_twice_at_one_level_is_a_compile_error() {
    for (src, line) in [
        ("test \"a\" {\n}\ntest \"a\" {\n}\n", 3),
        (
            "test \"o\" {\n    test \"a\" {\n    }\n    test \"a\" {\n    }\n}\n",
            4,
        ),
    ] {
        let report = report_of(src);
        assert!(!report.passed);
        assert!(
            report.text.contains(&format!("blocks_test.chz:{line}:"))
                && report.text.contains(
                    "two tests at one level are named \"a\": give each test its own name"
                ),
            "{}",
            report.text
        );
    }
}

#[test]
fn a_name_is_one_plain_line() {
    for (src, want) in [
        ("test \"\" {\n}\n", "a test name must not be empty"),
        ("test \"a\\nb\" {\n}\n", "a test name must be one line"),
        (
            "x := 1\ntest \"a {x}\" {\n}\n",
            "the name of a top-level test must be a plain string, without `{ }`",
        ),
        (
            "test {\n}\n",
            "a test needs a name in quotes: write `test \"name\" { }`",
        ),
    ] {
        let report = report_of(src);
        assert!(report.text.contains(want), "{src}\n{}", report.text);
    }
}

#[test]
fn a_test_inside_a_spawn_is_a_compile_error() {
    let report = report_of(
        "test \"a\" {\n    parallel {\n        spawn {\n            test \"b\" {\n            }\n        }\n    }\n}\n",
    );
    assert!(
        report.text.contains("blocks_test.chz:4:13")
            && report.text.contains("put the test in a `parallel` block"),
        "{}",
        report.text
    );
}

/// The other places a `test` must not stand, and what a body must not do.
#[test]
fn a_test_in_a_wrong_place_is_a_compile_error() {
    let place =
        "a `test` goes at the top level of a file or directly in the body of another `test`";
    for (src, want) in [
        (
            "fn f() {\n    test \"x\" { }\n}\ntest \"a\" { f() }\n",
            place,
        ),
        (
            "test \"a\" {\n    f := fn() {\n        test \"x\" { }\n    }\n    f()\n}\n",
            place,
        ),
        ("if true {\n    test \"x\" { }\n}\n", place),
        (
            "test \"a\" {\n    defer {\n        test \"x\" { }\n    }\n}\n",
            "it runs when the test around it has ended",
        ),
        ("test \"a\" { return 5 }\n", "a test returns no value"),
        (
            "test \"a\" {\n    test \"b\" { return 5 }\n}\n",
            "a test returns no value",
        ),
        (
            "fn f() -> int!: !\"x\"\ntest \"a\" {\n    test \"b\" { print(f()?) }\n}\n",
            "a test has no caller to propagate to with `?`",
        ),
        (
            "test \"a\" {\n    test \"b\" { yield 5 }\n}\n",
            "`yield` can only appear inside a generator function",
        ),
    ] {
        let report = report_of(src);
        assert!(report.text.contains(want), "{src}\n{}", report.text);
    }
}

#[test]
fn a_test_and_a_function_may_have_one_name() {
    let report = report_of("fn add() -> int: 1\ntest \"add\" { assert add() == 1 }\n");
    assert_eq!(lines(&report)[0], "PASS add (blocks_test.chz)");
}

#[test]
fn a_test_nests_in_a_nested_test_and_writes_to_outer_variables() {
    let report = report_of(
        "test \"a\" {\n    n := 0\n    test \"b\" {\n        n += 1\n        test \"c\" {\n            n += 1\n            defer print(\"defer of c\")\n            if n == 2 { return }\n            assert false\n        }\n    }\n    assert n == 2\n    r := recover {\n        test \"d\" { panic(\"boom\") }\n        print(\"d is done\")\n    }\n    r.unwrap()\n}\n",
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 1 nested test did not pass",
            "    d is done",
            "  PASS b (blocks_test.chz)",
            "    PASS c (blocks_test.chz)",
            "  ERROR d (blocks_test.chz:14:20) boom",
            "4 test(s): 2 passed, 1 failed, 1 errored",
        ],
        "{}",
        report.text
    );
}

#[test]
fn a_name_built_at_run_time_must_be_new_and_one_line() {
    let report = report_of(
        "test \"a\" {\n    for x in [\"b\", \"b\", \"\", \"c\\nd\"] {\n        test \"{x}\" { }\n    }\n}\n",
    );
    assert_eq!(
        lines(&report)[1..5],
        [
            "  PASS b (blocks_test.chz)",
            "  ERROR b (blocks_test.chz:3:9) two tests at one level are named \"b\": give each test its own name",
            "  ERROR \"\" (blocks_test.chz:3:9) a test name must not be empty",
            "  ERROR \"c\\nd\" (blocks_test.chz:3:9) a test name must be one line",
        ],
        "{}",
        report.text
    );
}

/// `skip` ends the test its task belongs to, below a `recover` and from a child task too; a nested
/// failure outlives the skip of the test around it.
#[test]
fn no_recover_and_no_task_stops_a_skip() {
    let report = report_of(
        "import cleanup, skip from std.testing\n\nfn needs() {\n    skip(\"no docker\")\n}\n\ntest \"a\" {\n    test \"below a recover\" {\n        defer print(\"defer\")\n        cleanup(fn(): print(\"cleanup\"))\n        r := recover { needs() }\n        print(\"not here {r}\")\n    }\n    test \"in a task\" {\n        parallel { spawn needs() }\n    }\n    test \"bad\" { assert false }\n    r := recover { needs() }\n    print(\"not here {r}\")\n}\n",
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 1 nested test did not pass",
            "  SKIP below a recover (blocks_test.chz) no docker",
            "  SKIP in a task (blocks_test.chz) no docker",
            "  FAIL bad (blocks_test.chz:17:18) assertion failed: false",
            "4 test(s): 0 passed, 2 failed, 0 errored, 2 skipped",
        ],
        "{}",
        report.text
    );
}

/// A `skip` in a `defer` hides no fault: the test keeps the one it had. With no fault, or one a
/// `recover` takes, in this task or around it, the test is skipped.
#[test]
fn a_skip_in_a_defer_hides_no_fault() {
    let opts = RunOpts {
        timeout_ms: 300,
        ..RunOpts::default()
    };
    let cut = "TIMED-OUT t (blocks_test.chz) test exceeded --timeout (300ms)";
    for (body, want) in [
        (
            "defer skip(\"x\")\nassert false, \"real\"",
            "FAIL t (blocks_test.chz:14:1) assertion failed: real",
        ),
        (
            "defer skip(\"x\")\nr := recover { boom() }\nboom()",
            "ERROR t (blocks_test.chz:4:13) real",
        ),
        (
            "defer {\n    needs()\n}\nboom()",
            "ERROR t (blocks_test.chz:4:13) real",
        ),
        ("late_skip()", "ERROR t (blocks_test.chz:4:13) real"),
        (
            "defer skip(\"x\")\ndefer boom()",
            "ERROR t (blocks_test.chz:4:13) real",
        ),
        (
            "if true {\n    defer skip(\"x\")\n    defer boom()\n}",
            "ERROR t (blocks_test.chz:4:13) real",
        ),
        (
            "defer skip(\"x\")\nxs := [1].map(fn(x) -> int {\n    defer skip(\"y\")\n    boom()\n    return x\n})",
            "ERROR t (blocks_test.chz:4:13) real",
        ),
        (
            "defer skip(\"x\")\nparallel {\n    defer skip(\"y\")\n    boom()\n}",
            "ERROR t (blocks_test.chz:4:13) real",
        ),
        (
            "parallel {\n    spawn late_skip()\n}",
            "ERROR t (blocks_test.chz:4:13) real",
        ),
        ("defer skip(\"x\")\nwhile true { }", cut),
        ("defer skip(\"x\")\nsleep_ms(5000)", cut),
        ("defer skip(\"x\")", "SKIP t (blocks_test.chz) x"),
        (
            "defer skip(\"x\")\nskip(\"first\")",
            "SKIP t (blocks_test.chz) x",
        ),
        (
            "r := recover { late_skip() }\nassert false, \"not here {r}\"",
            "SKIP t (blocks_test.chz) x",
        ),
        (
            "r := recover {\n    defer skip(\"x\")\n    boom()\n}\nassert false, \"not here {r}\"",
            "SKIP t (blocks_test.chz) x",
        ),
        (
            "r := recover {\n    defer skip(\"x\")\n    defer boom()\n    boom()\n}\nassert false",
            "SKIP t (blocks_test.chz) x",
        ),
        (
            "r := recover {\n    defer late_skip()\n    boom()\n}\nassert false",
            "SKIP t (blocks_test.chz) x",
        ),
        (
            "r := recover {\n    defer boom()\n    defer skip(\"x\")\n    boom()\n}\nassert false",
            "SKIP t (blocks_test.chz) x",
        ),
        (
            "r := recover {\n    parallel { spawn late_skip() }\n}\nassert false",
            "SKIP t (blocks_test.chz) x",
        ),
        (
            "r := recover {\n    parallel {\n        defer skip(\"x\")\n        defer boom()\n        boom()\n    }\n}\nassert false",
            "SKIP t (blocks_test.chz) x",
        ),
    ] {
        // Line 13 is the first line of the body.
        let src = format!(
            "import sleep_ms from std.time\nimport skip from std.testing\n\nfn boom() {{ panic(\"real\") }}\nfn needs() {{ skip(\"x\") }}\nfn late_skip() {{\n    defer needs()\n    boom()\n}}\n\n\ntest \"t\" {{\n{body}\n}}\n"
        );
        let report = report_with(&src, opts.clone());
        assert_eq!(lines(&report)[0], want, "{body}\n{}", report.text);
    }
    let nested = report_of(
        "import skip from std.testing\n\ntest \"o\" {\n    r := recover {\n        test \"n\" {\n            defer skip(\"x\")\n            assert false, \"real\"\n        }\n    }\n}\n",
    );
    assert_eq!(
        lines(&nested),
        [
            "FAIL o (blocks_test.chz) 1 nested test did not pass",
            "  FAIL n (blocks_test.chz:7:13) assertion failed: real",
            "2 test(s): 0 passed, 2 failed, 0 errored",
        ],
        "{}",
        nested.text
    );
}

#[test]
fn each_cleanup_runs_and_a_fault_in_one_is_reported() {
    let report = report_of(
        "import cleanup, skip from std.testing\n\ntest \"a\" {\n    test \"b\" {\n        cleanup(fn(): print(\"first\"))\n        cleanup(fn(): panic(\"two\"))\n        cleanup(fn(): panic(\"three\"))\n        assert false\n    }\n    test \"c\" { cleanup(fn(): panic(\"only\")) }\n    test \"d\" {\n        cleanup(fn(): skip(\"late\"))\n        skip(\"early\")\n    }\n    parallel {\n        spawn cleanup(fn(): print(\"from a task\"))\n    }\n    cleanup(fn(): panic(\"top\"))\n}\n",
    );
    assert_eq!(
        lines(&report),
        [
            "ERROR a (blocks_test.chz:18:19) cleanup failed: top",
            "    from a task",
            "  FAIL b (blocks_test.chz:8:9) assertion failed: false",
            "    also ERROR (blocks_test.chz:7:23) cleanup failed: three",
            "    also ERROR (blocks_test.chz:6:23) cleanup failed: two",
            "      first",
            "  ERROR c (blocks_test.chz:10:30) cleanup failed: only",
            "  ERROR d (blocks_test.chz:12:23) cleanup failed: skip() came too late: the body of the test \"d\" has ended",
            "4 test(s): 0 passed, 1 failed, 3 errored",
        ],
        "{}",
        report.text
    );
}

#[test]
fn a_cleanup_or_a_skip_outside_a_test_faults() {
    for call in ["cleanup(fn(): print(1))", "skip(\"x\")"] {
        let name = &call[..call.find('(').unwrap()];
        let report = report_of(&format!(
            "import {name} from std.testing\n{call}\ntest \"a\" {{ }}\n"
        ));
        assert!(
            report
                .text
                .contains(&format!("{name}() was called outside a test")),
            "{}",
            report.text
        );
    }
}

#[test]
fn a_temp_dir_lives_as_long_as_its_test() {
    let report = report_of(
        "import std.fs\nimport make_temp_dir from std.testing\n\ntest \"a\" {\n    dirs: List[str] = []\n    test \"b\" {\n        d := make_temp_dir()\n        fs.append_file(d.join(\"x\"), \"hi\").unwrap()\n        dirs.push(d.str())\n        test \"c\" { assert fs.is_dir(d) }\n    }\n    assert not fs.exists(dirs[0])\n}\n",
    );
    assert!(report.passed, "{}", report.text);
}

/// Each test has its own `--timeout`: a cut nested test runs its `defer`s and cleanups, each
/// cleanup has the time again, and what nested tests take is not the outer test's time.
#[test]
fn a_timeout_cuts_one_test() {
    let opts = RunOpts {
        timeout_ms: 300,
        ..RunOpts::default()
    };
    let report = report_with(
        "import std.time\nimport cleanup from std.testing\n\ntest \"a\" {\n    test \"spin\" {\n        cleanup(fn(): print(\"cleanup\"))\n        defer print(\"defer\")\n        r := recover {\n            while true { }\n        }\n        print(\"not here {r}\")\n    }\n    test \"sleep\" {\n        cleanup(fn(): time.sleep_ms(5000))\n        time.sleep_ms(5000)\n    }\n    test \"tasks\" {\n        parallel {\n            spawn time.sleep_ms(5000)\n            spawn {\n                while true { }\n            }\n        }\n    }\n    test \"one\" { time.sleep_ms(200) }\n    test \"two\" { time.sleep_ms(200) }\n    print(\"goes on\")\n}\n",
        opts,
    );
    let cut = "test exceeded --timeout (300ms)";
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 3 nested tests did not pass".to_string(),
            "    goes on".to_string(),
            format!("  TIMED-OUT spin (blocks_test.chz) {cut}"),
            "      defer".to_string(),
            "      cleanup".to_string(),
            format!("  TIMED-OUT sleep (blocks_test.chz) {cut}"),
            format!("    also ERROR (blocks_test.chz:14:23) cleanup failed: {cut}"),
            format!("  TIMED-OUT tasks (blocks_test.chz) {cut}"),
            "  PASS one (blocks_test.chz)".to_string(),
            "  PASS two (blocks_test.chz)".to_string(),
            "6 test(s): 2 passed, 1 failed, 0 errored, 3 timed out".to_string(),
        ],
        "{}",
        report.text
    );
}

/// Under `--timeout`, a wait on a `timer(ms)` that outlives its test's time ends that test only. A
/// timer nobody waits on any more ends nothing.
#[test]
fn a_timer_under_a_timeout_ends_only_the_test_that_waits_on_it() {
    let opts = RunOpts {
        timeout_ms: 400,
        ..RunOpts::default()
    };
    let cut = "test exceeded --timeout (400ms)";
    let table: [(&str, &str, Vec<String>); 5] = [
        (
            "a `wait` that got its answer, then more tests than one timeout",
            "test \"suite\" {\n    test \"reply\" {\n        c := Channel[int](1)\n        spawn {\n            sleep_ms(20)\n            c.send(1)\n        }\n        wait {\n            v := c.recv() { assert v.unwrap() == 1 }\n            _ := timer(5000).recv() { assert false, \"no reply\" }\n        }\n    }\n    test \"s1\" { sleep_ms(200) }\n    test \"s2\" { sleep_ms(250) }\n    test \"s3\" { sleep_ms(200) }\n}\n",
            vec![
                "PASS suite (blocks_test.chz)".into(),
                "  PASS reply (blocks_test.chz)".into(),
                "  PASS s1 (blocks_test.chz)".into(),
                "  PASS s2 (blocks_test.chz)".into(),
                "  PASS s3 (blocks_test.chz)".into(),
                "5 test(s): 5 passed, 0 failed, 0 errored".into(),
            ],
        ),
        (
            "a test cut in its `recv`, and one cut in its `wait`",
            "test \"suite\" {\n    test \"slow recv\" { _ := timer(5000).recv() }\n    test \"slow wait\" {\n        wait {\n            _ := timer(5000).recv() { }\n        }\n    }\n    test \"s1\" { sleep_ms(20) }\n}\n",
            vec![
                "FAIL suite (blocks_test.chz) 2 nested tests did not pass".into(),
                format!("  TIMED-OUT slow recv (blocks_test.chz) {cut}"),
                format!("  TIMED-OUT slow wait (blocks_test.chz) {cut}"),
                "  PASS s1 (blocks_test.chz)".into(),
                "4 test(s): 1 passed, 1 failed, 0 errored, 2 timed out".into(),
            ],
        ),
        (
            "a task that waits beside a test, while the clock of the test around both stands still",
            "test \"outer\" {\n    done := Channel[int](2)\n    parallel {\n        spawn {\n            _ := timer(900).recv()\n            done.send(1)\n        }\n        spawn {\n            wait {\n                _ := timer(900).recv() { done.send(1) }\n            }\n        }\n        test \"group\" {\n            for i in 0..6 {\n                test \"n {i}\" { sleep_ms(200) }\n            }\n        }\n    }\n    assert done.len() == 2\n}\n",
            [
                "PASS outer (blocks_test.chz)".into(),
                "  PASS group (blocks_test.chz)".into(),
            ]
            .into_iter()
            .chain((0..6).map(|i| format!("    PASS n {i} (blocks_test.chz)")))
            .chain(["8 test(s): 8 passed, 0 failed, 0 errored".into()])
            .collect(),
        ),
        (
            "the clock goes on after the nested test, and then cuts the task",
            "test \"outer\" {\n    parallel {\n        spawn { _ := timer(9000).recv() }\n        test \"n\" { sleep_ms(200) }\n    }\n}\ntest \"after\" { assert true }\n",
            vec![
                format!("TIMED-OUT outer (blocks_test.chz) {cut}"),
                "  PASS n (blocks_test.chz)".into(),
                "PASS after (blocks_test.chz)".into(),
                "3 test(s): 2 passed, 0 failed, 0 errored, 1 timed out".into(),
            ],
        ),
        (
            "one timer that two tests wait on, the first of them in vain",
            "t := timer(600)\ntest \"early\" { _ := t.recv() }\ntest \"late\" {\n    _ := t.recv()\n    _ := t.recv()\n}\n",
            vec![
                format!("TIMED-OUT early (blocks_test.chz) {cut}"),
                "PASS late (blocks_test.chz)".into(),
                "2 test(s): 1 passed, 0 failed, 0 errored, 1 timed out".into(),
            ],
        ),
    ];
    for (what, src, want) in table {
        let src = format!("import sleep_ms, timer from std.time\n\n{src}");
        let report = report_with(&src, opts.clone());
        assert_eq!(lines(&report), want, "{what}\n{}", report.text);
    }
}

/// What ends the test around a nested one leaves the nested one `CANCELLED`, and its cleanups
/// still run.
#[test]
fn a_nested_test_cut_by_the_end_of_its_outer_one_is_cancelled() {
    let report = report_with(
        r#"import std.os
import cleanup from std.testing

up := Channel[int]()
never := Channel[int]()
go := Channel[int]()

test "exit" {
    test "cut" {
        cleanup(fn(): print("cleanup"))
        os.exit(3)
    }
}
test "deadlock" {
    test "cut" {
        cleanup(fn(): print("cleanup"))
        c := Channel[int]()
        r := recover { c.recv() }
        print("not here {r}")
    }
}
test "heap" {
    test "cut" {
        cleanup(fn(): print("cleanup"))
        xs: List[str] = []
        while true { xs.push("x".repeat(100_000)) }
    }
}
test "sibling" {
    parallel {
        spawn {
            _ := up.recv()
            _ := go.recv()
            panic("kid")
        }
        test "cut" {
            cleanup(fn(): print("cleanup"))
            up.send(1)
            _ := never.recv()
        }
        parallel { test "ends" { } }
        go.send(1)
    }
}
test "last" { }
"#,
        RunOpts {
            max_heap: 8_000_000,
            ..RunOpts::default()
        },
    );
    let rows = lines(&report);
    let cut = "  CANCELLED cut (blocks_test.chz) cancelled before it ended";
    let heads = [
        "ERROR exit ",
        "ERROR deadlock ",
        "OVER-MEMORY heap ",
        "ERROR sibling ",
    ];
    for head in heads {
        let at = rows.iter().position(|r| r.starts_with(head));
        let at = at.unwrap_or_else(|| panic!("{head}\n{}", report.text));
        let end = rows[at..].iter().position(|r| r == cut);
        let end = end.unwrap_or_else(|| panic!("{head}\n{}", report.text));
        assert_eq!(rows[at + end - 1], "    cleanup", "{}", report.text);
    }
    assert_eq!(
        rows[rows.len() - 2..],
        [
            "PASS last (blocks_test.chz)",
            "10 test(s): 2 passed, 0 failed, 3 errored, 1 over-memory, 4 cancelled",
        ],
        "{}",
        report.text
    );
}

/// A fault of a child task of a nested test is that test's own, and so is a `parallel` of tests.
#[test]
fn a_child_fault_stays_in_the_nested_test() {
    let report = report_of(
        r#"never := Channel[int]()

test "a" {
    test "b" {
        parallel {
            spawn { panic("kid") }
            spawn { _ := never.recv() }
        }
    }
    test "c" {
        parallel {
            test "d" { assert false }
            test "e" { }
        }
    }
    test "f" { }
}
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 2 nested tests did not pass",
            "  ERROR b (blocks_test.chz:6:21) kid",
            "    at <spawned task> (called at blocks_test.chz:6:13)",
            "  FAIL c (blocks_test.chz) 1 nested test did not pass",
            "    FAIL d (blocks_test.chz:12:24) assertion failed: false",
            "    PASS e (blocks_test.chz)",
            "  PASS f (blocks_test.chz)",
            "6 test(s): 2 passed, 3 failed, 1 errored",
        ],
        "{}",
        report.text
    );
}

/// Three tests with nested ones, two failures and one skip, for the option tests.
const MIXED: &str = "import skip from std.testing\n\ntest \"alpha\" {\n    test \"one\" { }\n    test \"two\" { assert false }\n    test \"three\" { test \"leaf\" { } }\n}\ntest \"beta\" {\n    for i in [1, 2] {\n        test \"case {i}\" { }\n    }\n}\ntest \"gamma\" { skip(\"why\") }\n";

/// The filter reads joined names. A test whose nested names cannot match does not run; `beta` runs
/// for each filter, because a name built at run time may be any.
#[test]
fn a_filter_matches_joined_names() {
    for (filter, want) in [
        (
            "leaf",
            &[
                "PASS alpha (blocks_test.chz)",
                "  PASS three (blocks_test.chz)",
                "    PASS leaf (blocks_test.chz)",
                "3 test(s): 3 passed, 0 failed, 0 errored (6 filtered out)",
            ][..],
        ),
        (
            "case 2",
            &[
                "PASS beta (blocks_test.chz)",
                "  PASS case 2 (blocks_test.chz)",
                "2 test(s): 2 passed, 0 failed, 0 errored (3 filtered out)",
            ],
        ),
        (
            "alpha > three > leaf",
            &[
                "PASS alpha (blocks_test.chz)",
                "  PASS three (blocks_test.chz)",
                "    PASS leaf (blocks_test.chz)",
                "3 test(s): 3 passed, 0 failed, 0 errored (6 filtered out)",
            ],
        ),
        (
            "nothing",
            &[
                "0 test(s): 0 passed, 0 failed, 0 errored (5 filtered out) — no tests matched 'nothing'",
            ],
        ),
    ] {
        let opts = RunOpts {
            filter: Some(filter.to_string()),
            ..RunOpts::default()
        };
        let report = report_with(MIXED, opts);
        assert_eq!(lines(&report), want, "{filter}\n{}", report.text);
    }
}

#[test]
fn fail_fast_stops_nested_tests_and_a_skip_stops_nothing() {
    let opts = RunOpts {
        fail_fast: true,
        ..RunOpts::default()
    };
    let report = report_with(MIXED, opts.clone());
    assert_eq!(
        lines(&report),
        [
            "FAIL alpha (blocks_test.chz) 1 nested test did not pass",
            "  PASS one (blocks_test.chz)",
            "  FAIL two (blocks_test.chz:5:18) assertion failed: false",
            "3 test(s): 1 passed, 2 failed, 0 errored",
        ],
        "{}",
        report.text
    );
    let skips = "import skip from std.testing\n\ntest \"a\" { skip(\"x\") }\ntest \"b\" { }\n";
    let report = report_with(skips, opts);
    assert_eq!(
        lines(&report)[1],
        "PASS b (blocks_test.chz)",
        "{}",
        report.text
    );
}

#[test]
fn json_and_quiet_show_nested_and_skipped_tests() {
    let json = RunOpts {
        json: true,
        ..RunOpts::default()
    };
    let text = report_with(MIXED, json).text;
    for part in [
        "\"name\":\"alpha > three > leaf\"",
        "\"name\":\"alpha\",",
        "\"status\":\"fail\",\"message\":\"1 nested test did not pass\"",
        "\"status\":\"skipped\",\"message\":\"why\"",
        "\"skipped\":1,\"cancelled\":0",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    let quiet = RunOpts {
        verbosity: Verbosity::Quiet,
        ..RunOpts::default()
    };
    let report = report_with(MIXED, quiet);
    assert_eq!(report.text.lines().next(), Some("F.F.....S"));
}

/// The tests of a `parallel` block run at the same time: two that wait for each other both go on. The
/// block waits for each, whatever one of them does. The report has the order of the source, each test's text under its own row.
#[test]
fn tests_in_a_parallel_block_run_at_the_same_time() {
    let report = report_of(
        r#"test "a" {
    one := Channel[int]()
    two := Channel[int]()
    parallel {
        test "first" {
            one.send(1)
            _ := two.recv()
        }
        test "early" {
            print("early")
            assert false
        }
        test "last" {
            print("last 1")
            _ := one.recv()
            two.send(1)
            print("last 2")
            assert false
        }
    }
    print("after")
}
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 2 nested tests did not pass",
            "    after",
            "  PASS first (blocks_test.chz)",
            "  FAIL early (blocks_test.chz:11:13) assertion failed: false",
            "      early",
            "  FAIL last (blocks_test.chz:18:13) assertion failed: false",
            "      last 1",
            "      last 2",
            "4 test(s): 1 passed, 3 failed, 0 errored",
        ],
        "{}",
        report.text
    );
}

/// A failed, a skipped and a cut test leave the ones beside them alone: each ends by itself.
#[test]
fn a_failed_parallel_test_cancels_no_other() {
    let report = report_with(
        "import std.time\nimport skip from std.testing\n\ntest \"a\" {\n    parallel {\n        test \"asleep\" {\n            time.sleep_ms(300)\n        }\n        test \"fails\" { assert false }\n        test \"faults\" { panic(\"boom\") }\n        test \"skips\" { skip(\"why\") }\n        test \"spins\" {\n            defer print(\"defer\")\n            while true { }\n        }\n    }\n}\n",
        RunOpts {
            timeout_ms: 1000,
            ..RunOpts::default()
        },
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 3 nested tests did not pass",
            "  PASS asleep (blocks_test.chz)",
            "  FAIL fails (blocks_test.chz:9:24) assertion failed: false",
            "  ERROR faults (blocks_test.chz:10:25) boom",
            "  SKIP skips (blocks_test.chz) why",
            "  TIMED-OUT spins (blocks_test.chz) test exceeded --timeout (1000ms)",
            "      defer",
            "6 test(s): 1 passed, 2 failed, 1 errored, 1 timed out, 1 skipped",
        ],
        "{}",
        report.text
    );
}

/// `if`, `match`, `while` and a nested `parallel` are still the block; a test in it runs its own
/// nested tests in order. A name is looked up among the siblings that run too.
#[test]
fn parallel_tests_nest_and_have_their_own_names() {
    let report = report_of(
        "import std.time\nimport cleanup from std.testing\n\ntest \"a\" {\n    parallel {\n        test \"p\" {\n            test \"x\" {\n                cleanup(fn(): print(\"cleanup x\"))\n                time.sleep_ms(30)\n                assert false\n            }\n            test \"y\" { }\n            print(\"p goes on\")\n            assert false\n        }\n        test \"q\" {\n            cleanup(fn(): print(\"cleanup q\"))\n            parallel {\n                test \"r\" {\n                    cleanup(fn(): print(\"cleanup r\"))\n                    time.sleep_ms(20)\n                    assert false\n                }\n                test \"s\" { time.sleep_ms(10) }\n            }\n            print(\"q goes on\")\n            assert false\n        }\n        if true { test \"in if\" { } }\n        match 3 {\n            3 { test \"in match\" { assert false } }\n            _ { }\n        }\n        k := 0\n        while k < 2 {\n            test \"w {k}\" { }\n            k += 1\n        }\n        parallel { test \"deeper\" { } }\n        test \"w 1\" { }\n    }\n}\n",
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 4 nested tests did not pass",
            "  FAIL p (blocks_test.chz:14:13) assertion failed: false",
            "      p goes on",
            "    FAIL x (blocks_test.chz:10:17) assertion failed: false",
            "        cleanup x",
            "    PASS y (blocks_test.chz)",
            "  FAIL q (blocks_test.chz:27:13) assertion failed: false",
            "      q goes on",
            "      cleanup q",
            "    FAIL r (blocks_test.chz:22:21) assertion failed: false",
            "        cleanup r",
            "    PASS s (blocks_test.chz)",
            "  PASS in if (blocks_test.chz)",
            "  FAIL in match (blocks_test.chz:31:35) assertion failed: false",
            "  PASS w 0 (blocks_test.chz)",
            "  PASS w 1 (blocks_test.chz)",
            "  PASS deeper (blocks_test.chz)",
            "  ERROR w 1 (blocks_test.chz:40:9) two tests at one level are named \"w 1\": give each test its own name",
            "13 test(s): 6 passed, 6 failed, 1 errored",
        ],
        "{}",
        report.text
    );
}

/// A fault of a plain `spawn` in the block, or of the block's own code, cancels the tests that run;
/// their `defer`s and cleanups run, and the fault is the outer test's to catch.
#[test]
fn a_fault_beside_parallel_tests_cancels_them() {
    let report = report_of(
        r#"import cleanup from std.testing

up := Channel[int]()
never := Channel[int]()
go := Channel[int]()

test "spawn" {
    r := recover {
        parallel {
            test "cut" {
                cleanup(fn(): print("cleanup"))
                defer print("defer")
                print("text")
                up.send(1)
                _ := never.recv()
            }
            spawn {
                _ := up.recv()
                _ := go.recv()
                panic("kid")
            }
            parallel { test "bad" { assert false } }
            go.send(1)
        }
    }
    print("caught {r}")
}
test "own" {
    parallel {
        test "cut" {
            defer print("defer")
            up.send(1)
            _ := never.recv()
        }
        _ := up.recv()
        assert false
    }
}
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL spawn (blocks_test.chz) 2 nested tests did not pass",
            "    caught !kid",
            "    cleanup",
            "  CANCELLED cut (blocks_test.chz) cancelled before it ended",
            "      text",
            "      defer",
            "  FAIL bad (blocks_test.chz:22:37) assertion failed: false",
            "FAIL own (blocks_test.chz:36:9) assertion failed: false",
            "  CANCELLED cut (blocks_test.chz) cancelled before it ended",
            "      defer",
            "5 test(s): 0 passed, 3 failed, 0 errored, 2 cancelled",
        ],
        "{}",
        report.text
    );
}

/// `--fail-fast` ends the parallel tests that run and starts no other. A plain task beside them, and
/// the test around the one that failed, go on.
#[test]
fn fail_fast_cancels_parallel_tests() {
    let report = report_with(
        r#"import cleanup from std.testing

up := Channel[int]()
never := Channel[int]()
go := Channel[int]()

test "a" {
    parallel {
        test "cut" {
            cleanup(fn(): print("cleanup"))
            defer print("defer")
            up.send(1)
            _ := never.recv()
        }
        test "around" {
            _ := up.recv()
            test "bad" { assert false }
            test "never" { }
            print("goes on")
            go.send(1)
        }
        spawn {
            _ := go.recv()
            print("task")
        }
    }
    print("after")
    test "never" { }
}
test "never" { }
"#,
        RunOpts {
            fail_fast: true,
            ..RunOpts::default()
        },
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 2 nested tests did not pass",
            "    task",
            "    after",
            "    cleanup",
            "  CANCELLED cut (blocks_test.chz) another test failed, and --fail-fast is on",
            "      defer",
            "  FAIL around (blocks_test.chz) 1 nested test did not pass",
            "      goes on",
            "    FAIL bad (blocks_test.chz:17:26) assertion failed: false",
            "4 test(s): 0 passed, 3 failed, 0 errored, 1 cancelled",
        ],
        "{}",
        report.text
    );
}

/// `os.exit` in one ends them all; what each printed is under its own row.
#[test]
fn an_exit_in_a_parallel_test_ends_all() {
    let report = report_of(
        r#"import std.os
import cleanup from std.testing

up := Channel[int]()
never := Channel[int]()

test "a" {
    parallel {
        test "sleeps" {
            cleanup(fn(): print("cleanup of sleeps"))
            print("sleeps")
            up.send(1)
            _ := never.recv()
        }
        test "exits" {
            _ := up.recv()
            cleanup(fn(): print("cleanup of exits"))
            print("exits")
            os.exit(3)
        }
    }
}
test "b" { }
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "ERROR a (blocks_test.chz:1:1) exit",
            "    cleanup of exits",
            "    cleanup of sleeps",
            "  CANCELLED sleeps (blocks_test.chz) cancelled before it ended",
            "      sleeps",
            "  CANCELLED exits (blocks_test.chz) cancelled before it ended",
            "      exits",
            "PASS b (blocks_test.chz)",
            "4 test(s): 1 passed, 0 failed, 1 errored, 2 cancelled",
        ],
        "{}",
        report.text
    );
}

/// Parallel tests that wait for each other are a deadlock of the test around them, once every task
/// is blocked. The report lists each wait, a cleanup or not.
#[test]
fn parallel_tests_can_deadlock() {
    let report = report_of(
        r#"import cleanup from std.testing

test "a" {
    c := Channel[int]()
    parallel {
        test "one" {
            cleanup(fn(): print("cleanup"))
            print("one")
            _ := c.recv()
        }
        test "two" {
            _ := c.recv()
        }
        test "ends" { }
    }
}
test "b" { }
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "ERROR a (blocks_test.chz:5:5) deadlock: every task is blocked",
            "  task 1: waiting for a nursery join at blocks_test.chz:5:5",
            "  task 2: recv() on an empty channel at blocks_test.chz:9:18",
            "  task 3: recv() on an empty channel at blocks_test.chz:12:18",
            "    cleanup",
            "  CANCELLED one (blocks_test.chz) cancelled before it ended",
            "      one",
            "  CANCELLED two (blocks_test.chz) cancelled before it ended",
            "  PASS ends (blocks_test.chz)",
            "PASS b (blocks_test.chz)",
            "5 test(s): 2 passed, 0 failed, 1 errored, 2 cancelled",
        ],
        "{}",
        report.text
    );
}

/// A daemon ends with the test that started it, nested or not, and prints under its row.
#[test]
fn a_daemon_of_a_nested_test_ends_with_it() {
    let report = report_of(
        r#"up := Channel[int]()
never := Channel[int]()

fn serve(name: str, on: List[str]) {
    on.push(name)
    defer {
        print("{name} stops")
        on.pop()
    }
    print("{name} starts")
    up.send(1)
    _ := never.recv()
}

test "a" {
    on: List[str] = []
    test "in order" {
        spawn serve("s", on)
        _ := up.recv()
        assert on.len() == 0
    }
    assert on.len() == 0
    parallel {
        for i in 1..3 {
            test "p {i}" {
                mine: List[str] = []
                spawn serve("p {i}", mine)
                _ := up.recv()
                assert false
            }
        }
    }
    r := recover {
        parallel {
            test "cut" {
                spawn serve("c", [])
                _ := never.recv()
            }
            spawn {
                _ := up.recv()
                panic("kid")
            }
        }
    }
    spawn serve("own", [])
    _ := up.recv()
    r.unwrap()
}
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "ERROR a (std/prelude.chz:788:13) unwrap: kid",
            "  at unwrap (called at blocks_test.chz:47:5)",
            "    own starts",
            "    own stops",
            "  FAIL in order (blocks_test.chz:20:9) assertion failed: 1 == 0",
            "      s starts",
            "      s stops",
            "  FAIL p 1 (blocks_test.chz:29:17) assertion failed: false",
            "      p 1 starts",
            "      p 1 stops",
            "  FAIL p 2 (blocks_test.chz:29:17) assertion failed: false",
            "      p 2 starts",
            "      p 2 stops",
            "  CANCELLED cut (blocks_test.chz) cancelled before it ended",
            "      c starts",
            "      c stops",
            "5 test(s): 0 passed, 3 failed, 1 errored, 1 cancelled",
        ],
        "{}",
        report.text
    );
}

/// The clock of a test stands still while nested ones run, for its waiting tasks too, and by the wall
/// time, not by the sum. A task that hangs is still cut once they ended, and so is a daemon that does
/// not end with its nested test.
#[test]
fn the_clock_of_a_test_stops_while_parallel_ones_run() {
    let report = report_with(
        "import std.time\n\ntest \"waits\" {\n    c := Channel[int]()\n    parallel {\n        for i in 0..4 {\n            test \"t {i}\" {\n                time.sleep_ms(400)\n                test \"in\" { time.sleep_ms(500) }\n                c.send(i)\n            }\n        }\n        spawn { _ := c.recv() }\n        spawn time.sleep_ms(850)\n        spawn {\n            for _ in 0..500 { time.sleep_ms(1) }\n        }\n    }\n    time.sleep_ms(400)\n}\ntest \"hangs\" {\n    parallel {\n        spawn { while true { } }\n        spawn time.sleep_ms(5000)\n        for i in 0..10 {\n            test \"t {i}\" { time.sleep_ms(400) }\n        }\n    }\n}\ntest \"daemon\" {\n    test \"d\" {\n        spawn {\n            defer time.sleep_ms(5000)\n            time.sleep_ms(5000)\n        }\n        time.sleep_ms(50)\n    }\n}\n",
        RunOpts {
            timeout_ms: 800,
            ..RunOpts::default()
        },
    );
    assert_eq!(
        lines(&report),
        [
            "PASS waits (blocks_test.chz)",
            "  PASS t 0 (blocks_test.chz)",
            "    PASS in (blocks_test.chz)",
            "  PASS t 1 (blocks_test.chz)",
            "    PASS in (blocks_test.chz)",
            "  PASS t 2 (blocks_test.chz)",
            "    PASS in (blocks_test.chz)",
            "  PASS t 3 (blocks_test.chz)",
            "    PASS in (blocks_test.chz)",
            "TIMED-OUT hangs (blocks_test.chz) test exceeded --timeout (800ms)",
            "  PASS t 0 (blocks_test.chz)",
            "  PASS t 1 (blocks_test.chz)",
            "  PASS t 2 (blocks_test.chz)",
            "  PASS t 3 (blocks_test.chz)",
            "  PASS t 4 (blocks_test.chz)",
            "  PASS t 5 (blocks_test.chz)",
            "  PASS t 6 (blocks_test.chz)",
            "  PASS t 7 (blocks_test.chz)",
            "  PASS t 8 (blocks_test.chz)",
            "  PASS t 9 (blocks_test.chz)",
            "FAIL daemon (blocks_test.chz) 1 nested test did not pass",
            "  TIMED-OUT d (blocks_test.chz) test exceeded --timeout (800ms)",
            "22 test(s): 19 passed, 1 failed, 0 errored, 2 timed out",
        ],
        "{}",
        report.text
    );
}

/// Each turn of a loop is a test with that turn's variable, and the rows keep the turns' order.
#[test]
fn a_hundred_parallel_tests() {
    let report = report_of(
        "import std.time\nimport cleanup from std.testing\n\ntest \"a\" {\n    parallel {\n        for i in 0..100 {\n            test \"case {i}\" {\n                cleanup(fn(): print(\"cleanup {i}\"))\n                time.sleep_ms((100 - i) % 7)\n                print(\"text {i}\")\n                assert i < 0\n            }\n        }\n    }\n}\n",
    );
    let mut want = vec!["FAIL a (blocks_test.chz) 100 nested tests did not pass".to_string()];
    for i in 0..100 {
        want.push(format!(
            "  FAIL case {i} (blocks_test.chz:11:17) assertion failed: {i} < 0"
        ));
        want.push(format!("      text {i}"));
        want.push(format!("      cleanup {i}"));
    }
    want.push("101 test(s): 0 passed, 101 failed, 0 errored".to_string());
    assert_eq!(lines(&report), want, "{}", report.text);
}

/// A daemon's fault ends the body of the nested test that started it, past its `recover`s, and no
/// other: its row is that test's. The innermost test owns it, and one that is the task's own is no
/// different.
#[test]
fn a_daemon_fault_stays_in_the_nested_test() {
    let report = report_of(
        r#"import cleanup from std.testing

up := Channel[int]()
never := Channel[int]()

test "starts" {
    test "starts it" {
        spawn { panic("daemon boom") }
        _ := never.recv()
    }
    test "innocent" { assert true }
}
test "waits" {
    test "recovers" {
        cleanup(fn(): print("cleanup"))
        defer print("defer")
        spawn {
            _ := up.recv()
            panic("daemon boom")
        }
        r := recover {
            parallel {
                spawn { _ := never.recv() }
                test "beside" {
                    up.send(1)
                    _ := never.recv()
                }
            }
        }
        print("not here {r}")
    }
    test "innocent" { }
}
test "around" {
    test "middle" {
        test "spins" {
            spawn { panic("inner boom") }
            while true { }
        }
        test "innocent" { }
    }
    test "ended with it" {
        spawn {
            _ := up.recv()
            panic("middle boom")
        }
        test "cut" {
            up.send(1)
            _ := never.recv()
        }
        print("not here")
    }
    print("goes on")
}
test "parallel" {
    done := false
    parallel {
        test "faults" {
            defer up.send(1)
            spawn { panic("daemon boom") }
            _ := never.recv()
        }
        test "ends" {
            _ := up.recv()
            done = true
        }
    }
    print("done {done}")
}
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL starts (blocks_test.chz) 1 nested test did not pass",
            "  ERROR starts it (blocks_test.chz:8:17) daemon boom",
            "    at <spawned task> (called at blocks_test.chz:8:9)",
            "  PASS innocent (blocks_test.chz)",
            "FAIL waits (blocks_test.chz) 1 nested test did not pass",
            "  ERROR recovers (blocks_test.chz:19:13) daemon boom",
            "    at <spawned task> (called at blocks_test.chz:17:9)",
            "      defer",
            "      cleanup",
            "    CANCELLED beside (blocks_test.chz) cancelled before it ended",
            "  PASS innocent (blocks_test.chz)",
            "FAIL around (blocks_test.chz) 2 nested tests did not pass",
            "    goes on",
            "  FAIL middle (blocks_test.chz) 1 nested test did not pass",
            "    ERROR spins (blocks_test.chz:37:21) inner boom",
            "      at <spawned task> (called at blocks_test.chz:37:13)",
            "    PASS innocent (blocks_test.chz)",
            "  ERROR ended with it (blocks_test.chz:45:13) middle boom",
            "    at <spawned task> (called at blocks_test.chz:43:9)",
            "    CANCELLED cut (blocks_test.chz) cancelled before it ended",
            "FAIL parallel (blocks_test.chz) 1 nested test did not pass",
            "    done true",
            "  ERROR faults (blocks_test.chz:60:21) daemon boom",
            "    at <spawned task> (called at blocks_test.chz:60:13)",
            "  PASS ends (blocks_test.chz)",
            "16 test(s): 4 passed, 5 failed, 5 errored, 2 cancelled",
        ],
        "{}",
        report.text
    );
}

/// A daemon that faults while the cleanups run cuts none of them, and a cleanup can start tasks of
/// its own after such a fault. A fault of the body's `defer` stands beside the daemon's.
#[test]
fn a_daemon_fault_does_not_cut_the_cleanups() {
    let report = report_of(
        r#"import std.time
import cleanup from std.testing
import Executor from std.concurrency.executor

fn pool() {
    ex := Executor.new(2)
    _ := ex.submit(fn(_) { print("job") })
    ex.shutdown()
}

test "a" {
    test "late" {
        cleanup(pool)
        cleanup(fn() {
            time.sleep_ms(100)
            print("whole")
        })
        spawn {
            time.sleep_ms(30)
            panic("late boom")
        }
        time.sleep_ms(1)
    }
    test "in cleanup" {
        cleanup(fn() {
            spawn { panic("cleanup boom") }
            time.sleep_ms(30)
            print("whole")
        })
    }
    test "early" {
        cleanup(pool)
        defer { panic("defer boom") }
        spawn { panic("early boom") }
        time.sleep_ms(60_000)
    }
    test "innocent" { }
}
"#,
    );
    assert_eq!(
        lines(&report),
        [
            "FAIL a (blocks_test.chz) 3 nested tests did not pass",
            "  ERROR late (blocks_test.chz:20:13) late boom",
            "    at <spawned task> (called at blocks_test.chz:18:9)",
            "      whole",
            "      job",
            "  ERROR in cleanup (blocks_test.chz:26:21) cleanup boom",
            "    at <spawned task> (called at blocks_test.chz:26:13)",
            "      whole",
            "  ERROR early (blocks_test.chz:34:17) early boom",
            "    at <spawned task> (called at blocks_test.chz:34:9)",
            "    also ERROR (blocks_test.chz:33:17) defer boom",
            "      job",
            "  PASS innocent (blocks_test.chz)",
            "5 test(s): 1 passed, 1 failed, 3 errored",
        ],
        "{}",
        report.text
    );
}

/// What ends more than the nested test still does, from its daemon too: an exit, `--max-heap` and a
/// daemon of the top-level test's own body. A daemon past `--timeout` ends only its nested test.
#[test]
fn a_daemon_halt_keeps_its_reach() {
    let report = report_with(
        r#"import std.os

up := Channel[int]()
never := Channel[int]()

test "own" {
    spawn {
        _ := up.recv()
        panic("own boom")
    }
    test "cut" {
        up.send(1)
        _ := never.recv()
    }
    test "never" { }
}
test "exit" {
    test "cut" {
        spawn { os.exit(3) }
        _ := never.recv()
    }
    test "never" { }
}
test "heap" {
    test "cut" {
        spawn {
            xs: List[str] = []
            while true { xs.push("x".repeat(100_000)) }
        }
        _ := never.recv()
    }
    test "never" { }
}
test "time" {
    test "spins" {
        spawn { while true { } }
        while true { }
    }
    test "innocent" { }
}
"#,
        RunOpts {
            max_heap: 8_000_000,
            timeout_ms: 2000,
            ..RunOpts::default()
        },
    );
    let cut = "  CANCELLED cut (blocks_test.chz) cancelled before it ended";
    // The daemon that spins meets the deadline too, or the cancel of its test's end first.
    let rows = lines(&report).into_iter();
    let rows: Vec<_> = rows.filter(|l| !l.contains("also TIMED-OUT")).collect();
    assert_eq!(
        rows,
        [
            "ERROR own (blocks_test.chz:9:9) own boom",
            "  at <spawned task> (called at blocks_test.chz:7:5)",
            cut,
            "ERROR exit (blocks_test.chz:1:1) exit",
            cut,
            "OVER-MEMORY heap (blocks_test.chz) test exceeded --max-heap (8000000 bytes)",
            cut,
            "FAIL time (blocks_test.chz) 1 nested test did not pass",
            "  TIMED-OUT spins (blocks_test.chz) test exceeded --timeout (2000ms)",
            "  PASS innocent (blocks_test.chz)",
            "9 test(s): 1 passed, 1 failed, 2 errored, 1 over-memory, 1 timed out, 3 cancelled",
        ],
        "{}",
        report.text
    );
}

/// The end of a test cancels its daemons and runs their `defer`s. A fault in one is the test's, as a
/// `parallel` child's is, and it is listed after a fault that came before it.
#[test]
fn a_fault_in_a_defer_of_a_cancelled_daemon_fails_its_test() {
    let bad = "fn bad(up: Channel[int]) {\n    defer panic(\"late\")\n    up.send(0)\n    _ := Channel[int]().recv()\n}\n\n";
    let grid = [
        (
            "test \"t\" {\n    up := Channel[int]()\n    spawn bad(up)\n    up.recv()\n}\ntest \"next\" {\n    assert true\n}\n",
            vec![
                "ERROR t (blocks_test.chz:2:11) late",
                "PASS next (blocks_test.chz)",
                "2 test(s): 1 passed, 0 failed, 1 errored",
            ],
        ),
        (
            "test \"t\" {\n    up := Channel[int]()\n    spawn bad(up)\n    up.recv()\n    assert false\n}\n",
            vec![
                "FAIL t (blocks_test.chz:11:5) assertion failed: false",
                "  also ERROR (blocks_test.chz:2:11) late",
                "1 test(s): 0 passed, 1 failed, 0 errored",
            ],
        ),
        // The daemon's own fault cancels the other one: the cause is the report.
        (
            "test \"t\" {\n    up := Channel[int]()\n    spawn bad(up)\n    up.recv()\n    spawn { panic(\"first\") }\n    _ := Channel[int]().recv()\n}\n",
            vec![
                "ERROR t (blocks_test.chz:11:13) first",
                "  at <spawned task> (called at blocks_test.chz:11:5)",
                "1 test(s): 0 passed, 0 failed, 1 errored",
            ],
        ),
        (
            "test \"t\" {\n    test \"in\" {\n        up := Channel[int]()\n        spawn bad(up)\n        up.recv()\n    }\n    assert true\n}\n",
            vec![
                "FAIL t (blocks_test.chz) 1 nested test did not pass",
                "  ERROR in (blocks_test.chz:2:11) late",
                "2 test(s): 0 passed, 1 failed, 1 errored",
            ],
        ),
    ];
    for (body, want) in grid {
        let report = report_of(&format!("{bad}{body}"));
        assert_eq!(lines(&report), want, "{body}\n{}", report.text);
    }
}
