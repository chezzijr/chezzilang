//! `chezzi test --jobs`: files that run at the same time give the report of a run one after the other.
//!
//! Where a test needs an order, the files make it themselves: one writes a file, another waits for it.
//! No test asserts a time; the one clock is the bound on a hang ([`HANG`]).

use crate::support::child_end;
use crate::support::child_end::end_within;
use crate::support::tmp_dir::TmpDir;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// What a fixture may use, and the line that makes it do so. A file gets the lines it needs: an unused
/// one is a warning.
const PRELUDE: [(&str, &str); 9] = [
    ("fs.", "import std.fs"),
    ("mark(", "import std.fs"),
    ("wait_for(", "import std.fs"),
    ("os.", "import std.os"),
    ("process.", "import std.process"),
    ("signal.", "import std.signal"),
    ("wait_for(", "import std.time"),
    ("cleanup(", "import cleanup from std.testing"),
    ("skip(", "import skip from std.testing"),
];

/// Write a file in the run's directory, and wait for one.
const MARK: &str = "fn mark(name: str) { fs.atomic_write(name, \"\").unwrap() }\n";
const WAIT_FOR: &str =
    "fn wait_for(name: str) { while not fs.exists(name) { time.sleep_ms(2) } }\n";

fn fixture(body: &str) -> String {
    let mut lines: Vec<&str> = PRELUDE
        .iter()
        .filter(|(used, _)| body.contains(used))
        .map(|(_, line)| *line)
        .collect();
    lines.dedup();
    let mut src = lines.join("\n") + "\n";
    for (used, helper) in [("mark(", MARK), ("wait_for(", WAIT_FOR)] {
        if body.contains(used) {
            src.push_str(helper);
        }
    }
    src + body
}

/// A bound for a run that must end by itself. Reaching it is a hang.
const HANG: Duration = Duration::from_secs(120);

/// A directory with one test file for each `(name, tests)`.
fn dir(files: &[(&str, &str)]) -> TmpDir {
    let t = TmpDir::new();
    for (name, body) in files {
        std::fs::write(t.0.join(format!("{name}_test.chz")), fixture(body))
            .expect("write a fixture");
    }
    t
}

