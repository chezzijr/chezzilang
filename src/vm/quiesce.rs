//! The run's deadlock count and run-wide halts.
//!
//! Go's detector (`fatal error: all goroutines are asleep - deadlock!`): [`Awake`] counts the
//! tasks of the run that are not asleep. It changes only at a task's start, park, wake and end;
//! the -1 that takes it to 0 with tasks still alive calls [`super::MnSched::on_deadlock`], the one
//! verdict. [`QuiesceState`] holds the count, the run's listing and the run-wide halts (`os.exit`,
//! a job's hard abort, the latched verdict) every party reads through [`QuiesceState::run_halt`].
//!
//! # Not a `static`
//!
//! Per-run state, held behind an `Arc` on the `Vm` and shared with every worker by
//! `Vm::spawn_worker`, exactly like [`ExecRegistry`] and for exactly the same reason: `cargo test`
//! runs many programs concurrently in ONE process, and a process-global registry would let one run's
//! state be counted against another run's.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

/// TICKET-223 — the latched deadlock verdict ([`QuiesceState::latch_deadlock`]).
#[derive(Default)]
struct DeadlockCell {
    decided: bool,
    /// The latched verdict's id: each latch takes the next, so a `chezzi test` test's verdict
    /// and a later test's are told apart ([`QuiesceState::verdict`]).
    id: u64,
}

/// One task in `Awake`'s `alive` half (the high 32 bits); `awake` is the low 32 bits.
const ONE_ALIVE: u64 = 1 << 32;

/// The run's count of tasks that are not asleep, Go's `checkdead` count: `alive` tasks (started,
/// not ended) and `awake` tasks among them (not parked in a bucket or at a join). It changes only
/// at a task's start, park, wake and end, through the four methods below, which are its only
/// writers. Both halves live in one atomic word, so every change is one RMW and every reader sees
/// both at one instant. A task waiting in place (main at a party wait, a demoted waiter) stays
/// awake: its wakers only notify a condvar. A wake adds its +1 inside the lock hold that
/// publishes it, before the waker can park or end, as Go's `goready` runs before the M goes idle.
///
/// `awake` reaching 0 while `alive > 0` means every task is asleep: the caller whose write took
/// it there runs the run's verdict ([`super::MnSched::on_deadlock`]).
///
/// A pending timer is a task of the count while a task is parked on it
/// ([`super::core::ChannelCore::timer_wait`]), as Go 1.23's `checkdead` counts a timer only while
/// a goroutine waits on its channel: a timer a `wait` left behind keeps nothing awake.
#[derive(Default)]
pub(super) struct Awake(AtomicU64);

impl Awake {
    /// `n` new tasks, awake: before their parent continues.
    pub(super) fn task_started(&self, n: usize) {
        if n > 0 {
            let d = n as u64 * (ONE_ALIVE + 1);
            Self::check(self.0.fetch_add(d, Ordering::SeqCst) + d);
        }
    }

    /// An awake task ended. True when that took `awake` to 0 with tasks still alive.
    pub(super) fn task_ended(&self) -> bool {
        let prev = self.0.fetch_sub(ONE_ALIVE + 1, Ordering::SeqCst);
        debug_assert!(prev & u64::from(u32::MAX) > 0, "an ended task was awake");
        Self::verdict(prev.wrapping_sub(ONE_ALIVE + 1))
    }

    /// An awake task parked: after its wait is registered, under the bucket's lock. True when
    /// that took `awake` to 0 with tasks still alive.
    pub(super) fn asleep(&self) -> bool {
        let prev = self.0.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(prev & u64::from(u32::MAX) > 0, "a parking task was awake");
        Self::verdict(prev.wrapping_sub(1))
    }

    /// `n` parked tasks made runnable, inside the lock hold that requeues them.
    pub(super) fn woken(&self, n: usize) {
        if n > 0 {
            Self::check(self.0.fetch_add(n as u64, Ordering::SeqCst) + n as u64);
        }
    }

    /// Whether every alive task is asleep now: the verdict's own condition, read again by
    /// [`super::MnSched::on_deadlock`] after its deadline drains.
    pub(super) fn all_asleep(&self) -> bool {
        Self::verdict(self.0.load(Ordering::SeqCst))
    }

    /// Whether the count drains to no task alive within 2 s: the run's end, for a debug assert.
    /// It waits because a token task (a deferred wake, a task's end with its wakes) is released
    /// just after the wake it covers, so the woken main can reach its end first.
    pub(super) fn drains(&self) -> bool {
        let until = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while self.0.load(Ordering::SeqCst) != 0 {
            if std::time::Instant::now() > until {
                return false;
            }
            std::thread::yield_now();
        }
        true
    }

    /// `awake <= alive` after a write.
    fn check(now: u64) {
        debug_assert!(
            now & u64::from(u32::MAX) <= now >> 32,
            "awake {} > alive {}",
            now & u64::from(u32::MAX),
            now >> 32
        );
    }

    fn verdict(now: u64) -> bool {
        Self::check(now);
        now & u64::from(u32::MAX) == 0 && now >> 32 > 0
    }
}

