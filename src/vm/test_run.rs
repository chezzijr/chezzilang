//! VM: the running test of `chezzi test`: its record, the tests nested in it and its cleanups.
//!
//! A task holds the test it belongs to ([`Vm::test`]), and a task it spawns inherits it. A nested
//! `test "name" { }` pushes a step frame whose `ret` is [`RetAction::Test`], then the frame of its
//! body. The step frame is a boundary, as a `defer` drain's trampoline is: a fault of the body
//! unwinds no lower ([`Vm::on_step_fault`]), whatever `recover` stands inside it, and becomes the
//! test's own ([`Vm::test_fault`]). Then its one step runs the cleanups, last first, and ends the
//! test. What ends the test around it too (an exit, a cancel, `--max-heap`, a deadlock) unwinds
//! through the boundary, and the row stays open: that test was cancelled.
//!
//! A `test` directly in a `parallel` is a task of that nursery: its fiber starts with the step frame,
//! so all of the above holds, and it ends without a fault whatever its body did. Its scope has a
//! cancel flag of its own ([`TestRec::cancel`]), for `--fail-fast`.
//!
//! A daemon belongs to the innermost test that started it. Its fault is a row's fault of a nested
//! test ([`TestRec::daemon_fault`]) and trips the group's cancel flag, which the test's task holds as
//! one more enclosing flag while the body runs ([`Vm::enter_test`], [`Vm::leave_body`]): the body and
//! its children end as on any cancel, down to the step frame ([`Vm::cut_test`]).
//!
//! The clock of a test stands still while a nested one runs ([`TestState::paused`]).

use super::block::Cut;
use super::exec::RootStep;
use super::mnsched_verdict::{CancelTarget, cancel};
use super::quiesce::RunHalt;
use super::*;
use crate::base::op::join_test_names;
use std::collections::HashSet;
use std::time::{Duration, Instant};

/// What `chezzi test` starts one top-level test with, and what its nested tests count.
#[derive(Default)]
struct TestRun {
    filter: Option<String>,
    fail_fast: bool,
    /// Every nested test that started, first to last.
    rows: Mutex<Vec<Arc<TestRec>>>,
    /// Nested tests that did not start because of `--filter`.
    filtered_out: AtomicUsize,
    /// A nested test failed: under `--fail-fast` no other one starts.
    failed: AtomicBool,
}

/// Ends the run of a test file from another thread. `chezzi test --jobs` runs files in processes of
/// their own and ends one whose rows nobody waits for any more.
#[derive(Clone, Default)]
pub struct TestStop(Arc<Mutex<StopState>>);

#[derive(Default)]
struct StopState {
    stopped: bool,
    /// The run whose test body runs now; `None` between two tests and while a cleanup runs.
    body: Option<(Arc<super::quiesce::QuiesceState>, SchedRegistry)>,
}

impl StopState {
    /// End the running body as an `os.exit` in it does: its cleanups still run.
    fn end_body(&self) {
        if let Some((run, scheds)) = &self.body {
            // The order of the host's `request_exit`: the code, the flag, the teardown.
            run.request_exit(1);
            run.mark_run_halt();
            cancel(scheds, CancelTarget::All);
        }
    }
}

impl TestStop {
    /// End the running test, but not a cleanup that runs. The runner starts no other test.
    pub fn stop(&self) {
        let mut s = super::heap_core::lock(&self.0);
        s.stopped = true;
        s.end_body();
    }

    pub fn stopped(&self) -> bool {
        super::heap_core::lock(&self.0).stopped
    }

    /// The body of a test starts on `vm`, after the reset that drops an earlier exit: a stop from
    /// before the reset is laid again.
    pub(super) fn body_starts(&self, vm: &Vm) {
        let mut s = super::heap_core::lock(&self.0);
        s.body = Some((Arc::clone(&vm.quiesce), Arc::clone(&vm.sched_registry)));
        if s.stopped {
            s.end_body();
        }
    }