fn start(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Child {
    Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("test")
        .args(args)
        .current_dir(dir)
        .env_remove("CHEZZI_THREADS")
        .env_remove("CHEZZI_SCHED_SEED")
        .env_remove("CHEZZI_SCHED_STATS")
        .envs(env.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("start chezzi test")
}

/// Run to the end: whether it passed, stdout and stderr.
fn run(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> (bool, Vec<u8>, String) {
    let mut child = start(dir, args, env);
    let out = child_end::drain(child.stdout.take().expect("stdout"));
    let (status, _, err) = end_within(child, HANG);
    let out = out.join().expect("stdout reader");
    let shown = String::from_utf8_lossy(&out);
    let status = status.unwrap_or_else(|| panic!("{args:?} hangs:\n{shown}\n{err}"));
    (status.success(), out, err)
}

fn run_text(dir: &Path, args: &[&str]) -> (bool, String, String) {
    let (ok, out, err) = run(dir, args, &[]);
    (ok, String::from_utf8(out).expect("UTF-8"), err)
}

/// Wait until `done`, or fail as a hang.
fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + HANG;
    while !done() {
        assert!(Instant::now() < deadline, "still not: {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// `report` with each time in milliseconds as `_`.
fn without_times(report: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::new();
    let mut rest = report;
    while let Some((&b, tail)) = rest.split_first() {
        let digits = rest.iter().take_while(|b| b.is_ascii_digit()).count();
        if digits == 0 {
            out.push(b);
            rest = tail;
            continue;
        }
        let (number, tail) = rest.split_at(digits);
        if tail.starts_with(b"ms") || out.ends_with(b"\"duration_ms\":") {
            out.push(b'_');
        } else {
            out.extend(number);
        }
        rest = tail;
    }
    out
}

/// Each of the four waits for the other three, so the run ends only when all four run at once.
#[test]
fn files_run_at_the_same_time_and_are_reported_in_path_order() {
    let body = |me: &str| {
        format!(
            "test \"meets the others\" {{\n    mark(\"{me}.here\")\n    \
             for x in [\"a\", \"b\", \"c\", \"d\"] {{ wait_for(\"{{x}}.here\") }}\n    \
             print(\"{me}\")\n}}\n"
        )
    };
    let bodies = ["a", "b", "c", "d"].map(|me| (me, body(me)));
    let files = bodies.each_ref().map(|(me, body)| (*me, body.as_str()));
    let t = dir(&files);
    let (ok, out, err) = run_text(&t.0, &["--jobs=4", "--show-output"]);
    assert!(ok, "{out}{err}");
    assert_eq!(
        out,
        "PASS meets the others (./a_test.chz)\n    a\n\
         PASS meets the others (./b_test.chz)\n    b\n\
         PASS meets the others (./c_test.chz)\n    c\n\
         PASS meets the others (./d_test.chz)\n    d\n\
         \n4 test(s): 4 passed, 0 failed, 0 errored\n"
    );
}

/// Files with every kind of row, a file error, output that is no UTF-8, and a warning in a module that
/// two of them import: each option gives the same bytes on both streams
/// with and without `--jobs`.
#[test]
fn the_report_is_the_same_as_without_jobs() {
    let t = dir(&[
        (
            "a",
            "import std.io\nimport shared\ntest \"prints\" {\n    \
                 io.stdout().write_bytes(b\"\\xff\\xfe\\n\").unwrap()\n    io.eprint(\"to stderr\")\n    \
                 assert shared.one() == 2\n}\ntest \"passes\" { print(\"quiet\") }\n",
        ),
        ("b", "test \"never runs\" { x: int = \"no int\" }\n"),
        (
            "c",
            "import shared\ntest \"outer\" {\n    test \"skipped\" { skip(\"why\") }\n    \
                 test \"faults\" { print([shared.one()][1]) }\n    \
                 cleanup(fn(): panic(\"boom\"))\n}\n",
        ),
        ("d", "print(\"top\")\npanic(\"init\")\n"),
        ("e", "test \"hangs\" { wait_for(\"never\") }\n"),
    ]);
    std::fs::write(
        t.0.join("shared.chz"),
        "fn one() -> int {\n    unused := 5\n    return 1\n}\n",
    )
    .expect("write shared.chz");
    let mut warned = false;
    for args in [
        &["--timeout=300"][..],
        &["--timeout=300", "--show-output", "--color=always"],
        &["--timeout=300", "-q"],
        &["--timeout=300", "-q", "--color=always"],
        &["--timeout=300", "-v"],
        &["--timeout=300", "--errors=json"],
        &["--timeout=300", "--fail-fast"],
        &["-k", "outer > sk"],
        &["-k", "no such test", "c_test.chz"],
        &["-k", "no such test"],
    ] {
        let run = |jobs: &str| {
            let (ok, out, err) = run(&t.0, &[&[jobs], args].concat(), &[]);
            (ok, without_times(&out), err)
        };
        let (one, many) = (run("--jobs=1"), run("--jobs=5"));
        warned |= one.2.matches("warning").count() == 1;
        assert_eq!(
            String::from_utf8_lossy(&many.1),
            String::from_utf8_lossy(&one.1),
            "{args:?}"
        );
        assert_eq!(many, one, "{args:?}");
    }
    assert!(warned, "the shared module's warning is in no run, or twice");
}

#[test]
fn a_filter_that_matches_nothing_says_so() {
    let files = [("a", "test \"x\" { }\n"), ("b", "test \"y\" { }\n")];
    let t = dir(&files);
    let (ok, out, _) = run_text(&t.0, &["--jobs=2", "-k", "zzz"]);
    assert!(!ok);
    assert_eq!(
        out,
        "\n0 test(s): 0 passed, 0 failed, 0 errored (2 filtered out) — no tests matched 'zzz'\n"
    );
}

/// A file whose process dies is an error of that file, and the others go on. The one that dies leaves
/// a subprocess behind, which must not keep the parent waiting. (No `abort`: its core dump takes up to
/// 30 s where the system keeps one.)
#[test]
fn a_file_whose_process_dies_is_an_error_row() {
    let t = dir(&[
        ("a", "test \"before\" { }\n"),
        (
            "b",
            "test \"kills itself\" {\n    sleeper := process.spawn_child(\"sleep\", [\"300\"]).unwrap()\n    \
                 fs.atomic_write(\"sleeper\", \"{sleeper.pid()}\").unwrap()\n    \
                 signal.send(os.getpid(), signal.KILL).unwrap()\n}\n",
        ),
        (
            "c",
            "import int32 from std.ffi\nextern \"libc\" {\n    fn raise(sig: int32) -> int32\n}\ntest \"is ended by C\" { raise(15) }\n",
        ),
        (
            "d",
            "extern \"libc\" {\n    fn _exit(code: int)\n}\ntest \"exits\" { _exit(3) }\n",
        ),
        ("e", "test \"after\" { }\n"),
    ]);
    let (ok, out, err) = run_text(&t.0, &["--jobs=4"]);
    let sleeper = std::fs::read_to_string(t.0.join("sleeper")).expect("sleeper's pid");
    let killed = Command::new("kill").arg(&sleeper).status().expect("kill");
    assert!(
        killed.success(),
        "the subprocess had ended: it proves nothing"
    );
    assert!(!ok);
    let died = "the test process ended without a report";
    assert_eq!(
        out,
        format!(
            "ERROR ./b_test.chz\n  {died}: signal: 9 (SIGKILL)\n\
             ERROR ./c_test.chz\n  {died}: signal: 15 (SIGTERM)\n\
             ERROR ./d_test.chz\n  {died}: exit status: 3\n\
             PASS before (./a_test.chz)\nPASS after (./e_test.chz)\n\
             \n2 test(s): 2 passed, 0 failed, 0 errored, 3 file error(s)\n"
        ),
        "{err}"
    );
}

/// `b` fails while `a` and `c` run. `a` passes only after the cleanup of `c` ran, so `c` was ended, and
/// before `a` was done; `d` never starts.
#[test]
fn fail_fast_ends_the_files_after_the_first_failed_one() {
    let t = dir(&[
        ("a", "test \"slow\" { wait_for(\"c.cleaned\") }\n"),
        (
            "b",
            "test \"fails\" {\n    wait_for(\"c.here\")\n    assert false\n}\ntest \"next\" { }\n",
        ),
        (
            "c",
            "test \"hangs\" {\n    cleanup(fn(): mark(\"c.cleaned\"))\n    mark(\"c.here\")\n    \
                 wait_for(\"never\")\n}\ntest \"after\" { mark(\"c.after\") }\n",
        ),
        ("d", "test \"must not start\" { mark(\"d.here\") }\n"),
    ]);
    let (ok, out, err) = run_text(&t.0, &["--jobs=3", "--fail-fast"]);
    assert!(!ok);
    assert_eq!(
        out,
        "PASS slow (./a_test.chz)\nFAIL fails (b_test.chz:6:5) assertion failed: false\n\
         \n2 test(s): 1 passed, 1 failed, 0 errored\n",
        "{err}"
    );
    for name in ["c.after", "d.here"] {
        assert!(!t.0.join(name).exists(), "{name} is there");
    }
}

/// `b` fails first, then `a`: the report ends with `a`, as at `--jobs=1`.
#[test]
fn fail_fast_reports_the_first_failed_file_in_path_order() {
    let t = dir(&[
        (
            "a",
            "test \"fails last\" {\n    wait_for(\"c.cleaned\")\n    assert false\n}\n",
        ),
        (
            "b",
            "test \"fails first\" {\n    wait_for(\"c.here\")\n    assert false\n}\n",
        ),
        (
            "c",
            "test \"hangs\" {\n    cleanup(fn(): mark(\"c.cleaned\"))\n    mark(\"c.here\")\n    \
                 wait_for(\"never\")\n}\n",
        ),
    ]);
    let (ok, out, err) = run_text(&t.0, &["--jobs=3", "--fail-fast"]);
    assert!(!ok);
    assert_eq!(
        out,
        "FAIL fails last (a_test.chz:6:5) assertion failed: false\n\
         \n1 test(s): 0 passed, 1 failed, 0 errored\n",
        "{err}"
    );
}

/// Whatever signal ends the parent, its children run their cleanups and end. `c` has a cleanup that
/// does not end, and `d` is at its top level: both are killed after a short wait.
#[test]
fn no_child_outlives_the_parent() {
    let hangs = |me: &str, cleanup: &str| {
        format!(
            "test \"hangs\" {{\n    cleanup(fn(): {cleanup})\n    mark(\"{me}.here\")\n    \
             wait_for(\"never\")\n}}\n"
        )
    };
    for signal in ["KILL", "TERM", "INT"] {
        let t = dir(&[
            ("a", &hangs("a", "mark(\"a.cleaned\")")),
            ("b", &hangs("b", "mark(\"b.cleaned\")")),
            ("c", &hangs("c", "wait_for(\"never\")")),
            ("d", "mark(\"d.here\")\nwait_for(\"never\")\n"),
        ]);
        let here = |name: &str| t.0.join(name).exists();
        let mut parent = start(&t.0, &["--jobs=4"], &[]);
        // The children have the parent's stdout too, so it ends with the last of them.
        let out = child_end::drain(parent.stdout.take().expect("stdout"));
        until("the four files run", || {
            ["a.here", "b.here", "c.here", "d.here"]
                .into_iter()
                .all(here)
        });
        let sent = Command::new("kill")
            .args(["-s", signal, &parent.id().to_string()])
            .status()
            .expect("kill");
        assert!(sent.success());
        parent.wait().expect("wait for the parent");
        until(&format!("no child after SIG{signal}"), || out.is_finished());
        assert!(here("a.cleaned") && here("b.cleaned"), "SIG{signal}");
    }
}

/// More than a socket holds, so the parent has to read while the child writes.
#[test]
fn a_big_report_arrives_whole() {
    let body = "test \"loud\" {\n    print(\"x\".repeat(3_000_000))\n    assert false\n}\n";
    let t = dir(&[("a", body), ("b", body)]);
    let (ok, out, _) = run_text(&t.0, &["--jobs=2"]);
    assert!(!ok);
    assert_eq!(out.matches('x').count(), 6_000_000);
}

/// The lines a process prints about itself come once for the run, and the counts are of all its files.
#[test]
fn the_lines_about_the_run_come_once() {
    let body = "test \"deadlocks\" {\n    ch := Channel[int]()\n    print(ch.recv())\n}\n";
    let t = dir(&[("a", body), ("b", body)]);
    let env = [
        ("CHEZZI_SCHED_SEED", "7"),
        ("CHEZZI_SCHED_STATS", "1"),
        ("CHEZZI_THREADS", "x"),
    ];
    let (_, _, err) = run(&t.0, &["--jobs=2"], &env);
    for line in [
        "ignoring invalid CHEZZI_THREADS",
        "scheduler seed 7",
        "[sched-stats]",
    ] {
        assert_eq!(err.matches(line).count(), 1, "{line} in:\n{err}");
    }
    assert!(err.contains(" deadlocks=2 "), "{err}");
}

/// `--jobs=1` and a single file need no other process. A subprocess of a test gets the limit on open
/// files that the run was started with, wherever the file ran. It gets it a moment after its start, so
/// it waits for that.
#[test]
fn which_process_runs_a_file() {
    let body = "test \"shows\" {\n    limit := process.run(\"until [ $(ulimit -Sn) = 200 ]; do :; done; echo 200\").unwrap().stdout.decode().unwrap()\n    \
                print(\"{os.getpid()} {limit.strip()}\")\n}\n";
    let t = dir(&[("a", body), ("b", body)]);
    for (args, own) in [
        (&["--jobs=1"][..], true),
        (&["a_test.chz"], true),
        (&["--jobs=2"], false),
    ] {
        let child = Command::new("sh")
            .args([
                "-c",
                "ulimit -Sn 200; exec \"$0\" test --show-output \"$@\"",
            ])
            .arg(env!("CARGO_BIN_EXE_chezzi"))
            .args(args)
            .current_dir(&t.0)
            .stdout(Stdio::piped())
            .spawn()
            .expect("start sh");
        let pid = child.id().to_string();
        let (_, out, _) = end_within(child, HANG);
        let shown: Vec<(&str, &str)> = out
            .lines()
            .filter_map(|l| l.strip_prefix("    ")?.split_once(' '))
            .collect();
        assert!(!shown.is_empty(), "{out}");
        for (ran_in, limit) in shown {
            assert_eq!(ran_in == pid, own, "{args:?}: {out}");
            assert_eq!(limit, "200", "{args:?}: {out}");
        }
    }
}

#[test]
fn jobs_takes_a_number_of_at_least_one() {
    let t = dir(&[]);
    for bad in ["0", "-1", "x", ""] {
        let (ok, out, err) = run_text(&t.0, &[&format!("--jobs={bad}")]);
        assert!(!ok && out.is_empty(), "{out}");
        assert_eq!(
            err,
            format!(
                "chezzi test: --jobs expects a number of files (an integer of at least 1), got '{bad}'\n"
            )
        );
    }
}
