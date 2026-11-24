//! VM: the one deadlock report: each wait's phrase, the header, and the listing of blocked tasks.
//!
//! Go's model (`fatal error: all goroutines are asleep - deadlock!`, then every goroutine with its
//! wait and stack). A verdict cuts every blocked task; each cut task ends with a deadlock fault
//! whose text is its own wait ([`Wait::phrase`]) at its own site, and adds its own entry to the
//! run's [`Listing`] at that cut, keyed by its place in the spawn tree ([`TaskPath`]). The listing
//! is THE report: a driver takes it once, after every join and the Executor drain
//! ([`super::Vm::take_listing`]), and renders it through [`render`].

use super::{ProtoId, RuntimeError, TraceFrame};
use crate::ast::Span;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

/// What one blocked task waits on. THE owner of each wait's wording: the deadlock listing names a
/// task's wait with [`Wait::phrase`], and a wait that cannot block at all faults with
/// [`Wait::fault_text`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Wait {
    /// A `recv()` on an empty channel.
    Recv,
    /// A `send()` on a full bounded channel.
    Send,
    /// A `send()` on a rendezvous (`Channel[T](0)`) channel.
    RendezvousSend,
    /// A `wait:` whose arms are all receives on empty channels.
    Select,
    /// A `wait:` with a send arm, none of whose arms can proceed.
    SelectSend,
    /// A `Shared` update guard.
    SharedGuard,
    /// An `RwShared` guard.
    RwSharedGuard,
    /// An `Executor` join (`shutdown()`, `cancel()`).
    ExecutorJoin,
    /// A socket op.
    Socket,
    /// A task parked at the join of its `parallel:` block, sited at the `parallel` keyword.
    Nursery,
}

impl Wait {
    /// The wait as the listing names it: `task k: <phrase> at <site>`.
    pub(crate) fn phrase(self) -> &'static str {
        match self {
            Wait::Recv => "recv() on an empty channel",
            Wait::Send => "send() on a full channel",
            Wait::RendezvousSend => "send() on a rendezvous channel",
            Wait::Select => "wait: on channels that are all empty",
            Wait::SelectSend => "wait: on channels none of which can proceed",
            Wait::SharedGuard => "waiting for the Shared guard",
            Wait::RwSharedGuard => "waiting for the RwShared guard",
            Wait::ExecutorJoin => "waiting for an Executor join",
            Wait::Socket => "waiting on a socket",
            Wait::Nursery => "waiting for a nursery join",
        }
    }

    /// The send wait for a channel of capacity `cap` (`Some(0)` = rendezvous).
    pub(crate) fn send(cap: Option<usize>) -> Self {
        if cap == Some(0) {
            Wait::RendezvousSend
        } else {
            Wait::Send
        }
    }

    /// The `wait:` wait, by whether it has a send arm.
    pub(crate) fn select(has_send: bool) -> Self {
        if has_send {
            Wait::SelectSend
        } else {
            Wait::Select
        }
    }

    /// The guard wait of a box of kind `kind`.
    pub(crate) fn guard(kind: super::core::BoxKind) -> Self {
        match kind {
            super::core::BoxKind::Shared => Wait::SharedGuard,
            super::core::BoxKind::RwShared => Wait::RwSharedGuard,
        }
    }

    /// The fault of a wait that cannot block where it is (a native callback with no thread of its
    /// own, a top level with no task that could ever answer): the phrase, then why.
    pub(crate) fn fault_text(self) -> String {
        let why = match self {
            Wait::Recv | Wait::Select => {
                "no runnable task can send. (Make sure a task that sends to this channel is \
                 spawned with `spawn:` and is still running.)"
            }
            Wait::Send | Wait::RendezvousSend | Wait::SelectSend => {
                "no runnable task can receive. (Make sure a task that receives from this channel \
                 is spawned with `spawn:` and is still running.)"
            }
            Wait::SharedGuard | Wait::RwSharedGuard => {
                "the task holding the guard is blocked and no runnable task can release it"
            }
            Wait::ExecutorJoin | Wait::Socket | Wait::Nursery => "no runnable task can unblock it",
        };
        format!("deadlock: {}: {why}", self.phrase())
    }
}

/// One blocked task of a deadlock report: its wait, where it waits, and its frames (innermost
/// first).
#[derive(Debug, Clone, PartialEq)]
pub struct BlockedTask {
    pub wait: String,
    pub span: Span,
    pub frames: Vec<TraceFrame>,
}