    pub(super) fn body_ended(&self) {
        super::heap_core::lock(&self.0).body = None;
    }
}

/// One test that runs.
pub(super) struct TestRec {
    run: Arc<TestRun>,
    name: String,
    /// The joined name ([`join_test_names`]).
    path: String,
    outer: Option<Arc<TestRec>>,
    /// The cancel flag of a test that is a task of a `parallel`; `None`: it runs in the task of the
    /// test around it.
    cancel: Option<Arc<AtomicBool>>,
    /// The daemons its body starts: they end with it. Unused in a top-level test, whose groups are
    /// in [`super::quiesce::OpenTest`].
    daemons: DaemonGroup,
    /// The daemons its cleanups start: a fault of a body's daemon cancels `daemons`, and a cleanup's
    /// must still start.
    cleanup_daemons: DaemonGroup,
    /// Its body started.
    begun: AtomicBool,
    /// Its body ended ([`Vm::leave_body`]): `skip` is over.
    cleaning: AtomicBool,
    /// Its last cleanup ran: it takes no other one ([`RootRegistry::pop_cleanup`]).
    pub(super) closed: AtomicBool,
    state: Mutex<TestState>,
}

struct TestState {
    started: Instant,
    /// The `--timeout` of this test alone, as it was when `paused` began.
    deadline: Option<Instant>,
    /// Nested tests that started and did not end.
    running: usize,
    /// When the first of `running` started. Tests in a `parallel` overlap, so the pause is the time
    /// at least one ran, not the sum.
    paused: Option<Instant>,
    /// The names of the nested tests that started.
    names: HashSet<String>,
    /// Where this test's output starts in its task's buffers.
    out_mark: (usize, usize),
    out: Vec<u8>,
    stderr: Vec<u8>,
    faults: Vec<TestFault>,
    /// Its end cancelled its daemons and waits for them ([`Vm::end_nested_daemons`]).
    joining: bool,
    /// The daemon group of the test around it, which the task goes back to.
    around: DaemonGroup,
    ended: bool,
    /// Its task left it, whether it ended or not.
    left: bool,
    duration: Duration,
    /// The part of `duration` that ran nested tests.
    nested: Duration,
}

/// The least a paused deadline is away: a task that waits under it only looks again.
const PAUSED_WAKE: Duration = Duration::from_millis(10);

impl TestState {
    /// The deadline now. While nested tests run it moves with the clock.
    fn deadline(&self) -> Option<Instant> {
        match (self.deadline, self.paused) {
            (Some(due), Some(since)) if due > since => {
                Some(Instant::now() + (due - since).max(PAUSED_WAKE))
            }
            (due, _) => due,
        }
    }

    fn nested_started(&mut self) {
        self.running += 1;
        self.paused.get_or_insert_with(Instant::now);
    }

    fn nested_left(&mut self) {
        self.running -= 1;
        if self.running == 0
            && let Some(since) = self.paused.take()
        {
            let took = since.elapsed();
            self.nested += took;
            self.deadline = self.deadline.map(|d| d + took);
        }
    }

    fn has_daemon_fault(&self) -> bool {
        self.faults
            .iter()
            .any(|f| f.fault.source == FaultSource::TestDaemon)
    }

    /// Take what the test printed, from its mark on.
    fn take_output(&mut self, out: &mut Vec<u8>, stderr: &mut Vec<u8>) {
        let (at, err_at) = self.out_mark;
        self.out.extend(out.split_off(at.min(out.len())));
        self.stderr
            .extend(stderr.split_off(err_at.min(stderr.len())));
    }
}

/// A fault of a nested test: its body's or its daemons', or one cleanup's.
pub struct TestFault {
    pub fault: Sourced,
    pub cleanup: bool,
}

