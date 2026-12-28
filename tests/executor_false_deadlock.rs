//! TICKET-236 (wave 22 family B): a task parked on an Executor job's result channel is declared
//! deadlocked while `cancel()` cuts that job. The handle settles every round, so the
//! verdict is false. Ancestor: CPython `ThreadPoolExecutor` completes all 300 rounds.

use std::process::{Command, Stdio};
use std::time::Duration;

#[path = "support/child_end.rs"]
mod child_end;

use child_end::end_within;

/// One run of the fixture at `threads` workers; `Err` carries the run's stderr.
fn run_fixture(threads: &str) -> Result<(), String> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/executor_false_deadlock.chz"
    );
    let child = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("run")
        .arg(path)
        .env("CHEZZI_THREADS", threads)
        .env_remove("CHEZZI_SCHED_SEED")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn chezzi");
    let (status, _, err) = end_within(child, Duration::from_secs(60));
    if status.is_some_and(|s| s.success()) {
        Ok(())
    } else {
        Err(err)
    }
}

/// The false verdict is a race: on the debug binary one run ends clean in 7 of 120 runs, and 16
/// more blame main's `out.recv()` instead of the `parallel` block. Six runs over three worker
/// counts (`0` is the default count), every failure reported, leave neither outcome to chance.
#[test]
fn nursery_reader_of_cut_job_is_not_a_false_deadlock() {
    let failed: Vec<String> = ["2", "4", "0", "2", "4", "0"]
        .into_iter()
        .filter_map(|threads| run_fixture(threads).err())
        .collect();
    assert!(
        failed.is_empty(),
        "run failed: {}",
        failed.join("\nrun failed: ")
    );
}
