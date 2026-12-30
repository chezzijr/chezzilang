//! W13-26 (`docs/contributing/gaps.md`): a channel wake broadcast every PEER sched's idle workers.
//! `MnSched::wake_run_wide` (`src/vm/mod.rs`) calls `wake_key` on every other live sched once per
//! channel wake, and `wake_key` used to call `notify_waiters()` even when its bucket drain requeued
//! NO fiber. The pin runs a ping-pong inside an `Executor` job: a job's VM has no `mn`, so its
//! `parallel` builds a top-level eager sched that is a live peer of main's sched, whose workers sit
//! idle while main waits on `done.recv()`. Debug binary, 2026-09-18, 12 rounds: fixed 1,479-10,144
//! switches at T=2 and T=8; with `wake_key`'s `if n > 0` guard removed, 159,558-190,230. It used to
//! run the ping-pong four nested `parallel` / `spawn` levels deep, where each level built a private
//! eager sched. TICKET-131 made those levels fiber-owned scopes on main's sched, so that shape has no
//! peer: with the guard removed on top of TICKET-131 it ran the same distribution as without. Do not
//! move this pin back to a nested shape. Its leftover debug-only slow mode is W13-28.
//!
//! The originally filed diagnosis — that TICKET-128's handoff is filed into the WAKER's own `wid`
//! `runnext` and then stolen after `HANDOFF_GRACE` — was MEASURED FALSE under TICKET-130: zero
//! `runnext` steals, and all 399,999 handoffs were popped by their own worker. Do not re-derive a
//! fix from it.
//!
//! **Counts the work, not the clock**, same reasoning as `chezzi_pingpong_worker_scaling.rs`: each
//! extra wake the bug caused is a futex park/unpark, which shows up in the child's `ru_nvcsw`
//! (voluntary context switches). This avoids `tests/no_wall_clock_ratio_gates.rs`'s ban on dividing
//! two wall-clock samples.
//!
//! **Deliberately not in the `timing` program**, same reasoning as
//! `chezzi_pingpong_worker_scaling.rs`: this fixture burns real wall time at the high worker count,
//! which would destabilize timing gates sharing a program under `RUST_TEST_THREADS`.
//!
//! **Self-contained on purpose.** The pipeline gate copies only this file onto a checkout of base to
//! prove the bug is not already fixed there, so it does not reach into `tests/support/` or reuse
//! `chezzi_pingpong_worker_scaling.rs`'s private helper.

/// Runs the built `chezzi` with `args` at `CHEZZI_THREADS=threads` and returns its exit status,
/// stdout, and the child's own voluntary context switch count. Local copy of
/// `chezzi_pingpong_worker_scaling.rs`'s `run_counting_switches` (that file is not a library target,
/// and the gate runs this file standalone against base).
#[allow(clippy::zombie_processes)]
#[cfg(unix)]
fn run_counting_switches(args: &[&str], threads: &str) -> (std::process::ExitStatus, String, i64) {
    use std::io::Read;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Command, Stdio};

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.args(args);
    cmd.env("CHEZZI_THREADS", threads);
    cmd.stdout(Stdio::piped());
    cmd.stderr(Stdio::piped());

    let mut child = cmd.spawn().expect("spawn chezzi");
    let pid = child.id() as libc::pid_t;

    let mut stdout_pipe = child.stdout.take().expect("stdout piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr piped");
    let stdout_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout_pipe.read_to_string(&mut s);
        s
    });
    let stderr_reader = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr_pipe.read_to_string(&mut s);
        s
    });

    let mut status: libc::c_int = 0;
    let mut rusage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `pid` was just returned by `child.id()` for a process we own and have not yet waited
    // on; `&mut status`/`&mut rusage` are valid, appropriately-sized out-params for the call.
    let ret = unsafe { libc::wait4(pid, &mut status, 0, &mut rusage) };
    assert_eq!(ret, pid, "wait4({pid}) failed");

    let stdout = stdout_reader.join().expect("stdout reader thread");
    let _stderr = stderr_reader.join().expect("stderr reader thread");

    (
        std::process::ExitStatus::from_raw(status),
        stdout,
        rusage.ru_nvcsw as i64,
    )
}