/// A task that ends with its frames in place (an exit, a deadlock verdict) leaves the tests whose
/// step frames it holds: each takes what it printed. Only a test's own task: the root task's text
/// stays the top-level test's.
pub(super) fn leave_open_tests(
    frames: &[CallFrame],
    test: &mut Option<Arc<TestRec>>,
    out: &mut Vec<u8>,
    stderr: &mut Vec<u8>,
) {
    let is_step = |f: &&CallFrame| matches!(f.ret, RetAction::Test);
    if frames.first().as_ref().is_some_and(is_step) {
        for _ in frames.iter().filter(is_step) {
            let Some(open) = test.take() else { return };
            open.state().take_output(out, stderr);
            test.clone_from(&open.outer);
        }
    }
}

/// A nested test, for its row in the report.
pub struct NestedRow {
    pub name: String,
    /// The names of the tests around it and its own, joined.
    pub path: String,
    /// The index of the row it is nested in; `None` when that is the top-level test.
    pub outer: Option<usize>,
    /// `false`: it was cancelled before it ended.
    pub ended: bool,
    /// `--fail-fast` cancelled it: another test failed.
    pub fail_fast: bool,
    pub faults: Vec<TestFault>,
    pub out: Vec<u8>,
    pub stderr: Vec<u8>,
    pub duration: Duration,
    /// The part of `duration` that ran nested tests.
    pub nested: Duration,
}

/// The nested tests of a top-level test that ended.
#[derive(Default)]
pub struct NestedRows {
    pub rows: Vec<NestedRow>,
    pub filtered_out: usize,
    /// How long the ones directly in the top-level test took.
    pub duration: Duration,
}

impl TestRec {
    fn new(
        run: Arc<TestRun>,
        name: String,
        path: String,
        outer: Option<Arc<TestRec>>,
        cancel: Option<Arc<AtomicBool>>,
    ) -> Arc<Self> {
        Arc::new(TestRec {
            run,
            name,
            path,
            outer,
            cancel,
            daemons: DaemonGroup::default(),
            cleanup_daemons: DaemonGroup::default(),
            begun: AtomicBool::new(false),
            cleaning: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            state: Mutex::new(TestState {
                started: Instant::now(),
                deadline: None,
                running: 0,
                paused: None,
                names: HashSet::new(),
                out_mark: (0, 0),
                out: Vec::new(),
                stderr: Vec::new(),
                faults: Vec::new(),
                joining: false,
                around: DaemonGroup::default(),
                ended: false,
                left: false,
                duration: Duration::ZERO,
                nested: Duration::ZERO,
            }),
        })
    }

    fn state(&self) -> std::sync::MutexGuard<'_, TestState> {
        super::heap_core::lock(&self.state)
    }

    pub(super) fn deadline(&self) -> Option<Instant> {
        self.state().deadline()
    }

    /// The groups of its daemons.
    pub(super) fn daemon_groups(&self) -> [&DaemonGroup; 2] {
        [&self.daemons, &self.cleanup_daemons]
    }

    /// A daemon of this nested test faulted. The first one is the report, as in Go. The caller may
    /// hold a sched's lock.
    pub(super) fn daemon_fault(&self, fault: Sourced) {
        let mut s = self.state();
        if !s.has_daemon_fault() {
            s.faults.push(TestFault {
                fault,
                cleanup: false,
            });
        }
    }

    /// Is this the test whose own task starts now? Once: a task its body spawns belongs to it too.
    pub(super) fn starts_task(&self) -> bool {
        self.cancel.is_some() && !self.begun.swap(true, Ordering::Relaxed)
    }

    /// Is this `test`, or a test nested in it at any depth?
    pub(super) fn within(self: &Arc<Self>, test: &Arc<TestRec>) -> bool {
        std::iter::successors(Some(self), |t| t.outer.as_ref()).any(|t| Arc::ptr_eq(t, test))
    }
}

impl Vm {
    /// `chezzi test`: the invokes from here to [`Vm::close_test`] belong to the top-level test
    /// `name`.
    pub fn open_test(&mut self, name: &str, filter: Option<String>, fail_fast: bool) {
        let run = Arc::new(TestRun {
            filter,
            fail_fast,
            ..TestRun::default()
        });
        self.test = Some(TestRec::new(
            run,
            name.to_string(),
            name.to_string(),
            None,
            None,
        ));
    }

