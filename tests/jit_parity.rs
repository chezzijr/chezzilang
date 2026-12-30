#![cfg(feature = "jit")]
// The `#[path]`-included `src/difftest` tests carry wildcard arms; the lib's
// `cfg_attr(test, allow(...))` does not reach an integration crate. `tests/difftest.rs` does the same.
#![allow(clippy::wildcard_enum_match_arm)]
//! DEC-301 Task 5 — the JIT parity gate.
//!
//! Runs the interpreter and the JIT on the same inputs and compares **raw bytes** (stdout,
//! stderr, exit code). The JIT is the default engine because this gate is green at the default
//! worker count and at `CHEZZI_THREADS=2`.
//!
//! Two engines, one binary: the default build starts with the JIT on, and `CHEZZI_JIT=0`
//! runs the interpreter (the one runtime override in `src/vm/exec.rs`). The CPython differential
//! engine is pulled in by `#[path]`, exactly as `tests/difftest.rs` does, so the generated corpus
//! is the same one the semantic oracle uses.

#[path = "support/mod.rs"]
mod support;

use crate::support::chz_dirs;

#[path = "../src/difftest/mod.rs"]
mod difftest;

use difftest::generate::gen_program;
use difftest::run::{Capture, RunErr, run_one};
use difftest::{Features, emit_chezzi};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

const RUN_TIMEOUT: Duration = Duration::from_secs(60);

fn chezzi() -> &'static str {
    env!("CARGO_BIN_EXE_chezzi")
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The clean child environment: no inherited test stress switches.
fn base_cmd(interpreter: bool, threads: Option<&str>) -> Command {
    let mut cmd = Command::new(chezzi());
    // `env_remove` first: the parent `cargo test` process may carry one of these.
    cmd.env_remove("CHEZZI_THREADS");
    cmd.env_remove("CHEZZI_JIT");
    cmd.env_remove("CHEZZI_GC_STRESS");
    // One seed for both engines: the suite's concurrent tests pick their interleaving from it, so a
    // seed-dependent difference is a real finding rather than a scheduling accident.
    cmd.env("CHEZZI_SCHED_SEED", "1");
    // Compile every eligible proto on its first entry: a short test never gets hot.
    cmd.env("CHEZZI_JIT_HOT", "0");
    if interpreter {
        cmd.env("CHEZZI_JIT", "0");
    }
    if let Some(n) = threads {
        cmd.env("CHEZZI_THREADS", n);
    }
    cmd
}

fn run_cli(args: &[&str], interpreter: bool, threads: Option<&str>) -> Output {
    let mut cmd = base_cmd(interpreter, threads);
    chz_dirs::set_build_mode(&mut cmd);
    cmd.args(args).output().expect("spawn chezzi")
}

fn tail(out: &Output) -> String {
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let mut lines: Vec<&str> = stdout.lines().rev().take(30).collect();
    lines.reverse();
    // A `chezzi test` report names a failed test anywhere in it, not only in its tail.
    let failed: Vec<&str> = stdout
        .lines()
        .filter(|l| {
            ["FAIL ", "ERROR ", "TIMED-OUT ", "OVER-MEMORY "]
                .iter()
                .any(|p| l.starts_with(p))
        })
        .collect();
    format!(
        "exit: {:?}\n--- failed ---\n{}\n--- stdout (tail) ---\n{}\n--- stderr ---\n{}",
        out.status.code(),
        failed.join("\n"),
        lines.join("\n"),
        stderr
    )
}

/// The first line that differs between two reports, so a suite failure names one test instead of
/// pasting two full reports.
fn first_difference(a: &[u8], b: &[u8]) -> String {
    let a_lines: Vec<&[u8]> = a.split(|&c| c == b'\n').collect();
    let b_lines: Vec<&[u8]> = b.split(|&c| c == b'\n').collect();
    for i in 0..a_lines.len().max(b_lines.len()) {
        let (x, y) = (
            a_lines.get(i).copied().unwrap_or(b""),
            b_lines.get(i).copied().unwrap_or(b""),
        );
        if x != y {
            return format!(
                "first differing line {}:\n  interpreter: {:?}\n  JIT:         {:?}",
                i + 1,
                String::from_utf8_lossy(x),
                String::from_utf8_lossy(y)
            );
        }
    }
    "no differing line (the byte streams differ past the last line)".to_string()
}