/// W13-26 — the two worker counts this gate runs. The broadcast this pin guards costs switches at
/// BOTH counts, so each count is bounded on its own.
#[cfg(unix)]
const LOW_WORKERS: &str = "2";
#[cfg(unix)]
const HIGH_WORKERS: &str = "8";

/// W13-26 — message count. 20,000 round trips through the ping-pong takes under 2s at either worker
/// count on the DEBUG binary `cargo test` builds.
#[cfg(unix)]
const ROUND_TRIPS: i64 = 20_000;

#[cfg(unix)]
#[test]
fn a_ping_pong_in_an_executor_job_does_not_wake_the_main_scheds_idle_workers() {
    let dir = std::env::temp_dir().join(format!("chz-w13-26-peer-pingpong-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("peer_pingpong.chz");
    std::fs::write(
        &path,
        format!(
            "\
import Executor from std.concurrency.executor\n\n\
fn pp() {{\n    \
    ping := Channel[int](0)\n    \
    pong := Channel[int](0)\n    \
    parallel {{\n        \
        spawn {{\n            \
            for i in 0..{n} {{\n                \
                ping.send(i)\n                \
                n := pong.recv() else: panic(\"pong closed\")\n            }}\n        }}\n        \
        spawn {{\n            \
            for i in 0..{n} {{\n                \
                v := ping.recv() else: panic(\"ping closed\")\n                \
                pong.send(v)\n            }}\n        }}\n    }}\n}}\n\n\
fn pp_then(done: Channel[int]) {{\n    \
    pp()\n    \
    done.send(1)\n}}\n\n\
fn main() {{\n    \
    done := Channel[int](0)\n    \
    ex := Executor.new(1)\n    \
    ex.submit(fn(_): pp_then(done))\n    \
    parallel {{\n        \
        spawn {{\n            \
            _ := done.recv()\n        }}\n    }}\n    \
    ex.shutdown()\n    \
    print(\"done\")\n}}\n\n\
main()\n",
            n = ROUND_TRIPS
        ),
    )
    .expect("write program");

    let args = ["run", path.to_str().unwrap()];

    let (status_low, stdout_low, switches_low) = run_counting_switches(&args, LOW_WORKERS);
    assert!(
        status_low.success(),
        "chezzi run at {LOW_WORKERS} workers must exit 0: {stdout_low}"
    );
    assert_eq!(
        stdout_low.trim(),
        "done",
        "wrong output at {LOW_WORKERS} workers"
    );

    let (status_high, stdout_high, switches_high) = run_counting_switches(&args, HIGH_WORKERS);
    assert!(
        status_high.success(),
        "chezzi run at {HIGH_WORKERS} workers must exit 0: {stdout_high}"
    );
    assert_eq!(
        stdout_high.trim(),
        "done",
        "wrong output at {HIGH_WORKERS} workers"
    );

    let bound = 2 * ROUND_TRIPS;
    assert!(
        switches_low <= bound,
        "import Executor from std.concurrency.executor
a ping-pong inside an `Executor` job must not wake the idle workers of main's peer sched \
         once per message (W13-26): voluntary context switches at {LOW_WORKERS} workers = \
         {switches_low}; must be <= 2 x {ROUND_TRIPS} round trips = {bound}. `MnSched::wake_key` must \
         notify only when its bucket drain requeued a fiber; the unconditional `notify_waiters` \
         measured 159,558-190,230 at both counts."
    );
    assert!(
        switches_high <= bound,
        "import Executor from std.concurrency.executor
a ping-pong inside an `Executor` job must not wake the idle workers of main's peer sched \
         once per message (W13-26): voluntary context switches at {HIGH_WORKERS} workers = \
         {switches_high}; must be <= 2 x {ROUND_TRIPS} round trips = {bound}. `MnSched::wake_key` \
         must notify only when its bucket drain requeued a fiber; the unconditional `notify_waiters` \
         measured 159,558-190,230 at both counts."
    );

    let _ = std::fs::remove_dir_all(&dir);
}