/// The fault of one blocked task the verdict cut: the header at its wait's `span`. `base` is the
/// verdict's fault, whose markers it keeps. THE one way a deadlock fault is sited; the report is
/// the run's listing, not this fault ([`super::Vm::report`]).
pub(super) fn cut(base: &RuntimeError, span: Span) -> RuntimeError {
    let mut e = base.clone();
    e.message = header();
    e.span = span;
    e
}

/// The report's first line: every task of the run (or of a `chezzi test` test) is blocked, as
/// Go's `all goroutines are asleep - deadlock!`.
pub fn header() -> String {
    "deadlock: every task is blocked".to_string()
}

/// A task's place in the run's spawn tree: its parent's path and its index among the tasks and
/// Executors its parent made, in the order it made them. The run's own tasks sit under [`RUN`],
/// an Executor's jobs under [`JOBS`], by the Executor's place (its creator's path, then the
/// creator's index for it) then the job's submission index, so every job follows every task of
/// the run. A job's own path starts with [`JOBS`], so the jobs of an Executor a job made follow
/// every job of an Executor a run task made, and sort among themselves by the creating job's
/// place. Travels with its task ([`super::Vm::swap_task`]).
#[derive(Clone, Debug)]
pub(crate) struct TaskPath {
    path: Vec<u64>,
    /// The index of the next task or Executor this task makes. `u64`: a run never makes 2^64.
    next: u64,
}

const RUN: u64 = 0;
const JOBS: u64 = 1;

/// One step of a listing key: the task's own entry, which sorts before every child of the same
/// task (pre-order, as Go lists goroutine 1 first), or a child index of the path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Step {
    Own,
    Child(u64),
}

impl Default for TaskPath {
    /// The run's root task (`main`, a `test fn`).
    fn default() -> Self {
        TaskPath {
            path: vec![RUN],
            next: 0,
        }
    }
}

impl TaskPath {
    /// The next child's place: a task this task spawns, or the key of an Executor it creates.
    fn next_child(&mut self) -> Vec<u64> {
        let mut path = self.path.clone();
        path.push(self.next);
        self.next += 1;
        path
    }

    /// The path of the task this task spawns now.
    pub(super) fn child(&mut self) -> TaskPath {
        TaskPath {
            path: self.next_child(),
            next: 0,
        }
    }

    /// The key of the Executor this task creates now ([`TaskPath::job`]).
    pub(super) fn executor(&mut self) -> Vec<u64> {
        self.next_child()
    }

    /// The path of job `index` of the Executor keyed `executor`.
    pub(super) fn job(executor: &[u64], index: usize) -> TaskPath {
        let mut path = vec![JOBS];
        path.extend_from_slice(executor);
        path.push(u64::try_from(index).unwrap_or(u64::MAX));
        TaskPath { path, next: 0 }
    }
}

/// One entry of the run's listing: the wait, its site, and the task's frames (innermost first).
/// `reported` once a report took it ([`Listing::take`]); the entry stays, so the task is not
/// reported twice. A `parked` task is alive at its wait ([`Listing::list_parked`]): its entry leaves
/// with the report, so a later verdict lists it again.
struct Entry {
    wait: &'static str,
    span: Span,
    frames: Vec<(ProtoId, Span)>,
    reported: bool,
    parked: bool,
}

/// THE deadlock listing of a run: one entry per task the verdict cut, added at the cut and keyed by
/// the task's [`TaskPath`], so the report lists each task once, in spawn-tree order, whichever task
/// a join or unwind reached first. One per run, shared by every sched of the run
/// (`QuiesceState::listing`).
#[derive(Default)]
pub(crate) struct Listing(Mutex<BTreeMap<Vec<Step>, Entry>>);