/// `chezzi test tests/chz` on both engines at one worker count. The report bytes are compared in
/// full (`--show-output` includes what each passing test printed), so a divergence in output a test
/// prints but does not assert also fails the gate. Both sides must also exit 0. The report is the same
/// for every `--jobs`, so the 8 only makes the run shorter.
fn assert_suite(threads: Option<&str>) {
    let suite = root().join("tests/chz");
    let suite = suite.to_str().expect("utf-8 path");
    let args = [
        "test",
        "--jobs=8",
        "--timeout=120000",
        "--show-output",
        suite,
    ];
    let interp = run_cli(&args, true, threads);
    let jit = run_cli(&args, false, threads);
    assert!(
        interp.status.success(),
        "interpreter suite failed at threads={threads:?}\n{}",
        tail(&interp)
    );
    assert!(
        jit.status.success(),
        "JIT suite failed at threads={threads:?}\n{}",
        tail(&jit)
    );
    assert!(
        interp.stdout == jit.stdout,
        "suite stdout differs at threads={threads:?}\n{}",
        first_difference(&interp.stdout, &jit.stdout)
    );
    assert!(
        interp.stderr == jit.stderr,
        "suite stderr differs at threads={threads:?}\n{}",
        first_difference(&interp.stderr, &jit.stderr)
    );
}

#[test]
fn the_chz_suite_matches_at_the_default_worker_count() {
    assert_suite(None);
}

#[test]
fn the_chz_suite_matches_at_two_workers() {
    assert_suite(Some("2"));
}

/// The parity run's private scratch dir, one per test process: two concurrent gates share `/tmp`,
/// and the same seed name would otherwise tear one run's generated program under the other.
fn scratch_dir() -> PathBuf {
    std::env::temp_dir().join(format!("chezzi-jit-parity-{}", std::process::id()))
}

/// One generated program on both engines, raw bytes.
fn assert_seed(seed: u64, threads: Option<&str>, tag: &str) {
    let program = gen_program(seed, Features::full());
    let src = emit_chezzi::emit(&program);
    let dir = scratch_dir();
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join(format!("seed_{seed}_{tag}.chz"));
    std::fs::write(&path, src.as_bytes()).expect("write generated program");

    let capture = |interpreter: bool| -> Capture {
        let mut cmd = base_cmd(interpreter, threads);
        cmd.arg("run").arg(&path);
        match run_one(&mut cmd, RUN_TIMEOUT) {
            Ok(c) => c,
            Err(RunErr::TimedOut) => panic!("seed {seed} timed out (threads={threads:?})"),
            Err(RunErr::CouldNotRun(e)) => panic!("seed {seed} could not run: {e}"),
        }
    };
    let interp = capture(true);
    let jit = capture(false);
    // The arm proves nothing if the oracle itself never ran the program: an emitter regression that
    // makes both engines reject the source would otherwise "match" on the same compile error.
    assert_eq!(
        interp.code,
        Some(0),
        "seed {seed} did not exit 0 on the interpreter (threads={threads:?})\n--- stderr ---\n{}",
        String::from_utf8_lossy(&interp.stderr)
    );
    assert_eq!(
        interp.stdout,
        jit.stdout,
        "seed {seed} stdout differs (threads={threads:?})\n--- interpreter ---\n{}\n--- jit ---\n{}",
        String::from_utf8_lossy(&interp.stdout),
        String::from_utf8_lossy(&jit.stdout)
    );
    assert_eq!(
        interp.stderr, jit.stderr,
        "seed {seed} stderr differs (threads={threads:?})"
    );
    assert_eq!(
        interp.code, jit.code,
        "seed {seed} exit code differs (threads={threads:?})"
    );
}

