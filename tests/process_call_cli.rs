//! `std.process.call` gives the child the program's own streams. Real processes: the property is the
//! order in which two processes write to one stdout, and what a child inherits.

use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::ffi::OsStrExt;
use std::process::{Command, Output, Stdio};
use std::time::Duration;

#[path = "support/tmp_dir.rs"]
mod tmp_dir;

use tmp_dir::TmpDir;

/// Run `src`, and start to read its output after `read_after`.
fn run(src: &str, stdin: &[u8], read_after: Duration) -> Output {
    let dir = TmpDir::new();
    let entry = dir.join("main.chz");
    std::fs::write(&entry, src).unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("run")
        .arg(&entry)
        .env("CHZ_RAW", OsStr::from_bytes(b"a\xffb"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(stdin).unwrap();
    std::thread::sleep(read_after);
    child.wait_with_output().unwrap()
}

/// `print` goes through a writer thread, so `call` must wait for its queue. One print of 1 MB is more
/// than a pipe holds, and nobody reads it at first: without the wait, the child starts while the
/// print is half written, and its line lands inside it.
#[test]
fn output_before_a_call_comes_before_the_childs() {
    let body = "print(\"p\".repeat(1000000))\n    match process.call(\"sh\", [\"-c\", \"echo c; exit 3\"]) {\n        ?n: print(n)\n        !e: print(e.error())\n    }\n";
    let want = format!("{}\nc\n3\n", "p".repeat(1_000_000));
    let main = format!("import std.process\nfn main() {{\n    {body}}}\nmain()\n");
    // Inside a task the call runs on the blocking pool, not in place.
    let task = format!(
        "import std.process\nfn work() {{\n    {body}}}\nfn main() {{\n    parallel {{\n        spawn: work()\n    }}\n}}\nmain()\n"
    );
    for src in [main, task] {
        let out = run(&src, b"", Duration::from_millis(500));
        assert_eq!(String::from_utf8_lossy(&out.stderr), "");
        let got = String::from_utf8_lossy(&out.stdout);
        assert!(
            got == want,
            "the child's line is at byte {:?} of {}\n{src}",
            got.find('c'),
            got.len()
        );
    }
}

#[test]
fn a_called_child_reads_the_programs_stdin_and_writes_its_stderr() {
    let out = run(
        "import std.process\n_ := process.call(\"cat\")\n_ := process.call(\"sh\", [\"-c\", \"echo e 1>&2\"])\n",
        b"typed\n",
        Duration::ZERO,
    );
    assert_eq!(out.stdout, b"typed\n");
    assert_eq!(out.stderr, b"e\n");
}

/// Changes go on top of the inherited environment: `os.environ` is text, so a child built from it
/// would lose the exact bytes.
#[test]
fn a_non_utf8_variable_reaches_the_child_after_setenv() {
    let out = run(
        "import std.os\nimport std.process\nos.setenv(\"CHZ_X\", \"1\")\n_ := process.call(\"sh\", [\"-c\", \"printf %s \\\"$CHZ_RAW$CHZ_X\\\"\"], extra_env={\"CHZ_Y\": \"2\"})\n",
        b"",
        Duration::ZERO,
    );
    assert_eq!(String::from_utf8_lossy(&out.stderr), "");
    assert_eq!(out.stdout, b"a\xffb1");
}