/// What [`Listing::take`] hands a report: one entry's wait, site and frames.
type Taken = (&'static str, Span, Vec<(ProtoId, Span)>);

impl Listing {
    /// The cut task at `task` waits on `wait` at `span`, with `frames`. A task's own entry comes
    /// before its children's (pre-order). A task is listed once: the first cut stands.
    pub(super) fn add(
        &self,
        task: &TaskPath,
        wait: &'static str,
        span: Span,
        frames: Vec<(ProtoId, Span)>,
    ) {
        self.0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(Self::key(task))
            .or_insert(Entry {
                wait,
                span,
                frames,
                reported: false,
                parked: false,
            });
    }

    /// A task's place in the listing: its own entry sorts before its children's (pre-order).
    fn key(task: &TaskPath) -> Vec<Step> {
        task.path
            .iter()
            .map(|&i| Step::Child(i))
            .chain([Step::Own])
            .collect()
    }

    /// A task a test's verdict lists and leaves parked at its wait (a daemon of the file). The
    /// entry is this verdict's: it replaces an earlier one.
    pub(super) fn list_parked(
        &self,
        task: &TaskPath,
        wait: &'static str,
        span: Span,
        frames: Vec<(ProtoId, Span)>,
    ) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(
            Self::key(task),
            Entry {
                wait,
                span,
                frames,
                reported: false,
                parked: true,
            },
        );
    }

    /// The fault of the task at `task`, cut on `wait` at `span` with `frames`, from the verdict's
    /// fault `base`: the task's entry ([`Listing::add`]), and the fault that names it. THE one way
    /// a cut task enters the listing.
    pub(super) fn cut(
        &self,
        base: &RuntimeError,
        task: &TaskPath,
        wait: &'static str,
        span: Span,
        frames: Vec<(ProtoId, Span)>,
    ) -> RuntimeError {
        self.add(task, wait, span, frames);
        base.at_site(span)
    }

    /// Every entry no report took yet, in spawn-tree order; each is reported from now on. The tasks
    /// the verdict ended come first, so the report's position is a test's own wait, and the
    /// file's daemons it left parked follow. A parked task's entry leaves here, so the next
    /// verdict that finds it lists it.
    fn take(&self) -> Vec<Taken> {
        let mut map = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (mut taken, mut parked) = (Vec::new(), Vec::new());
        map.retain(|_, e| {
            if !e.reported {
                e.reported = true;
                let row = (e.wait, e.span, e.frames.clone());
                if e.parked {
                    parked.push(row);
                } else {
                    taken.push(row);
                }
            }
            !e.parked
        });
        taken.append(&mut parked);
        taken
    }
}

impl super::Vm {
    /// The fault of this task's cut on `wait` at `span`, from the verdict's fault `base`: the one
    /// way a task the verdict cut in place enters the run's listing.
    pub(super) fn cut_at(
        &self,
        base: &RuntimeError,
        wait: &'static str,
        span: Span,
    ) -> RuntimeError {
        self.quiesce
            .listing
            .cut(base, &self.task, wait, span, self.raw_frames())
    }

    /// Take the run's listing: every entry no report took yet, in spawn-tree order, each entry's
    /// frames named. A `chezzi test` run so takes each test's listing alone, and reports each task
    /// once.
    pub fn take_listing(&self) -> Vec<BlockedTask> {
        self.quiesce
            .listing
            .take()
            .into_iter()
            .map(|(wait, span, frames)| BlockedTask {
                wait: wait.to_string(),
                span,
                frames: self.trace_of(&frames),
            })
            .collect()
    }

    /// Whether the run's deadlock verdict is latched: the one read of "this run deadlocked" a
    /// driver makes ([`super::quiesce::RunHalt::Deadlock`]).
    pub fn deadlocked(&self) -> bool {
        self.quiesce.run_halt() == super::quiesce::RunHalt::Deadlock
    }

    /// A run's end, for a driver: `r` with its trace and files, and, while the run's verdict is
    /// latched, the run's listing, which makes it the deadlock report. The listing is taken either
    /// way.
    pub fn report(&mut self, r: Result<(), RuntimeError>) -> Result<(), super::RunError> {
        let tasks = self.take_listing();
        r.map_err(|e| {
            let tasks = if self.deadlocked() { tasks } else { Vec::new() };
            let trace = self.fault_trace.take().unwrap_or_default();
            super::RunError::from_error(e, trace, self.program.file_table(), tasks)
        })
    }
}

