//! A `chezzi test <file>` run under `CHEZZI_GC_STRESS=1` (every instruction boundary requests a
//! collection), bounded by a deadline. A value that a collection should keep but frees reads back
//! as a `dangling GcRef` panic or a reused slot, so the run fails. A run that outlives the bound is
//! killed and FAILS. It is never retried. Include it with
//! `#[path = "support/stressed_chz.rs"] mod stressed_chz;`.

use std::process::{Command, Stdio};
use std::time::Duration;

#[path = "child_end.rs"]
mod child_end;

use child_end::end_within;

/// The bound on one run. A stressed run of a spec file takes seconds in a debug build.
const LIMIT: Duration = Duration::from_secs(120);

/// Run `file` (relative to the crate root) at `threads` workers, at scheduler seed `seed` (`None`:
/// unseeded), and assert that every test in it passes.
pub fn assert_stressed_pass(file: &str, threads: &str, seed: Option<&str>) {
    let label = format!("{file} T={threads} seed={seed:?}");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["test", file])
        .env("CHEZZI_GC_STRESS", "1")
        .env("CHEZZI_THREADS", threads)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match seed {
        Some(n) => {
            cmd.env("CHEZZI_SCHED_SEED", n);
        }
        None => {
            cmd.env_remove("CHEZZI_SCHED_SEED");
        }
    }
    let child = cmd.spawn().expect("spawn chezzi");
    let (status, out, err) = end_within(child, LIMIT);
    let Some(status) = status else {
        panic!("{label}: no exit within {LIMIT:?} under CHEZZI_GC_STRESS=1");
    };
    assert!(
        status.success() && out.contains(" 0 failed, 0 errored") && !out.contains("file error"),
        "{label}: exit {status}\nstdout:\n{out}\nstderr:\n{err}"
    );
}
