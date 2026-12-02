//! CLI-level pins for W8-37: `chezzi test` must render the same fault position, the same
//! type-error `line:col` and the same warning path that `chezzi run`/`chezzi check` render, instead
//! of its own message-only rendering. Drives the real `env!("CARGO_BIN_EXE_chezzi")` binary, because
//! the pre-fix drop happens in `test_runner.rs`'s CLI-facing print sites, not in an in-VM structure.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct TmpDir(PathBuf);
impl TmpDir {
    fn new() -> Self {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("chezzi_diag_{}_{}", std::process::id(), n));
        std::fs::create_dir_all(&dir).unwrap();
        TmpDir(dir)
    }
    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let p = self.0.join(rel);
        std::fs::write(&p, contents).unwrap();
        p
    }
}
impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run_test(args: &[&str]) -> (String, String) {
    run_cmd("test", args)
}

fn run_cmd(subcommand: &str, args: &[&str]) -> (String, String) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg(subcommand);
    cmd.args(args);
    let out = cmd.output().expect("spawn chezzi");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn test_fault_carries_frames_and_col() {
    let t = TmpDir::new();
    let entry = t.write(
        "f37_test.chz",
        "fn boom(xs: List[int]) -> int:\n    return xs[9]\n\ntest fn t():\n    xs := [1]\n    boom(xs)\n",
    );
    let (stdout, _stderr) = run_test(&[entry.to_str().unwrap()]);
    assert!(
        stdout.contains("f37_test.chz:2:12) index 9 out of bounds (len 1)"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("  at boom (called at "), "stdout: {stdout}");
    assert!(stdout.contains("f37_test.chz:6:5)"), "stdout: {stdout}");
}

#[test]
fn test_type_error_carries_line_and_col() {
    let t = TmpDir::new();
    let entry = t.write(
        "h37_test.chz",
        "test fn t():\n    x: int = \"s\"\n    assert true\n",
    );
    let (stdout, _stderr) = run_test(&[entry.to_str().unwrap()]);
    assert!(stdout.contains("type error ("), "stdout: {stdout}");
    assert!(
        stdout.contains("h37_test.chz:2:14): cannot assign str to variable of type int"),
        "stdout: {stdout}"
    );
}

#[test]
fn test_warning_names_its_file() {
    let t = TmpDir::new();
    let entry = t.write(
        "w_test.chz",
        "fn g() -> int!str:\n    return ?1\n\ntest fn t():\n    g()\n    assert true\n",
    );
    let (_stdout, stderr) = run_test(&[entry.to_str().unwrap()]);
    assert!(
        stderr.contains("w_test.chz:5:5): the `int!str` value returned by 'g' is discarded"),
        "stderr: {stderr}"
    );
    assert!(
        !stderr.contains("warning (line 5, col 5)"),
        "stderr: {stderr}"
    );
}

#[test]
fn imported_module_fault_names_the_library_file() {
    let t = TmpDir::new();
    t.write(
        "lib.chz",
        "fn boom(xs: List[int]) -> int:\n    return xs[9]\n",
    );
    let entry = t.write(
        "imp_test.chz",
        "import lib\n\ntest fn t():\n    lib.boom([1])\n",
    );
    let (stdout, _stderr) = run_test(&[entry.to_str().unwrap()]);
    assert!(stdout.contains("lib.chz:2:12)"), "stdout: {stdout}");
    assert!(!stdout.contains("imp_test.chz:2"), "stdout: {stdout}");
}

#[test]
fn json_document_is_unchanged_by_the_coordinate_fix() {
    let t = TmpDir::new();
    let entry = t.write(
        "f37_test.chz",
        "fn boom(xs: List[int]) -> int:\n    return xs[9]\n\ntest fn t():\n    xs := [1]\n    boom(xs)\n",
    );
    let (stdout, _stderr) = run_test(&["--errors=json", entry.to_str().unwrap()]);
    assert!(stdout.contains("\"line\":2"), "stdout: {stdout}");
    assert!(!stdout.contains("\"col\""), "stdout: {stdout}");
}

/// W10-9: a file-level type error must be reflected as data in the `--errors=json` document, not
/// just as an opaque `file_errors` count with the diagnostic dropped.
#[test]
fn file_level_error_appears_in_json() {
    let t = TmpDir::new();
    let entry = t.write(
        "a_test.chz",
        "x: int = \"s\"\n\ntest fn one():\n    assert true\n",
    );
    let (stdout, _stderr) = run_test(&["--errors=json", entry.to_str().unwrap()]);
    assert!(
        stdout.contains("cannot assign str"),
        "expected the file-level type error message in the JSON document, got: {stdout}"
    );
}

/// W10-10: a faulting `after_all` hook must fail the suite (ERROR-class), matching `before_all`/
/// `before_each`/`after_each`.
#[test]
fn faulting_after_all_errors_the_suite() {
    let t = TmpDir::new();
    let entry = t.write(
        "aa_test.chz",
        "struct S:\n    fn after_all(self):\n        panic(\"after_all boom\")\n\n    test fn one(self):\n        assert true\n",
    );
    let (stdout, _stderr) = run_test(&[entry.to_str().unwrap()]);
    assert!(
        stdout.contains("after_all boom"),
        "expected the after_all fault to be reported, got: {stdout}"
    );
}

/// W10-11: `io.eprint` output in a test must be captured to stderr, same policy as stdout, under
/// `--show-output`.
#[test]
fn eprint_output_is_captured_under_show_output() {
    let t = TmpDir::new();
    let entry = t.write(
        "ep_test.chz",
        "import std.io\n\ntest fn t():\n    io.eprint(\"diag to stderr\")\n    assert false\n",
    );
    let (_stdout, stderr) = run_test(&["--show-output", entry.to_str().unwrap()]);
    assert!(
        stderr.contains("diag to stderr"),
        "expected captured stderr to include the io.eprint output, got: {stderr}"
    );
}

/// W10-12 (TICKET-289): a test's detached `Executor` is joined at the end of the test, and a job
/// fault stays in its Task. An unread fault leaves the test passing; `task.get()` errors the test.
#[test]
fn detached_executor_job_fault_errors_the_test_only_through_get() {
    let t = TmpDir::new();
    let head = "import Executor from std.concurrency.executor\n\nfn boom() -> int:\n    return [1][9]\n\ntest fn t():\n    ex := Executor.new(1)\n    task := ex.submit(fn(_): boom())\n";
    let unread = t.write("f7_test.chz", &format!("{head}    assert true\n"));
    let (stdout, _stderr) = run_test(&[unread.to_str().unwrap()]);
    assert!(
        stdout.contains("1 passed, 0 failed, 0 errored"),
        "an unread job fault must not error the test, got: {stdout}"
    );
    let read = t.write(
        "f7b_test.chz",
        &format!("{head}    match task.get():\n        ?_: pass\n        !e: panic(e.error())\n"),
    );
    let (stdout, _stderr) = run_test(&[read.to_str().unwrap()]);
    assert!(
        stdout.contains("index 9 out of bounds (len 1)"),
        "expected the read job fault to error the test, got: {stdout}"
    );
}

/// W10-13: `run --errors=json` must emit warnings in the same JSON shape `check --errors=json`
/// does, not as human text on stderr.
#[test]
fn run_errors_json_emits_warnings_as_json() {
    let t = TmpDir::new();
    let entry = t.write(
        "f8.chz",
        "fn g() -> int!str:\n    return ?1\n\ng()\nprint(\"ran\")\n",
    );
    let (stdout, stderr) = run_cmd("run", &["--errors=json", entry.to_str().unwrap()]);
    assert!(
        stdout.contains("\"severity\":\"warning\""),
        "expected the warning in the JSON document on stdout, stdout: {stdout}, stderr: {stderr}"
    );
    assert!(
        !stderr.contains("warning ("),
        "warning should not be rendered as human text on stderr, stderr: {stderr}"
    );
}