impl super::MnSched {
    /// THE deadlock verdict, Go's `checkdead`: the run's awake count reached 0 with tasks alive
    /// ([`super::quiesce::Awake`]), so every task is asleep and none can wake another. It latches
    /// the run's `RunHalt::Deadlock`, then ends every asleep task of every sched of the run at its
    /// wait: each is listed there (joins included), dropped without running a `defer`, and the
    /// guards it holds are cut ([`super::SchedCore::end_asleep`]). Nothing moves meanwhile:
    /// with no task awake, no wake can happen. Called by the park or end whose `-1` reached 0,
    /// after it released its sched's lock. With a `chezzi test` test open, the file's tasks
    /// ([`super::quiesce::QuiesceState::file_scheds`]) are listed and stay parked for the next
    /// test, and no end of the test's tasks wakes one.
    pub(super) fn on_deadlock(&self) {
        let mut scheds: Vec<std::sync::Arc<super::MnSched>> = {
            let mut g = self
                .sched_registry
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            g.retain(|w| w.strong_count() > 0);
            g.iter().filter_map(|w| w.upgrade()).collect()
        };
        scheds.retain(|s| !std::ptr::eq(std::sync::Arc::as_ptr(s), self));
        // The deadline's own timer ([`super::MnSched::arm_deadline_wake`]) is a waker the count
        // does not hold. The gate orders it against this check-then-latch: a requeue it made first
        // is seen by the drains or the count below, and once this latches it requeues nothing.
        let gate = self.quiesce.verdict_gate();
        // A `--timeout` deadline that passed is the halt of the tasks parked under it: requeued,
        // each returns the deadline at its wait (a task that hit it ended first, and its end took
        // the count to 0). Only a run whose deadline has not passed is a deadlock.
        let mut due = self.deadline_drain();
        for s in &scheds {
            due |= s.deadline_drain();
        }
        if due || !self.quiesce.awake.all_asleep() {
            return;
        }
        latch_window_hook();
        let Some(verdict) = self.quiesce.latch_deadlock() else {
            return;
        };
        drop(gate);
        super::DEADLOCKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let file = self.quiesce.file_scheds();
        let of_file =
            |s: *const super::MnSched| file.iter().any(|f| std::ptr::eq(Arc::as_ptr(f), s));
        let (spared, ended): (Vec<&super::MnSched>, Vec<&super::MnSched>) = std::iter::once(self)
            .chain(scheds.iter().map(|s| &**s))
            .partition(|s| of_file(*s));
        for s in spared {
            s.lock().list_asleep();
        }
        for s in &ended {
            s.lock().exec_joiners.retain(|(j, ..)| !of_file(j.as_ptr()));
        }
        // Every sched's fibers leave their waits first, then each ends: an end (a job a fiber
        // joins) then wakes no fiber the verdict ends.
        let taken: Vec<_> = ended.iter().map(|s| s.lock().take_asleep()).collect();
        // The root sched ends last: main's end there lets the driver report the listing, so
        // every other task's entry must be in it first.
        let mut ends: Vec<(&super::MnSched, _)> = ended.into_iter().zip(taken).collect();
        ends.sort_by_key(|(s, _)| s.lock().root);
        for (s, fibers) in ends {
            s.end_asleep(fibers, verdict);
        }
    }

    /// Step 2 of [`super::MnSched::on_deadlock`] on this sched.
    fn end_asleep(&self, fibers: Vec<super::Fiber>, verdict: u64) {
        let mut c = self.lock();
        c.end_asleep(fibers, &self.deadlock_err, verdict);
        drop(c);
        self.notify_waiters();
        // A thread blocked in place reads the cut ([`super::Vm::in_place_cut`]) at its wake.
        self.wake_demoted();
    }
}

/// Debug-only: the milliseconds [`super::MnSched::on_deadlock`] sleeps between its last read of
/// the count and its latch, so a test can hold that window open for a waker the count does not
/// hold (the `--timeout` deadline timer).
#[cfg(debug_assertions)]
pub(crate) const LATCH_WINDOW_ENV: &str = "CHEZZI_TEST_DEADLOCK_LATCH_WINDOW_MS";

fn latch_window_hook() {
    #[cfg(debug_assertions)]
    {
        static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
        let ms = *MS.get_or_init(|| {
            std::env::var(LATCH_WINDOW_ENV)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(0)
        });
        if ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

/// The rendered entries of a listing: `  task k: <wait> at <site>`, then the task's frames as
/// [`super::format_frames`] renders them, indented one level more.
pub fn render(tasks: &[BlockedTask], files: &[(u32, std::path::PathBuf)]) -> Vec<String> {
    let path_for = |file: u32| {
        files
            .iter()
            .find(|(f, _)| *f == file)
            .map(|(_, p)| p.as_path())
    };
    let mut out = Vec::new();
    for (i, t) in tasks.iter().enumerate() {
        out.push(format!(
            "  task {}: {} at {}",
            i + 1,
            t.wait,
            crate::lexer::render_span(t.span, path_for(t.span.file))
        ));
        for entry in super::format_frames(&t.frames, files) {
            out.push(entry.replace("\n  ", "\n    ").replacen("  ", "    ", 1));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A child counter at the `u32` boundary neither wraps nor collides with its parent's own
    /// entry: the parent is listed, then both children (pre-order).
    #[test]
    fn a_child_past_u32_max_is_listed_after_its_parent() {
        let mut parent = TaskPath {
            path: vec![RUN],
            next: u32::MAX.into(),
        };
        let (a, b) = (parent.child(), parent.child());
        let listing = Listing::default();
        for (task, wait) in [(&a, "a"), (&b, "b"), (&parent, "parent")] {
            listing.add(task, wait, Span::default(), Vec::new());
        }
        let waits: Vec<_> = listing.take().into_iter().map(|e| e.0).collect();
        assert_eq!(waits, ["parent", "a", "b"]);
    }
}