    /// The end of the test [`Vm::open_test`] opened, after its reap: its nested tests.
    pub fn close_test(&mut self) -> NestedRows {
        let Some(top) = self.test.take() else {
            return NestedRows::default();
        };
        let recs = std::mem::take(&mut *super::heap_core::lock(&top.run.rows));
        let at = |rec: &Arc<TestRec>| recs.iter().position(|r| Arc::ptr_eq(r, rec));
        let rows = recs
            .iter()
            .map(|rec| {
                let mut s = rec.state();
                NestedRow {
                    name: rec.name.clone(),
                    path: rec.path.clone(),
                    outer: rec.outer.as_ref().and_then(at),
                    ended: s.ended,
                    fail_fast: rec
                        .cancel
                        .as_ref()
                        .is_some_and(|c| c.load(Ordering::Relaxed)),
                    faults: std::mem::take(&mut s.faults),
                    out: std::mem::take(&mut s.out),
                    stderr: std::mem::take(&mut s.stderr),
                    duration: s.duration,
                    nested: s.nested,
                }
            })
            .collect();
        NestedRows {
            rows,
            filtered_out: top.run.filtered_out.load(Ordering::Relaxed),
            duration: {
                let s = top.state();
                // An exit ends the tests that run without an end of their own.
                s.nested + s.paused.map_or(Duration::ZERO, |since| since.elapsed())
            },
        }
    }

    /// Arm a fresh `--timeout` for what the current test runs next.
    pub(super) fn arm_test_deadline(&mut self) {
        self.arm_deadline();
        if let Some(test) = &self.test {
            test.state().deadline = self.deadline;
        }
    }

    /// A nested `test "name" { }`: open its row, then push its body. The row is open before the
    /// body starts.
    pub(super) fn start_test(&mut self, args: &[Value], span: Span) -> Result<(), RuntimeError> {
        let (name, body) = (self.val_str(args[0]).unwrap_or_default(), args[1]);
        let Some(outer) = self.test.clone() else {
            return Err(self.err("a `test` runs only under `chezzi test`".to_string(), span));
        };
        let run = Arc::clone(&outer.run);
        let path = join_test_names(&outer.path, &name);
        let holds = |filter: &str| match self.callable(body) {
            Some(Callee::Closure { proto, .. } | Callee::Func { proto, .. }) => {
                self.program.may_hold_test(&path, proto, filter)
            }
            Some(Callee::Native { .. } | Callee::Builtin(_) | Callee::Cffi(_)) | None => false,
        };
        if let Some(filter) = &run.filter
            && !path.contains(filter)
            && !holds(filter)
        {
            run.filtered_out.fetch_add(1, Ordering::Relaxed);
            self.push(Value::nil());
            return Ok(());
        }
        if run.fail_fast && run.failed.load(Ordering::SeqCst) {
            self.push(Value::nil());
            return Ok(());
        }
        let unnamed = crate::ast::test_name_error(&name);
        let refused = match unnamed {
            Some(why) => Some(why.to_string()),
            None if !outer.state().names.insert(name.clone()) => {
                Some(crate::ast::repeated_test_name(&name))
            }
            None => None,
        };
        // A name that is no name still needs one line in the report.
        let (name, path) = match unnamed {
            Some(_) => {
                let shown = format!("{name:?}");
                let path = join_test_names(&outer.path, &shown);
                (shown, path)
            }
            None => (name, path),
        };
        // Directly in a `parallel`: its own frame has the innermost open nursery.
        let parallel = self.eager_scheds.len() > self.level_floor(self.frames.len() - 1);
        let own = (parallel && refused.is_none()).then(Arc::default);
        let rec = TestRec::new(run, name, path, Some(Arc::clone(&outer)), own);
        super::heap_core::lock(&rec.run.rows).push(Arc::clone(&rec));
        outer.state().nested_started();
        self.test = Some(Arc::clone(&rec));
        if let Some(own) = &rec.cancel {
            let task = PendingCall::Call {
                callee: body,
                args: Vec::new(),
                span,
            };
            // The task inherits the test, and this one stays in the test around it.
            let started = self.register_task(task, Some(own), span);
            self.test = Some(outer);
            started?;
            self.push(Value::nil());
            return Ok(());
        }
        self.enter_test(span);
        if let Some(why) = refused {
            return Err(self.err(why, span));
        }
        self.push_test_body(body)
    }

