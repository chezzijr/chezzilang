//! VM tests: the plain-Chezzi `std.concurrency.executor` pool at the run level — a deadlock's
//! listing, the Go exit rule, and a job feeding a parked main. The pool's API itself is tested in
//! Chezzi (`tests/chz/stdlib/executor_std_test.chz`); these need a fatal run or the raw sink.
//! Split out of `src/vm/tests.rs`.

use super::*;
use crate::vm::tests::write_temp_chz;
use crate::vm::{run_capture, run_file};

/// One worker, and a job that submits a second job and `get()`s it: the worker waits for the inner
/// Task while the inner job waits in the queue behind it, and main waits on the outer Task. Every
/// task is blocked, so the run ends with the deadlock verdict (Go's `all goroutines are asleep`),
/// not a hang. The listing names the two channel waits and the worker's queue wait.
#[test]
fn a_one_worker_pool_whose_job_gets_another_job_deadlocks() {
    let src = "import Executor from std.concurrency.executor\n\
               import std.cancel\n\
               fn one(_: cancel.Token) -> int {\n\
               \x20   return 1\n\
               }\n\
               fn outer_job(ex: Executor) -> int {\n\
               \x20   inner := ex.submit(one)\n\
               \x20   return inner.get()\n\
               }\n\
               ex := Executor.new(1)\n\
               outer := ex.submit(fn(_): outer_job(ex))\n\
               outer.get()\n";
    let entry = write_temp_chz("executor_deadlock", src);
    let (_out, _err, res, _code) = run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    let e = res.expect_err("expected the deadlock verdict");
    assert!(
        e.message.contains("deadlock: every task is blocked"),
        "got: {}",
        e.message
    );
    let listing = e.parts().3.clone();
    assert!(
        listing.contains("recv() on an empty channel"),
        "the listing names the waits: {listing}"
    );
}

/// Go's exit rule: a pool the program never shuts down is a set of daemon workers, killed at
/// `main`'s end. With one worker asleep in the first job, none of the queued jobs runs.
#[test]
fn queued_jobs_do_not_run_when_main_ends() {
    let src = "import Executor from std.concurrency.executor\n\
               import std.time\n\
               fn job(i: int) {\n\
               \x20   time.sleep_ms(200)\n\
               \x20   print(\"job {i} ran\")\n\
               }\n\
               fn main() {\n\
               \x20   ex := Executor.new(1)\n\
               \x20   for i in 1..6 {\n\
               \x20       _ := ex.submit(fn(_): job(i))\n\
               \x20   }\n\
               \x20   print(\"main done\")\n\
               }\n\
               main()\n";
    assert_eq!(run_capture(src).expect("run"), "main done\n");
}

/// A job is a task like any other: main parked on `recv` is woken by the job's `send`, so the run
/// does not mistake it for a deadlock, and `shutdown()` then joins the worker.
#[test]
fn a_pool_job_feeds_a_parked_main() {
    let src = "import Executor from std.concurrency.executor\n\
               fn main() {\n\
               \x20   ch := Channel[int](0)\n\
               \x20   ex := Executor.new(1)\n\
               \x20   _ := ex.submit(fn(_): ch.send(42))\n\
               \x20   v := ch.recv() else: panic(\"ch closed\")\n\
               \x20   ex.shutdown()\n\
               \x20   print(v)\n\
               }\n\
               main()\n";
    assert_eq!(run_capture(src).expect("run"), "42\n");
}
