//! `tests/support/child_end.rs`: the wait that every test uses to end a child process it reads.
#![cfg(unix)]

use std::process::{Command, Stdio};
use std::time::Duration;

#[path = "support/child_end.rs"]
mod child_end;

use child_end::end_within;

/// A child blocks on a full pipe, so a wait that reads only after the end takes this one for a hang.
#[test]
fn a_child_that_writes_more_than_a_pipe_holds_ends_with_all_its_output() {
    let child = Command::new("sh")
        .args([
            "-c",
            "head -c 300000 /dev/zero | tr '\\0' x | tee /dev/stderr",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sh");
    let (status, out, err) = end_within(child, Duration::from_secs(10));
    assert!(status.is_some_and(|s| s.success()), "{status:?}");
    let want = "x".repeat(300_000);
    assert!(out == want, "stdout has {} bytes", out.len());
    assert!(err == want, "stderr has {} bytes", err.len());
}

#[test]
fn a_child_that_outlives_the_limit_is_killed() {
    let child = Command::new("sleep")
        .arg("600")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn sleep");
    let (status, out, err) = end_within(child, Duration::from_millis(100));
    assert_eq!((status, out.as_str(), err.as_str()), (None, "", ""));
}