/// The run's registry of blocked parties. One per `Vm::new`, shared by `Arc` with every worker.
#[derive(Default)]
pub(super) struct QuiesceState {
    /// The run's awake count. Each `SchedCore` of the run holds the same `Arc`
    /// ([`super::MnSched::join_run`]).
    pub(super) awake: Arc<Awake>,
    /// The run's deadlock listing: every task the verdict cut, added at its cut. Each `SchedCore` of
    /// the run holds the same `Arc` ([`MnSched::join_run`]).
    pub(super) listing: Arc<super::deadlock::Listing>,
    /// The one latch between the deadlock verdict and the `--timeout` deadline timer, a waker
    /// the count does not hold ([`super::MnSched::arm_deadline_wake`]). The verdict holds it from
    /// its deadline drains to its latch; the timer holds it while it requeues, and requeues nothing
    /// once the verdict latched. So whichever takes it first wins: the verdict never latches over a
    /// task the timer requeued, and the timer never requeues a task the verdict lists. Taken with no
    /// lock held; a `SchedCore` lock is taken under it.
    verdict_gate: Mutex<()>,
    /// The run's root sched while its root fiber runs ([`super::Vm::run_root`]): its workers are
    /// the run's one set of runner threads, and they run the Executors' jobs too (Go: one pool of
    /// Ms), so an Executor starts no thread of its own while a host is set.
    host: Mutex<std::sync::Weak<super::MnSched>>,
    /// Every Executor sched of the run, by `Weak`: the scheds whose runnable fibers an idle host
    /// worker takes ([`Self::runnable_guest`]). A leaf lock: nothing is locked under it.
    guests: Mutex<Vec<std::sync::Weak<super::MnSched>>>,
    /// Where the next [`Self::runnable_guest`] scan starts: the guest a scan last found, so a
    /// visit that gives its thread back to another guest hands it to that one.
    guest_turn: std::sync::atomic::AtomicUsize,
    /// The run-wide `os.exit` request (W7-47). `os.exit` writes `pending_exit` on whichever `Vm` ran
    /// the native, which for an eager `Executor` job is that job's isolated worker — a value nobody
    /// observes until the join. A party blocked in a socket/channel wait never reaches the join, so
    /// the request is published HERE too, where every blocking loop can see it (`Vm::run_exit_err`).
    ///
    /// **`Mutex<Option<i32>>`, not an `AtomicI32`**: this struct derives `Default`, and an atomic
    /// would default to `0` — i.e. "exit code 0 is pending" on every fresh run.
    ///
    /// **The cell is per-RUN, and `chezzi test` treats each `test fn` as its own run** — one `Vm` is
    /// built per test FILE and reused across every test in it (`invoke_all`), so without a reset a
    /// `test fn` that calls `os.exit` would latch the cell and halt every LATER test that blocks.
    /// [`Vm::invoke_test`] clears it, beside the other per-test resets.
    exit: Mutex<Option<i32>>,
    /// TICKET-270, TICKET-284 — the exit output in flight ([`ExitOrigins`]). A flush of finished
    /// output ([`super::MnSched::take_finished_streams`]) waits on `exit_origins_cv` until `open` is
    /// 0, so it never reads a slot before the exit output that belongs there. [`Self::clear_exit`]
    /// does not reset it: each party ends its own count when it stores its slot.
    exit_origins: Mutex<ExitOrigins>,
    exit_origins_cv: std::sync::Condvar,
    /// gaps.md W7-57 — the lock-free mirror of `exit.is_some()`, for the two CPU-side checkpoints that
    /// cannot afford a mutex: `jump_checked`'s loop back-edge (sampled 1/1024) and `guarded`'s
    /// per-element native-HOF re-entry. A party that is spinning in a loop or grinding through a
    /// `map`/`fold` reaches no blocking wait at all, so the `Mutex<Option>` above — read only by the
    /// demote/poll loops — never reaches it and the run hangs forever, or finishes work Go would not.
    ///
    /// Stored **`Release` AFTER** the code, at the start of [`super::Vm::halt_run`] (before the
    /// scheds are halted), and loaded `Acquire` — which publishes the code to whoever reads `true`,
    /// and nothing more. The window left is the gap between the cell store and this store: a
    /// function entry, a loop back-edge and the return of a call that held its thread
    /// (`Vm::return_halts`) read the hint and miss a halt published in it, and see it at their next
    /// read; a `defer` pop reads the cell itself for that reason (`stmt.rs` `has_next_deferred`,
    /// TICKET-213). **It does NOT order the two rungs against each other**: an acquire orders only
    /// the reads that FOLLOW it, and both CPU checkpoints read cancel BEFORE exit, so a stale
    /// `cancel == false` beside `exit == true` is a legal interleaving. An earlier revision leaned on
    /// that ordering to keep a scoped fiber on the `Cancelled` path and it was simply wrong — measured
    /// as a sibling `defer` running 2/8 times, once truncated mid-body. [`super::Vm::exit_halt`]
    /// decides from the flag's PRESENCE instead, which needs no ordering at all.
    ///
    /// **Only ever a HINT.** The `exit` `Mutex` above is the authority: every reader confirms
    /// `pending()` before acting, so a stale `true` costs one uncontended lock per 1024 back-edges and
    /// nothing else. [`clear_exit`](Self::clear_exit) still clears it (paired with the cell it
    /// mirrors, and it saves that lock), but correctness does not rest on that store — it rests on the
    /// cell, which every `chezzi test` entry point resets via `Vm::reset_for_invoke`.
    run_halt_hint: AtomicBool,
    /// TICKET-208 — the `--max-heap` abort of an `Executor` job: the second cause of a run-wide
    /// halt, beside `exit`. Read through the one funnel `Vm::run_exit_err`, taken by a ranker
    /// ([`Self::take_faults`]).
    run_fault: Mutex<RunFaultCell>,
    /// Wakes [`Self::await_run_halt`] when the publisher's teardown is over.
    run_fault_cv: std::sync::Condvar,
    /// TICKET-223 — the deadlock verdict, the third cause of a run-wide halt. Latched once by
    /// [`Self::decide`] under the party lock; read through `Vm::run_exit_err`; its report is taken
    /// by `Vm::rank_end` (a test's, by the runner). Reset only by [`Self::clear_verdict`].
    deadlock: Mutex<DeadlockCell>,
    /// Main ended with daemons alive ([`RunHalt::MainEnded`]). Stored before main leaves the awake
    /// count, so no verdict can latch on the daemons it leaves asleep ([`Self::latch_deadlock`]).
    main_ended: AtomicBool,
    /// `chezzi test`'s daemon groups, from the first test on (`Vm::open_test_daemons`); `None`
    /// under `chezzi run`. THE owner of which group a daemon's fault belongs to
    /// ([`Self::publish_daemon_fault`]).
    pub(super) file_daemons: Mutex<Option<TestGroups>>,
    /// The fault of the running test's daemon. It halts that test alone, so no party reads it as a
    /// run halt: [`Self::run_halt`] stays `Running` and the file's daemons keep serving. Taken by
    /// `Vm::rank_sourced`, through [`Self::take_faults`].
    test_fault: Mutex<Option<(super::RuntimeError, Vec<super::TraceFrame>, u64)>>,
    /// A daemon outside every test faulted: the runner starts no further test in this file.
    file_ended: AtomicBool,
    /// `chezzi test` — the order faults were recorded in ([`Self::next_fault_seq`]): each cell
    /// entry and the running invoke's own fault take the next, so the runner lists them in order.
    fault_seq: AtomicU64,
    /// The running invoke's own fault's stamp, `0` while it has none: taken by its root fiber's
    /// first uncaught fault, cleared by `Vm::reset_for_invoke`.
    own_seq: AtomicU64,
    /// The stamp of the invoke's `--max-heap` abort, `0` before it: taken at the trip
    /// ([`Self::over_memory_trip`]), shared by every party's copy ([`Self::seq_of`]). Cleared with
    /// the latch.
    over_memory_seq: AtomicU64,
    /// The heap's sweep of that trip ([`Self::begin_trip`]). Read only after a trip.
    trip_sweep: std::sync::atomic::AtomicU32,
    /// TICKET-211 — runner threads of this run inside `Vm::mn_worker_loop` right now, one per OS
    /// thread however deep its loops nest (`sched::RunnerCount`). Test-only.
    #[cfg(test)]
    pub(super) runner_threads: std::sync::atomic::AtomicUsize,
    /// TICKET-211 — the high-water mark of `runner_threads`. Test-only.
    #[cfg(test)]
    pub(super) peak_runner_threads: std::sync::atomic::AtomicUsize,
    /// TICKET-211 — runner OS threads this run started (`sched::spawn_runner_thread`). Test-only.
    #[cfg(test)]
    pub(super) runner_spawns: std::sync::atomic::AtomicUsize,
    /// TICKET-230 — this run's runner permit holders, now and at peak (`width::WidthProbe`).
    /// Test-only.
    #[cfg(test)]
    pub(super) width_probe: Arc<super::width::WidthProbe>,
}

