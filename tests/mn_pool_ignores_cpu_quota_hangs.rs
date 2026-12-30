//! TICKET-114: `vm::worker_count()` sizes the M:N pool from
//! `std::thread::available_parallelism()` (`src/vm/mod.rs`), which reflects CPU **affinity**, not a
//! cgroup CPU-bandwidth quota (`cpu.max`). Under a quota narrower than the host's core count, with
//! other load in the same cgroup, the pool is still as wide as the box, and 10 000 tiny CPU fibers
//! then hung to a 60 s bound: a stall, not a proportional slowdown.
//!
//! This runs the program of `tests/d3_thousands_of_cpu_fibers_cli.rs` through the built `chezzi` at its
//! DEFAULT worker count, in a `systemd-run --user --scope -p CPUQuota=400%` that also holds one busy
//! loop per core. The inner limit is 65 s.
//!
//! Until 2026-12-29 it ran `cargo test --lib` on a test that had moved out of the library. That
//! matched 0 tests and passed, so the test now also asserts what the program printed.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::support::child_end::drain;
use crate::support::cpu_fibers::CPU_FIBERS;
use crate::support::tmp_dir::TmpDir;

#[test]
fn d3_thousands_of_fibers_does_not_hang_under_a_narrow_cpu_quota() {
    let dir = TmpDir::new();
    let program = dir.write("cpu_fibers.chz", CPU_FIBERS);

    let unit = format!(
        "ticket114-d3-quota-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    );
    // Saturate the 4-core quota with unrelated CPU work FIRST (one busy loop per core) --
    // "anything else runs" alongside the VM's full-box-sized pool, without relying on incidental
    // load from other processes sharing the box.
    let hogs = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let cmd = format!(
        "for i in $(seq 1 {hogs}); do yes > /dev/null & done; \
         trap 'kill $(jobs -p) 2>/dev/null' EXIT; \
         timeout 65 \"$1\" run \"$2\""
    );
    let mut child = Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            "-u",
            &unit,
            "-p",
            "CPUQuota=400%",
            "--",
            "bash",
            "-c",
            &cmd,
            "bash",
            env!("CARGO_BIN_EXE_chezzi"),
        ])
        .arg(&program)
        .env_remove("CHEZZI_THREADS")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect(
            "spawn systemd-run --user --scope -p CPUQuota=400% \
             (is systemd-run on PATH and is a user session available?)",
        );

    // Not `end_within`: killing `systemd-run` leaves the busy loops, which keep the pipes open, so
    // nothing may wait for the readers after a kill.
    let out = drain(child.stdout.take().unwrap());
    let err = drain(child.stderr.take().unwrap());
    let start = Instant::now();
    // 75s outer bound: 65s inner `timeout` + headroom for `systemd-run` startup.
    let bound = Duration::from_secs(75);
    loop {
        if let Some(status) = child.try_wait().expect("poll child") {
            let stdout = String::from_utf8_lossy(&out.join().unwrap()).into_owned();
            let stderr = String::from_utf8_lossy(&err.join().unwrap()).into_owned();
            assert!(
                status.success(),
                "10k CPU-bound fibers exited {:?} under a 4-core CPUQuota (124 = the 65 s limit)\n\
                 stdout: {stdout}\nstderr: {stderr}",
                status.code(),
            );
            assert_eq!(stdout, "10000\n", "stderr: {stderr}");
            return;
        }
        if start.elapsed() > bound {
            let _ = child.kill();
            let _ = child.wait();
            panic!(
                "10k CPU-bound fibers did not complete within {:?} under a 4-core CPUQuota \
                 (M:N pool sized to available_parallelism(), ignoring the cgroup quota)",
                bound
            );
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}