    /// The first step of a test's own task: `body` under the test's step frame, or nothing when the
    /// test was cut before it could start.
    pub(super) fn run_test_task(&mut self, body: Value, span: Span) -> Result<(), RuntimeError> {
        let run = Arc::clone(&self.test.as_ref().expect("a test's own task").run);
        if (run.fail_fast && run.failed.load(Ordering::SeqCst)) || self.halt_requested().is_some() {
            self.leave_test(false);
            return Ok(());
        }
        self.enter_test(span);
        self.push_test_body(body)?;
        self.run_until(0)
    }

    /// The current nested test starts in this task: its clock, its output, its daemons and its step
    /// frame. The task's scope holds this task alone (the root's, or a parallel test's), so the
    /// daemons' cancel flag reaches no other one.
    fn enter_test(&mut self, span: Span) {
        let test = Arc::clone(self.test.as_ref().expect("a nested test starts"));
        let core = test.daemons.get_or_init(|| {
            Arc::new(DaemonCore {
                created_at: span,
                ..Default::default()
            })
        });
        self.cancel_outer.push(Arc::clone(&core.cancel));
        if let (Some(sched), Some(scope)) = (&self.mn, self.fiber_scope) {
            let ancestors = &mut sched.lock().scopes[scope].ancestors;
            ancestors.push(Arc::clone(&core.cancel));
        }
        {
            let mut s = test.state();
            s.started = Instant::now();
            s.out_mark = (self.out.len(), self.stderr.len());
            s.around = std::mem::replace(&mut self.daemons, Arc::clone(&test.daemons));
        }
        self.quiesce.own_test_daemons(&test);
        self.arm_test_deadline();
        self.push_step_frame(0, call::TEST_STEP, RetAction::Test, span);
    }

    /// The body of `test` ended, however it did: a fault of its daemons cuts nothing from here on,
    /// and what its cleanups start is a group of its own. Once per test.
    fn leave_body(&mut self, test: &Arc<TestRec>) {
        if test.cleaning.swap(true, Ordering::Relaxed) {
            return;
        }
        if let Some(core) = test.daemons.get() {
            let other = |f: &Arc<AtomicBool>| !Arc::ptr_eq(f, &core.cancel);
            self.cancel_outer.retain(other);
            if let (Some(sched), Some(scope)) = (&self.mn, self.fiber_scope) {
                sched.lock().scopes[scope].ancestors.retain(other);
            }
        }
        self.daemons = Arc::clone(&test.cleanup_daemons);
        self.note_failure(test);
    }

    fn push_test_body(&mut self, body: Value) -> Result<(), RuntimeError> {
        // No trace names the body's frame: its call is the runner's, as a top-level test's is.
        if !self.push_callback_frame(body, &[], RetAction::Discard, Span::RUNTIME)? {
            self.invoke_value(body, Vec::new(), Span::RUNTIME)?;
        }
        Ok(())
    }

    /// The step frame of the innermost nested test whose body `rte` ends with no effect on the test
    /// around it, when the dispatch loop entered at `base_level` owns it. An exit, a cancel that is
    /// not its own daemons' ([`Vm::cut_test`]), a deadlock, a job's abort and `--max-heap` (it counts for
    /// the whole file) end every test, and a fault of a child of a `parallel` ends each test inside
    /// that `parallel`.
    pub(super) fn owned_test(&self, base_level: usize, rte: &RuntimeError) -> Option<usize> {
        if self.test.is_none()
            || self.pending_exit.is_some()
            || rte.is_over_memory
            || self.deadlocked()
        {
            return None;
        }
        let nursery = match self.cut {
            Some(Cut::Cancelled) => return self.cut_test().filter(|&t| t >= base_level),
            Some(Cut::RunFault) => return None,
            Some(Cut::Delivered { floor }) => floor.unwrap_or(usize::MAX),
            None => usize::MAX,
        };
        self.frames[base_level..]
            .iter()
            .rposition(|f| matches!(f.ret, RetAction::Test) && f.nursery_len <= nursery)
            .map(|i| base_level + i)
    }