/// One job fault's state. One abort is one publish, one teardown and one report, however many
/// jobs end carrying a copy of it.
#[derive(Default)]
struct RunFaultCell {
    /// The fault and its stamp ([`QuiesceState::next_fault_seq`]), until a ranker takes it.
    fault: Option<(super::RuntimeError, Vec<super::TraceFrame>, u64)>,
    /// The run is halted by a job fault. Outlives the report: tasks still unwind after it, and a
    /// join reads this to stop waiting ([`RunHalt::ends_join`]). Reset by `clear_exit`.
    raised: bool,
    /// The publisher has not finished `Vm::halt_run`. The report waits for it: a teardown that
    /// lands later would cancel the reap that follows the report.
    halting: bool,
}

/// A `chezzi test` file's daemon groups: the file's (module top level, `before_all`, `after_all`,
/// a suite constructor) and the running test's.
pub(super) struct TestGroups {
    pub(super) file: super::DaemonGroup,
    pub(super) test: Option<OpenTest>,
}

/// The running test: the daemon group a new `spawn` joins NOW, the groups it owned before a
/// cleanup phase began, and whether it is ending: its `after_each` or its reap began, so no fault
/// cuts the cleanup or the reap's joins. The fault still waits for the test's ranker
/// (`Vm::rank_sourced`).
pub(super) struct OpenTest {
    /// The body's group, then (from `mark_test_ending`) the `after_each`'s fresh group. A body
    /// daemon's fault trips ITS group's cancel, so a cleanup that spawns new daemons needs one
    /// whose scope is not already cancelled (owner, 2026-12-02).
    pub(super) group: super::DaemonGroup,
    /// Groups this test no longer spawns into, still its own: cancelled and joined with `group` at
    /// the reap, and a fault from one is still this test's.
    pub(super) ended: Vec<super::DaemonGroup>,
    /// Its nested tests that started and whose daemons did not end with them yet: the reap ends
    /// those of a cancelled one. A fault from one is that nested test's.
    pub(super) nested: Vec<Arc<super::test_run::TestRec>>,
    pub(super) ending: bool,
}