#[test]
fn the_cpython_corpus_matches_on_both_engines() {
    for seed in 0..120 {
        assert_seed(seed, None, "default");
    }
}

#[test]
fn the_cpython_corpus_matches_at_two_workers() {
    for seed in 0..60 {
        assert_seed(seed, Some("2"), "t2");
    }
}

/// Compare the hot benches' raw output on both engines, compiled from the first entry and at the
/// default heat threshold, where a loop moves to compiled code while it runs.
#[test]
fn the_hot_benches_match_on_both_engines() {
    for name in ["fib", "loop", "list", "primes", "str"] {
        let path = root().join(format!("benches/chz/{name}.chz"));
        let path = path.to_str().expect("utf-8 path");
        let interp = base_cmd(true, None)
            .arg("run")
            .arg(path)
            .output()
            .expect("spawn chezzi run");
        assert!(
            interp.status.success(),
            "bench {name} (interpreter) failed\n{}",
            tail(&interp)
        );
        for default_heat in [false, true] {
            let mut cmd = base_cmd(false, None);
            if default_heat {
                cmd.env_remove("CHEZZI_JIT_HOT");
            }
            let jit = cmd.arg("run").arg(path).output().expect("spawn chezzi run");
            assert!(
                jit.status.success(),
                "bench {name} (JIT, default_heat={default_heat}) failed\n{}",
                tail(&jit)
            );
            assert_eq!(
                interp.stdout, jit.stdout,
                "bench {name} stdout differs between engines (default_heat={default_heat})"
            );
            assert_eq!(
                interp.stderr, jit.stderr,
                "bench {name} stderr differs between engines (default_heat={default_heat})"
            );
            assert_eq!(
                interp.status.code(),
                jit.status.code(),
                "bench {name} exit code differs (default_heat={default_heat})"
            );
        }
    }
}

/// C4/S1 — a compiled callee's loop must not hold a worker past its reduction budget. `spin` is
/// reached through a compiled `run_it`, so its back-edge polls at `jit_nest > 0` and must yield
/// the chain there (`CALL_YIELD`, `spin`'s frame parked at its loop header), so the dispatcher can
/// yield the fiber. The sibling `ping` then runs, prints,
/// and exits the run. One worker makes the starvation visible; without the yield the JIT run hangs
/// until this test's timeout.
#[test]
fn a_nested_compiled_loop_yields_to_a_sibling_on_one_worker() {
    let dir = scratch_dir();
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let path = dir.join("nested_spin.chz");
    let src = "\
import std.os

fn spin() -> int {
    i := 0
    while true {
        i += 1
    }
    return i
}

fn run_it() -> int {
    return spin()
}

fn ping() {
    print(\"ping\")
    os.exit(0)
}

fn main() {
    parallel {
        spawn run_it()
        spawn ping()
    }
}

main()
";
    std::fs::write(&path, src.as_bytes()).expect("write program");
    let capture = |interpreter: bool| -> Capture {
        let mut cmd = base_cmd(interpreter, Some("1"));
        cmd.arg("run").arg(&path);
        match run_one(&mut cmd, Duration::from_secs(20)) {
            Ok(c) => c,
            Err(RunErr::TimedOut) => panic!(
                "one worker: the nested compiled loop never yielded (interpreter={interpreter})"
            ),
            Err(RunErr::CouldNotRun(e)) => panic!("could not run: {e}"),
        }
    };
    let interp = capture(true);
    let jit = capture(false);
    assert_eq!(
        jit.stdout, interp.stdout,
        "nested-loop stdout differs between engines"
    );
    assert_eq!(interp.code, Some(0), "interpreter exit code");
    assert_eq!(jit.code, Some(0), "JIT exit code");
    assert_eq!(
        String::from_utf8_lossy(&jit.stdout),
        "ping\n",
        "the sibling task must print before the run exits"
    );
}