    /// The step frame of the nested test whose daemon cancelled this task: the outermost flag that
    /// tripped is its group's. A run halt and a `--max-heap` trip cancel the daemon groups too, and end
    /// every test.
    fn cut_test(&self) -> Option<usize> {
        if self.quiesce.run_halt() != RunHalt::Running || self.quiesce.over_memory_tripped() {
            return None;
        }
        let flag = self.cancel_flags().find(|f| f.load(Ordering::Relaxed))?;
        let steps = (0..self.frames.len())
            .rev()
            .filter(|&i| matches!(self.frames[i].ret, RetAction::Test));
        std::iter::successors(self.test.as_ref(), |t| t.outer.as_ref())
            .zip(steps)
            .find(|(t, _)| {
                t.daemons
                    .get()
                    .is_some_and(|c| Arc::ptr_eq(&c.cancel, flag))
            })
            .map(|(_, step)| step)
    }

    /// Is the frame below `base_level` a nested test's step frame, so that an unwind down to it
    /// ends in [`Vm::test_fault`]?
    pub(super) fn below_is_test(&self, base_level: usize) -> bool {
        base_level > 0 && matches!(self.frames[base_level - 1].ret, RetAction::Test)
    }

    /// `e` ended the body of the nested test whose step frame is on top: it is the test's fault,
    /// and the cleanups run next. When a daemon cut the body, `e` is only the cancel, or what a
    /// `defer` raised on the way, and the fault is the daemon's; one that noted none ended at the
    /// test's `--timeout`.
    pub(super) fn test_fault(&mut self, e: RuntimeError) {
        let test = Arc::clone(self.test.as_ref().expect("a nested test runs"));
        let by_daemon = self.is_cancelled();
        let own = !by_daemon || self.cancel_unwind_faulted;
        if by_daemon && !test.state().has_daemon_fault() {
            let err = super::exec::timed_out_err(self.timeout_ms, e.span);
            let fault = Sourced {
                seq: self.quiesce.seq_of(&err),
                err,
                trace: Vec::new(),
                source: FaultSource::Own,
            };
            self.note_test_fault(fault, false);
        }
        // A child task's trace has no frame of this task.
        let foreign = self.fault_trace_mark.depth == usize::MAX;
        let around = self.raw_frames().len();
        let mut fault = self.sourced_now(e, FaultSource::Own);
        if !foreign {
            fault
                .trace
                .truncate(fault.trace.len().saturating_sub(around));
        }
        self.clear_root_stamp();
        if by_daemon || matches!(self.cut, Some(Cut::Delivered { .. })) {
            self.cut = None;
        }
        self.cancel_unwind_faulted = false;
        if own {
            self.note_test_fault(fault, false);
        }
        self.leave_body(&test);
        self.jump(call::TEST_STEP);
    }

    fn note_test_fault(&mut self, fault: Sourced, cleanup: bool) {
        let test = Arc::clone(self.test.as_ref().expect("a nested test runs"));
        test.state().faults.push(TestFault { fault, cleanup });
        self.note_failure(&test);
    }

    /// The run knows that `test` failed, once a fault of it is noted.
    fn note_failure(&self, test: &Arc<TestRec>) {
        let failed = test.state().faults.iter().any(|f| !f.fault.err.is_skip);
        if failed {
            test.run.failed.store(true, Ordering::SeqCst);
            if test.run.fail_fast {
                self.cancel_tests_beside(test);
            }
        }
    }