impl OpenTest {
    /// Retire the group new daemons join, for a cleanup that starts after its cancel was or will be
    /// tripped. Returns the fresh group the cleanup spawns into.
    pub(super) fn fresh_group(&mut self) -> super::DaemonGroup {
        let fresh = super::DaemonGroup::default();
        self.ended
            .push(std::mem::replace(&mut self.group, Arc::clone(&fresh)));
        fresh
    }

    /// The nested test whose daemons run in the group `is` names.
    fn nested_owner(
        &self,
        is: impl Fn(&super::DaemonGroup) -> bool,
    ) -> Option<&Arc<super::test_run::TestRec>> {
        self.nested
            .iter()
            .find(|t| t.daemon_groups().into_iter().any(&is))
    }
}

/// How far a published job fault halts ([`super::MnSched::publish_job_fault`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum FaultReach {
    /// The whole run ([`super::Vm::halt_run`]).
    Run,
    /// The running test's parties ([`super::Vm::halt_test`]).
    Test,
}

/// TICKET-219 — the kind of run-wide halt in force ([`QuiesceState::run_halt`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum RunHalt {
    Running,
    /// A job's `--max-heap` abort: every `defer` still runs whole.
    Fault,
    /// An `os.exit`: no `defer` runs in any party.
    Exit,
    /// TICKET-223 — a latched deadlock verdict: no `defer` runs (TICKET-152), no handle settles.
    Deadlock,
    /// Main ended with daemons alive (Go): they die where they are. No `defer` runs, nothing
    /// settles, nothing is reported, and the run's exit status stays main's.
    MainEnded,
}

impl RunHalt {
    /// THE answer to which halts cut a `defer`: an exit (TICKET-213), a latched verdict
    /// (TICKET-152) and main's end stop a running `defer` and every queued one; a job fault waits
    /// for the cleanup. `Vm::run_halt_due` and `Vm::has_next_deferred` read it.
    pub(super) fn cuts_cleanup(self) -> bool {
        matches!(self, RunHalt::Exit | RunHalt::Deadlock | RunHalt::MainEnded)
    }

    /// Is this halt due for a party that is (`in_defer`) or is not inside a `defer`? Every halt that
    /// cuts a `defer` is; a job fault waits for the `defer` to end. `Vm::run_halt_due` and the
    /// park gap of a settling Executor join (`MnSched::park_daemon_join`) read it.
    pub(super) fn due(self, in_defer: bool) -> bool {
        self.cuts_cleanup() || (self == RunHalt::Fault && !in_defer)
    }

    /// Does this halt end a nursery join's wait for its children? As in Go, nothing waits for a
    /// task once the run is over: its workers leave, so a queued child may never run. A deadlock
    /// verdict is not one: it ends the join's children itself, and they settle.
    pub(super) fn ends_join(self) -> bool {
        match self {
            RunHalt::Fault | RunHalt::Exit | RunHalt::MainEnded => true,
            RunHalt::Running | RunHalt::Deadlock => false,
        }
    }
}