    /// `--fail-fast`: `failed` ends the other tests that run in tasks of their own. A test around it
    /// goes on to its own end.
    fn cancel_tests_beside(&self, failed: &Arc<TestRec>) {
        let rows = super::heap_core::lock(&failed.run.rows).clone();
        for test in rows {
            if test.cancel.is_some() && !failed.within(&test) && !test.state().left {
                let own = CancelTarget::Flag(test.cancel.as_ref());
                cancel(&self.sched_registry, own);
            }
        }
    }

    /// The step of a nested test's step frame: run its next cleanup, or end its daemons and the test.
    pub(super) fn test_step(&mut self) -> Result<(), RuntimeError> {
        let test = self.test.clone().expect("a nested test runs");
        self.leave_body(&test);
        let Some(f) = self.root_registry.pop_cleanup(&test) else {
            if !self.end_nested_daemons(&test)? {
                return Ok(());
            }
            let frame = self.frames.pop().expect("the test's step frame");
            self.stack.truncate(frame.base);
            self.cur_base = self.frames.last().map(|f| f.base).unwrap_or(0);
            self.leave_test(true);
            self.push(Value::nil());
            return Ok(());
        };
        self.arm_test_deadline();
        // A cleanup is a `defer` of the step frame: no cancel is delivered in it, and its fault
        // ends only it.
        let top = self.frames.last_mut().expect("the test's step frame");
        top.deferred.push(Deferred::Call {
            callee: Value::obj(f),
            args: Vec::new(),
            span: Span::RUNTIME,
        });
        self.drain_then(0, DrainCont::Test)
    }

    /// A cleanup of the nested test whose step frame is on top ended, with `err` if it faulted.
    pub(super) fn test_cleanup_done(&mut self, err: Option<RuntimeError>) {
        if let Some(e) = err {
            let fault = self.sourced_now(e, FaultSource::Own);
            self.note_test_fault(fault, true);
        }
        self.jump(call::TEST_STEP);
    }

    /// Cancel the daemons of the nested test that ends here and wait for them, as
    /// [`Vm::end_test_daemons`] does for a top-level one. `false`: the task parked, and the step
    /// runs again.
    fn end_nested_daemons(&mut self, test: &Arc<TestRec>) -> Result<bool, RuntimeError> {
        let groups = test.daemon_groups().into_iter().filter_map(|g| g.get());
        let live: Vec<_> = groups
            .filter_map(|core| core.sched().map(|sched| (core, sched)))
            .collect();
        // The wait re-runs after a park: one cancel and one `--timeout` for all of it.
        if !live.is_empty() && !std::mem::replace(&mut test.state().joining, true) {
            self.arm_test_deadline();
            for (_, sched) in &live {
                cancel(&self.sched_registry, CancelTarget::Scope(sched, 0));
            }
        }
        for (core, _) in live {
            match self.join_daemons(core, core.created_at) {
                Ok(()) => {}
                Err(_) if self.daemon_join_suspend.is_some() => {
                    self.jump(call::TEST_STEP);
                    return Ok(false);
                }
                Err(e) if self.owned_test(0, &e).is_some() => {
                    let fault = self.sourced_now(e, FaultSource::Own);
                    self.note_test_fault(fault, false);
                }
                Err(e) => return Err(e),
            }
        }
        self.note_failure(test);
        Ok(true)
    }

    /// The task leaves the current nested test, for the one around it or, in the test's own task,
    /// for its end. `ended`: the test ran to its end; `false` when an unwind passes it
    /// ([`Vm::drop_ret`]) or it never started.
    pub(super) fn leave_test(&mut self, ended: bool) {
        let test = self.test.take().expect("a nested test runs");
        self.leave_body(&test);
        {
            let mut s = test.state();
            s.ended = ended;
            s.left = true;
            s.duration = s.started.elapsed();
            s.take_output(&mut self.out, &mut self.stderr);
            self.daemons = std::mem::take(&mut s.around);
        }
        if ended {
            self.quiesce.drop_test_daemons(&test);
        } else {
            // The reap of the top-level test waits for them.
            let cores = test.daemon_groups().into_iter().filter_map(|g| g.get());
            for sched in cores.filter_map(|c| c.sched()) {
                cancel(&self.sched_registry, CancelTarget::Scope(&sched, 0));
            }
        }
        let outer = test
            .outer
            .as_ref()
            .expect("a nested test has one around it");
        outer.state().nested_left();
        if test.cancel.is_none() {
            self.deadline = outer.deadline();
            self.test = Some(Arc::clone(outer));
        }
    }