impl QuiesceState {
    /// Publish an `os.exit`. First writer wins, exactly like Go: whichever `os.Exit` runs first sets
    /// the status, and a later one cannot rewrite it.
    pub(super) fn request_exit(&self, code: i32) {
        let mut g = self.exit.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(test)]
        let hold = code == RUN_END_WINDOW_EXIT && g.is_none();
        g.get_or_insert(code);
        drop(g);
        #[cfg(test)]
        if hold {
            hold_run_end_window();
        }
    }

    /// The code a party that reads the run-wide halt exits with, if any: an `os.exit`'s, or `0` for
    /// a daemon after main's end. A daemon's code reaches no status: the driver reads main's own.
    pub(super) fn pending(&self) -> Option<i32> {
        self.exit_code()
            .or(self.main_ended.load(Ordering::SeqCst).then_some(0))
    }

    fn exit_code(&self) -> Option<i32> {
        *self.exit.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Main ended with daemons alive. The caller then runs `Vm::halt_run`.
    pub(super) fn end_main(&self) {
        self.main_ended.store(true, Ordering::SeqCst);
    }

    /// TICKET-270 — a fiber called `os.exit`. The host `request_exit` calls this BEFORE it publishes
    /// the code, so a joiner that reads the code also sees the count.
    pub(super) fn begin_exit_origin(&self) {
        let mut g = self.exit_origins.lock().unwrap_or_else(|e| e.into_inner());
        g.open += 1;
    }

    /// TICKET-270 — an exiting fiber's `MnSched::finish` returned: its slot holds its output.
    pub(super) fn end_exit_origin(&self) {
        let mut g = self.exit_origins.lock().unwrap_or_else(|e| e.into_inner());
        g.open = g.open.saturating_sub(1);
        drop(g);
        self.exit_origins_cv.notify_all();
    }

    /// TICKET-284 — is an exit's output still in flight? `MnSched::take_finished_streams` asks it
    /// under the sched lock, the lock every taker counts under.
    pub(super) fn exit_origins_open(&self) -> bool {
        self.exit_origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .open
            > 0
    }

    /// TICKET-270 — wait until every fiber that called `os.exit` stored its slot. Bounded: an
    /// origin runs no `defer` and joins nothing after the call (DEC-213), so it reaches `finish`
    /// at once. The caller must hold no sched lock.
    pub(super) fn await_exit_origins(&self) {
        let mut g = self.exit_origins.lock().unwrap_or_else(|e| e.into_inner());
        while g.open > 0 {
            g = self
                .exit_origins_cv
                .wait(g)
                .unwrap_or_else(|e| e.into_inner());
        }
    }

    /// W7-57 — latch the back-edge flag. Called by `Vm::halt_run` AFTER the code is published and
    /// before the scheds are halted; see the field's doc for the window that order leaves.
    pub(super) fn mark_run_halt(&self) {
        self.run_halt_hint.store(true, Ordering::Release);
    }

    /// W7-57 — the lock-free "is there a run-wide exit?" the CPU-side checkpoints ask, so they need no
    /// mutex on the hot path. A `true` is only a HINT: `Vm::exit_halt` and `Vm::run_exit_err` both
    /// confirm `pending()` before acting, so a spurious `true` is a self-healing no-op.
    pub(super) fn run_halt_hint(&self) -> bool {
        self.run_halt_hint.load(Ordering::Acquire)
    }

    /// The flag [`Self::run_halt_hint`] reads, for compiled code.
    #[cfg(feature = "jit")]
    pub(super) fn run_halt_flag(&self) -> *const AtomicBool {
        &self.run_halt_hint
    }

    /// Drop a latched exit — the per-invocation reset (`Vm::reset_for_invoke`, shared by every
    /// `chezzi test` entry point); see the field's doc. The `exit` cell is the load-bearing half; the
    /// atomic is cleared with it to keep the mirror honest and to save the confirming lock.
    pub(super) fn clear_exit(&self) {
        *self.exit.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.clear_verdict();
    }

    /// Drop a latched deadlock verdict: a `chezzi test` test's verdict was that test's, so neither
    /// the next test nor the file's end reads it.
    pub(super) fn clear_verdict(&self) {
        self.deadlock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .decided = false;
        // The hint covers a pending exit and job fault too, and this reset clears neither.
        let mut g = self.run_fault.lock().unwrap_or_else(|e| e.into_inner());
        g.raised = g.fault.is_some();
        self.run_halt_hint
            .store(self.exit_code().is_some() || g.raised, Ordering::Release);
    }

    /// TICKET-208 — publish an `Executor` job's `--max-heap` abort: it ends the whole run. First
    /// writer wins (Go: the first panic is the report). `true` for that writer only: it then runs
    /// `Vm::halt_run`, which latches the hint ([`Self::mark_run_halt`]) and halts every sched, the
    /// order `request_exit` uses, and calls [`Self::end_run_halt`]. A later job that ends with a
    /// copy of the fault is the same abort, so it publishes nothing and halts nothing.
    pub(super) fn request_run_fault(
        &self,
        err: super::RuntimeError,
        trace: Vec<super::TraceFrame>,
    ) -> bool {
        #[cfg(test)]
        let hold = err.message.contains(RUN_END_WINDOW_MARK);
        let mut g = self.run_fault.lock().unwrap_or_else(|e| e.into_inner());
        if g.raised {
            return false;
        }
        g.raised = true;
        g.halting = true;
        let seq = self.seq_of(&err);
        g.fault = Some((err, trace, seq));
        drop(g);
        #[cfg(test)]
        if hold {
            hold_run_end_window();
        }
        true
    }

    /// The publisher of a job fault finished its teardown: the report may be taken.
    pub(super) fn end_run_halt(&self) {
        self.run_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .halting = false;
        self.run_fault_cv.notify_all();
    }

    /// THE decision of which group a daemon's fault belongs to, and its publication, in one hold
    /// of the groups' lock, so a test's reap either takes the fault or retires the group first.
    /// The running test's daemon: that test alone. A nested test's daemon: the nested test alone, and
    /// `None`: the daemon's end trips its group's flag, which cuts that test's body
    /// ([`super::test_run`]); its `--max-heap` abort still ends the top-level test. A file
    /// daemon, or any daemon of a `chezzi run`: the run, and no further test starts. A daemon of a
    /// test already reaped (an `os.exit` joins nothing) reports to nobody: `None`.
    pub(super) fn publish_daemon_fault(
        &self,
        core: &Arc<super::DaemonCore>,
        err: &super::RuntimeError,
        trace: &[super::TraceFrame],
    ) -> Option<FaultReach> {
        let groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        let is = |g: &super::DaemonGroup| g.get().is_some_and(|c| Arc::ptr_eq(c, core));
        let test = groups.as_ref().and_then(|g| g.test.as_ref());
        let nested = test.and_then(|t| t.nested_owner(is));
        let reach = match groups.as_ref() {
            None => FaultReach::Run,
            Some(g) if is(&g.file) => FaultReach::Run,
            Some(_) if test.is_some_and(|t| is(&t.group) || t.ended.iter().any(is)) => {
                FaultReach::Test
            }
            Some(_) => match nested {
                Some(_) if err.is_over_memory => FaultReach::Test,
                Some(owner) => {
                    owner.daemon_fault(super::Sourced {
                        err: err.clone(),
                        trace: trace.to_vec(),
                        source: super::FaultSource::TestDaemon,
                        seq: self.seq_of(err),
                    });
                    return None;
                }
                None => return None,
            },
        };
        match reach {
            // Before the cell: a test that reads the fault also reads that the file ended. Only the
            // cell's first writer halts the run ([`Self::request_run_fault`]).
            FaultReach::Run => {
                self.file_ended.store(true, Ordering::SeqCst);
                if !self.request_run_fault(err.clone(), trace.to_vec()) {
                    return None;
                }
            }
            FaultReach::Test => {
                let mut cell = self.test_fault.lock().unwrap_or_else(|e| e.into_inner());
                // A cleanup daemon that trips the cap again halts nothing: the test is halted, and
                // the halt would cut the other cleanups.
                if err.is_over_memory && cell.is_some() {
                    return None;
                }
                cell.get_or_insert_with(|| (err.clone(), trace.to_vec(), self.seq_of(err)));
            }
        }
        Some(reach)
    }

    /// Whether a file daemon's fault ended this test file. Read under `file_daemons`, which
    /// [`Self::publish_daemon_fault`] holds across the latch and the fault, so a reader that sees
    /// the latch finds the fault in its cell (or already taken).
    pub(super) fn file_ended(&self) -> bool {
        let _publisher = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        self.file_ended.load(Ordering::SeqCst)
    }

    /// What a test's fault halts: the running invoke's root sched. `None` with no test open, or
    /// once the test is ending: then the fault halts nothing and waits for the invoke's ranker
    /// (`Vm::rank_sourced`).
    pub(super) fn test_host(&self) -> Option<Arc<super::MnSched>> {
        let groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        let test = groups.as_ref()?.test.as_ref()?;
        if test.ending {
            return None;
        }
        self.host()
    }

    /// The scheds a deadlock verdict lists and does not end while a test is open: the file's daemon
    /// group. Every `Executor` job ends with the verdict. Empty with no test open: the verdict ends
    /// every task of the run.
    pub(super) fn file_scheds(&self) -> Vec<Arc<super::MnSched>> {
        let groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        groups
            .as_ref()
            .filter(|g| g.test.is_some())
            .and_then(|g| g.file.get())
            .and_then(|core| core.sched())
            .into_iter()
            .collect()
    }

    /// Whether a root fiber starting now belongs to a test whose fault is waiting: a fault that
    /// landed between two invokes found no root to cut. The cell is read after the root is the
    /// host, and the publisher reads the host after the cell, so one of the two sees the other.
    pub(super) fn test_fault_due(&self) -> bool {
        let groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        groups
            .as_ref()
            .and_then(|g| g.test.as_ref())
            .is_some_and(|t| !t.ending)
            && self
                .test_fault
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    /// The pending job fault, if any.
    pub(super) fn run_fault_pending(
        &self,
    ) -> Option<(super::RuntimeError, Vec<super::TraceFrame>)> {
        self.run_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fault
            .clone()
            .map(|(err, trace, _)| (err, trace))
    }

    /// TICKET-219 — the run halt's kind, the one source `Vm::run_halt_due` and
    /// `SchedCore::job_event` read. An exit outranks a job fault: `os.exit` runs no `defer`.
    /// A latched verdict outranks a job fault, because a verdict cuts a `defer` and a job fault does
    /// not (TICKET-223). The report order is separate: `run_exit_err` and `rank_end` still put a
    /// job fault first (DEC-200).
    pub(super) fn run_halt(&self) -> RunHalt {
        if self.exit_code().is_some() {
            RunHalt::Exit
        } else if self
            .deadlock
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .decided
        {
            RunHalt::Deadlock
        } else if self.main_ended.load(Ordering::SeqCst) {
            RunHalt::MainEnded
        } else if self
            .run_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .raised
        {
            RunHalt::Fault
        } else {
            RunHalt::Running
        }
    }

    /// [`Self::verdict_gate`], held for the caller's whole check-then-act.
    pub(super) fn verdict_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.verdict_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The deadlock verdict's latch ([`super::MnSched::on_deadlock`]): the run halts as
    /// `RunHalt::Deadlock`; returns the verdict's id. `None` when a verdict is latched already. It
    /// never un-latches but at [`Self::clear_verdict`] (a `chezzi test` test's own run). After main's
    /// end nothing latches: a daemon left asleep there is no deadlock.
    pub(super) fn latch_deadlock(&self) -> Option<u64> {
        let mut cell = self.deadlock.lock().unwrap_or_else(|e| e.into_inner());
        if cell.decided || self.main_ended.load(Ordering::SeqCst) {
            return None;
        }
        cell.decided = true;
        cell.id += 1;
        let id = cell.id;
        drop(cell);
        self.run_halt_hint.store(true, Ordering::Release);
        Some(id)
    }

    /// The latched verdict's id, while one is latched.
    pub(super) fn verdict(&self) -> Option<u64> {
        let cell = self.deadlock.lock().unwrap_or_else(|e| e.into_inner());
        cell.decided.then_some(cell.id)
    }

    /// Wait until a job fault's publisher finished its teardown. Bounded: `Vm::halt_run` waits for
    /// no task. Each ranker (`Vm::rank_end`, `Vm::rank_sourced`) calls it in the GC door, before it
    /// takes the report.
    pub(super) fn await_run_halt(&self) {
        let mut g = self.run_fault.lock().unwrap_or_else(|e| e.into_inner());
        while g.halting {
            g = self.run_fault_cv.wait(g).unwrap_or_else(|e| e.into_inner());
        }
    }

    /// Take the faults out of both cells, each with its source: the run cell's is a file daemon's
    /// when the file ended, else an `Executor` job's; the test cell's is a test daemon's. The run
    /// cell's comes first. The rankers (`Vm::rank_end`, `Vm::rank_sourced`) are the only takers,
    /// and each reports what it takes; nothing else clears the cells.
    pub(super) fn take_faults(&self) -> Vec<super::Sourced> {
        use super::FaultSource;
        let run = self
            .run_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .fault
            .take();
        let test = self
            .test_fault
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        let run_source = FaultSource::FileDaemon;
        [(run, run_source), (test, FaultSource::TestDaemon)]
            .into_iter()
            .filter_map(|(cell, source)| {
                cell.map(|(err, trace, seq)| super::Sourced {
                    err,
                    trace,
                    source,
                    seq,
                })
            })
            .collect()
    }

    /// The next fault stamp: a count, so two stamps always order.
    pub(super) fn next_fault_seq(&self) -> u64 {
        self.fault_seq.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// `err`'s stamp: the next one, but a `--max-heap` abort's is the invoke's one trip's
    /// ([`Self::over_memory_trip`]), so every copy of it orders at the trip.
    pub(super) fn seq_of(&self, err: &super::RuntimeError) -> u64 {
        if err.is_over_memory {
            self.trip_seq()
        } else {
            self.next_fault_seq()
        }
    }

    /// THE `--max-heap` abort where the cap trips: its stamp and its publication, before the
    /// tripping task unwinds, so a task one of its `defer`s wakes reads the halt. A fault that lands
    /// later (a daemon's, while the abort's `defer`s run) orders after it, however late the
    /// invoke's own copy is ranked. `daemon` is the group the tripping task runs in, `None` for a
    /// task of the run's root. Returns the abort and how far it halts (`None`: published already,
    /// or its test is over); the caller runs [`super::Vm::halt_fault`] with no lock held.
    pub(super) fn over_memory_trip(
        &self,
        daemon: Option<&Arc<super::DaemonCore>>,
        cap: usize,
        span: super::Span,
    ) -> (super::RuntimeError, Option<FaultReach>) {
        self.trip_seq();
        let err = super::exec::over_memory_err(cap, span);
        let reach = match daemon {
            Some(core) => self.publish_daemon_fault(core, &err, &[]),
            None => self
                .request_run_fault(err.clone(), Vec::new())
                .then_some(FaultReach::Run),
        };
        (err, reach)
    }

    /// The first `--max-heap` trip, before it is published, at the heap's sweep `sweep`: the running
    /// test gets a fresh daemon group, for the cleanups that run after the halt cancels its own.
    pub(super) fn begin_trip(&self, sweep: u32) {
        self.trip_sweep.store(sweep, Ordering::SeqCst);
        let mut groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(test) = groups.as_mut().and_then(|g| g.test.as_mut()) {
            test.fresh_group();
        }
    }

    /// The heap's sweep the invoke tripped at.
    pub(super) fn trip_sweep(&self) -> u32 {
        self.trip_sweep.load(Ordering::SeqCst)
    }

    /// `nested` starts inside the running top-level test: the daemons it starts are its own, and
    /// the reap ends what [`Self::drop_test_daemons`] did not take back.
    pub(super) fn own_test_daemons(&self, nested: &Arc<super::test_run::TestRec>) {
        let mut groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(test) = groups.as_mut().and_then(|g| g.test.as_mut()) {
            test.nested.push(Arc::clone(nested));
        }
    }

    /// The daemons of `nested` ended with it.
    pub(super) fn drop_test_daemons(&self, nested: &Arc<super::test_run::TestRec>) {
        let mut groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(test) = groups.as_mut().and_then(|g| g.test.as_mut()) {
            test.nested.retain(|t| !Arc::ptr_eq(t, nested));
        }
    }

    /// The daemon group a cleanup spawns into after a `--max-heap` trip, when its own is a group the
    /// running test retired or a nested test's: a cleanup's daemons (an Executor's
    /// workers) must still start, as in an `after_each`.
    pub(super) fn cleanup_group(&self, own: &super::DaemonGroup) -> Option<super::DaemonGroup> {
        let groups = self.file_daemons.lock().unwrap_or_else(|e| e.into_inner());
        let test = groups.as_ref()?.test.as_ref()?;
        let is = |g: &super::DaemonGroup| Arc::ptr_eq(g, own);
        (test.ended.iter().any(is) || test.nested_owner(is).is_some())
            .then(|| Arc::clone(&test.group))
    }

    /// Did the running invoke trip `--max-heap` already? One load, so an op that takes something
    /// from another task can ask it each time ([`super::Vm::abort_halts`]).
    pub(super) fn over_memory_tripped(&self) -> bool {
        self.over_memory_seq.load(Ordering::SeqCst) != 0
    }

    /// The invoke's one `--max-heap` trip's stamp: the first call takes the next, every later one
    /// reuses it.
    fn trip_seq(&self) -> u64 {
        let cur = self.over_memory_seq.load(Ordering::SeqCst);
        if cur != 0 {
            return cur;
        }
        let seq = self.next_fault_seq();
        match self
            .over_memory_seq
            .compare_exchange(0, seq, Ordering::SeqCst, Ordering::SeqCst)
        {
            Ok(_) => seq,
            Err(cur) => cur,
        }
    }

    /// A new invoke: its own fault and its `--max-heap` trip have no stamp yet.
    pub(super) fn clear_invoke_stamps(&self) {
        self.own_seq.store(0, Ordering::SeqCst);
        self.over_memory_seq.store(0, Ordering::SeqCst);
    }

    /// The running invoke's root fiber met its first uncaught fault: stamp it, unless it has a
    /// stamp already (the first fault is the one that started the unwind).
    pub(super) fn stamp_own_fault(&self) {
        if self.own_seq.load(Ordering::SeqCst) == 0 {
            let seq = self.next_fault_seq();
            let _ = self
                .own_seq
                .compare_exchange(0, seq, Ordering::SeqCst, Ordering::SeqCst);
        }
    }

    /// A `recover` handled the fault that took the own-fault stamp
    /// (`Vm::set_aside_caught_trace`, `Vm::restore_outer_trace`).
    pub(super) fn clear_own_seq(&self) {
        self.own_seq.store(0, Ordering::SeqCst);
    }

    /// Take the running invoke's own fault's stamp, if its root fiber stamped one.
    pub(super) fn take_own_seq(&self) -> Option<u64> {
        match self.own_seq.swap(0, Ordering::SeqCst) {
            0 => None,
            seq => Some(seq),
        }
    }

    /// Make `host` the run's root sched; returns the one it replaces, which the caller restores.
    pub(super) fn set_host(
        &self,
        host: std::sync::Weak<super::MnSched>,
    ) -> std::sync::Weak<super::MnSched> {
        std::mem::replace(
            &mut *self.host.lock().unwrap_or_else(|e| e.into_inner()),
            host,
        )
    }

    /// The run's root sched, while its root fiber runs.
    pub(super) fn host(&self) -> Option<Arc<super::MnSched>> {
        self.host
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .upgrade()
    }

    /// List an Executor's sched as one whose jobs the host's workers run.
    pub(super) fn add_guest(&self, sched: &Arc<super::MnSched>) {
        let mut g = self.guests.lock().unwrap_or_else(|e| e.into_inner());
        if g.len() >= 64 {
            g.retain(|w| w.strong_count() > 0);
        }
        g.push(Arc::downgrade(sched));
    }

    /// An Executor sched of the run other than `except` with a runnable fiber, if any, scanning
    /// from the one the last scan found (round robin). Every sched it upgrades goes into `keep`,
    /// so a caller under a core lock drops the last handle of none of them there.
    pub(super) fn runnable_guest(
        &self,
        keep: &mut Vec<Arc<super::MnSched>>,
        except: Option<&Arc<super::MnSched>>,
    ) -> Option<Arc<super::MnSched>> {
        let g = self.guests.lock().unwrap_or_else(|e| e.into_inner());
        let n = g.len();
        let start = self.guest_turn.load(Ordering::Relaxed);
        for k in 0..n {
            let i = (start + k) % n;
            let Some(s) = g[i].upgrade() else {
                continue;
            };
            let found = s.runnable.load(Ordering::Relaxed) > 0
                && !except.is_some_and(|e| Arc::ptr_eq(e, &s));
            keep.push(Arc::clone(&s));
            if found {
                self.guest_turn.store(i, Ordering::Relaxed);
                return Some(s);
            }
        }
        None
    }
}

/// TICKET-270 — test-only: a job fault whose message contains this text holds its publisher open.
#[cfg(test)]
const RUN_END_WINDOW_MARK: &str = "TICKET-270 job fault window";
/// TICKET-270 — test-only: an `os.exit` with this code holds its publisher open.
#[cfg(test)]
const RUN_END_WINDOW_EXIT: i32 = 3;

/// TICKET-270 — test-only: the first publisher of a marked run end sleeps 300 ms after the cell
/// is stored and before its slot is stored, so a joiner that reads the halt inside that window is
/// reachable with no host load (`a_job_that_ends_the_run_keeps_its_output_at_every_drain_position`).
#[cfg(test)]
fn hold_run_end_window() {
    std::thread::sleep(std::time::Duration::from_millis(300));
}

/// TICKET-284 — the exit output in flight. `open` counts the parties that hold an exit's output
/// outside a slot the flush reads (a fiber that called `os.exit`, or one that took exit output out
/// of a slot) and have not yet stored their own slot.
#[derive(Default)]
struct ExitOrigins {
    open: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// TICKET-219 — the halt kind: `Running` with no cell, `Fault` with a job fault, and `Exit`
    /// whenever an exit is pending, even beside a job fault (an exit settles nothing).
    #[test]
    fn run_halt_reads_exit_before_job_fault() {
        let q = QuiesceState::default();
        assert_eq!(q.run_halt(), RunHalt::Running);
        q.request_run_fault(super::super::RuntimeError::default(), Vec::new());
        assert_eq!(q.run_halt(), RunHalt::Fault);
        q.request_exit(17);
        assert_eq!(q.run_halt(), RunHalt::Exit);
    }

    // TICKET-223's `decide_latches_once_and_reports_the_party_site` and
    // `decide_without_a_party_site_latches_nothing` are deleted with the party judge (plan
    // 2026-11-17: `main` is fiber 1, no party term; the awake count latches through
    // `latch_deadlock`). `tests/awake_count_grid.rs` (`nothing` cells) and
    // `tests/deadlock_is_fatal.rs` cover the latch and its report.

    /// TICKET-223 — a latched verdict outranks a waiting job fault (it cuts a `defer`, a job fault
    /// does not); an exit still outranks both.
    #[test]
    fn run_halt_ranks_a_verdict_above_a_job_fault() {
        let q = Arc::new(QuiesceState::default());
        assert!(q.latch_deadlock().is_some());
        q.request_run_fault(super::super::RuntimeError::default(), Vec::new());
        assert_eq!(q.run_halt(), RunHalt::Deadlock);
        q.request_exit(17);
        assert_eq!(q.run_halt(), RunHalt::Exit);
    }
}