    /// The daemons of `group` ended at the reap of the top-level test. What they printed since
    /// `mark` is the text of the nested test that started them.
    pub(super) fn keep_nested_output(&mut self, group: &DaemonGroup, mark: (usize, usize)) {
        let Some(top) = &self.test else { return };
        let rows = super::heap_core::lock(&top.run.rows);
        if let Some(test) = rows
            .iter()
            .find(|r| r.daemon_groups().into_iter().any(|g| Arc::ptr_eq(g, group)))
        {
            let mut s = test.state();
            s.out_mark = mark;
            s.take_output(&mut self.out, &mut self.stderr);
        }
    }

    /// `std.testing.cleanup` and `std.testing.skip` ([`crate::native::Kind::InterceptTest`]).
    pub(super) fn test_native(
        &mut self,
        op: crate::native::TestOp,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let (label, arg) = match (op, args) {
            (crate::native::TestOp::Cleanup, [f]) => ("cleanup", *f),
            (crate::native::TestOp::Skip, [reason]) => ("skip", *reason),
            (crate::native::TestOp::Cleanup | crate::native::TestOp::Skip, _) => {
                return Err(self.err(format!("expected 1 argument, got {}", args.len()), span));
            }
        };
        let Some(test) = self.test.clone() else {
            return Err(self.err(
                format!("{label}() was called outside a test: only a test's body, and what it calls, may"),
                span,
            ));
        };
        match op {
            crate::native::TestOp::Cleanup => {
                let Some(f) = arg.as_obj().filter(|_| self.callable(arg).is_some()) else {
                    return Err(self.err("cleanup() expects a function".to_string(), span));
                };
                if !self.root_registry.push_cleanup(&test, f) {
                    return Err(self.err(
                        format!(
                            "cleanup() came too late: the test \"{}\" has ended",
                            test.name
                        ),
                        span,
                    ));
                }
                Ok(Value::nil())
            }
            crate::native::TestOp::Skip => {
                if test.cleaning.load(Ordering::Relaxed) || test.closed.load(Ordering::Relaxed) {
                    return Err(self.err(
                        format!(
                            "skip() came too late: the body of the test \"{}\" has ended",
                            test.name
                        ),
                        span,
                    ));
                }
                let reason = self.val_str(arg).unwrap_or_default();
                Err(RuntimeError {
                    is_skip: true,
                    ..self.err(reason, span)
                })
            }
        }
    }

    /// Will [`Vm::run_cleanups`] run one?
    pub fn owes_cleanup(&self) -> bool {
        self.root_registry.owes_cleanup()
    }

    /// `chezzi test`: run the cleanups of the current top-level test, last registered first, each
    /// as an invoke of its own with a `--timeout` of its own. A nested test's that an
    /// exit or a cancel cut are among them.
    pub fn run_cleanups(&mut self) -> Vec<Sourced> {
        let mut faults = Vec::new();
        let Some(test) = self.test.clone() else {
            return faults;
        };
        while let Some(f) = self.root_registry.pop_cleanup(&test) {
            test.cleaning.store(true, Ordering::Relaxed);
            self.mark_test_ending();
            // Rooted here until the root fiber holds it.
            self.push(Value::obj(f));
            let ran = self.run_invoke(RootStep::Cleanup, vec![Value::obj(f)]);
            self.pop();
            faults.extend(ran.err().unwrap_or_default());
        }
        faults
    }
}
