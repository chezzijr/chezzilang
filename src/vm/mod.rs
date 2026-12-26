//! Bytecode stack VM — the only execution engine. Runs the [`Program`] produced by the compiler on
//! its real-thread M:N scheduler, over handle-addressed values in a mark-sweep collected heap.

mod alloc_budget;
mod blocking_pool;
mod char_table;
pub mod chzstr;
pub mod core;
pub mod deadlock;
mod fxhash;
mod gc_coord;
mod gc_door;
pub mod heap;
mod heap_core;
mod heap_slab;
#[cfg(feature = "jit")]
mod jit;
#[cfg(feature = "jit")]
mod jit_heat;
#[cfg(feature = "jit")]
mod jit_host;
#[cfg(feature = "jit")]
mod jit_layout;
#[cfg(feature = "jit")]
mod jit_ops;
#[cfg(feature = "jit")]
mod jit_poll;
mod map_data;
mod module_data;
mod module_table;
mod poller;
mod quiesce;
mod root_registry;
mod rvec;
use root_registry::{CallbackRoots, CtxBox, PinnedCallbacks, RootRegistry};
use rvec::{AllocFailed, RCell, RVec};
pub mod sched_seed;
mod sysmon;
mod timer;
pub mod value;
mod width;

use crate::base::op;
use core::{
    AtomicCore, AtomicIntCore, Backing, ChannelCore, DaemonCore, DaemonGroup, GUARD_DEMOTE_BUDGET,
    GuardKey, GuardMode, ListenFd, ListenerCore, ReaderCore, RwSharedCore, SharedCore, SocketCore,
    StreamFd, UdpCore, WriterCore,
};
use heap::{
    Fields, HandleKind, Heap, Identity, MapData, MapEntry, ModuleData, Obj, SetData, SetEntry,
};
use op::{CapEntry, CapSrc, NO_IC, Op, Program, ProtoId, TID_NONE, WaitMeta};
use quiesce::RunHalt;
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use value::{GcRef, Value, ValueView};

use crate::ast::Span;
use crate::lexer::render_span;
#[cfg(test)]
use crate::{lexer, parser};

/// A runtime error, with the source span it occurred at.
///
/// `is_assert` distinguishes an `assert` failure (the ONE intended failure signal of a `test fn`)
/// from any other runtime fault (OOB, div-by-zero, missing key, native fault, …). It is set `true`
/// only by the `Op::Assert` arm; every other constructor leaves it `false` (the `Default`). The
/// `chezzi test` runner reads it to bucket a fault as FAIL vs ERROR. It is deliberately NOT part of
/// `Display` (which stays message+span only) and the same fault deterministically yields the same
/// flag every time.
///
/// `is_over_memory` marks a `chezzi test --max-heap` hard-abort (the runaway-allocation guard). It is
/// set at the abort site and FORCED onto whatever error emerges from the unwind, so it travels WITH
/// the error across every propagation boundary — a nested native-reentry `run_until`, and a spawned
/// worker's fault crossing back to the parent. That marker (there is no per-VM flag) is what makes the
/// abort un-catchable by `recover` and correctly bucketed `OverMemory`: the `run_until` Err funnel
/// bypasses `recover` whenever it is set, and `verdict_from_fault` reads it first. Like `is_assert`,
/// it is excluded from `Display`, so the error-string comparison is unaffected. Always `false` on the
/// common path (`chezzi run`, and `--max-heap` off).
///
/// `is_timed_out` marks a `chezzi test --timeout` wall-clock hard-abort. It rides the exact same
/// machinery as `is_over_memory` — set at the abort site (the loop back-edge in `jump_checked`),
/// forced back onto whatever error emerges from the unwind, and read first by `verdict_from_fault`
/// (bucket `TimedOut`). The abort site differs (a back-edge deadline check, not a GC boundary), but
/// the recover-bypass is identical: the `run_until` Err funnel bypasses `recover` whenever it is set.
/// A wall-clock trip is non-deterministic, so this is always `false` off the `chezzi test --timeout`
/// path — which is the only place that sets a deadline at all. The deterministic FUEL cap
/// ([`Vm::fuel`], armed only by the macro expander) reuses this marker for its own hard halt: it is
/// the same "resource cap, never catchable" class, and its message names the step budget instead.
///
/// A deadlock is no marker on the error: it is the run's latched [`quiesce::RunHalt::Deadlock`],
/// and its report is the run's listing ([`Vm::take_listing`]), which a driver attaches
/// ([`Vm::report`]).
///
/// `is_panic` marks a fault raised by `panic(...)`; `run_until`'s catch never relocates it to the
/// user's call into std (TICKET-148).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RuntimeError {
    pub message: String,
    pub span: Span,
    pub is_assert: bool,
    pub is_over_memory: bool,
    pub is_timed_out: bool,
    pub is_panic: bool,
}

impl RuntimeError {
    /// Stamp the over-memory marker onto this error (see [`RuntimeError::is_over_memory`]). Used to
    /// force the marker back on after an unwind, where a `defer` that faults mid-unwind would
    /// otherwise replace the marked error with an unmarked one.
    pub(crate) fn over_memory(mut self) -> Self {
        self.is_over_memory = true;
        self
    }

    /// Stamp the timed-out marker onto this error (see [`RuntimeError::is_timed_out`]). Sibling of
    /// [`RuntimeError::over_memory`] — forces the marker back on after an unwind so a mid-unwind
    /// `defer` fault cannot strip it and let `recover` catch the abort.
    pub(crate) fn timed_out(mut self) -> Self {
        self.is_timed_out = true;
        self
    }

    /// This verdict's fault, sited at one waiter's wait: the header at `span`, every marker kept.
    /// The one way a sched's deadlock fault is re-sited.
    pub(crate) fn at_site(&self, span: Span) -> Self {
        deadlock::cut(self, span)
    }

    /// Mark this fault as raised by `panic(...)` (see [`RuntimeError::is_panic`]).
    pub(crate) fn raised_by_panic(mut self) -> Self {
        self.is_panic = true;
        self
    }
}

/// W7-5 — the ONLY conditions under which an `Executor` drain still stops early. An ordinary job
/// fault no longer aborts its siblings (the drain runs every queued job and raises the lowest-index
/// fault), but a RESOURCE CAP must stay un-swallowable: a `chezzi test --max-heap` / `--timeout`
/// abort. A bound that a sibling's work can outlive is not a bound. `os.exit` is NOT here — it
/// arrives as `pending_exit`, handled by its own arm.
///
/// **W7-5d — a dead stdout is NOT here either, and must never be re-added.** It was, and it was the
/// one term that read a process-GLOBAL condition (`stream::out_dead_reason()`) inside a predicate
/// that answers "is this ERROR a hard halt": once stdout died, every fault anywhere became a hard
/// halt. What the term bought was a whole-queue kill whose shape depended on how many jobs the pool
/// had started first — measured on the `Executor` + spew + two file-writing markers shape, neither
/// marker ran at `--threads=1`, both ran at `--threads=3+`, and `--threads=2` gave
/// either answer across repeated runs. **CPython's `ThreadPoolExecutor` — the ancestor that owns
/// `Executor` semantics — runs every submitted job at `max_workers` 1/2/4**, so a broken pipe kills
/// the printer, not its siblings. (The `invoke_native` `print_halt` gate is the same fix applied to
/// the second global read; see there.) Pinned by
/// `dead_stdout_does_not_{cancel_sibling_executor_jobs,tear_a_multi_native_sibling}_*` in
/// `tests/interactive.rs`.
///
/// **What this costs, measured, so nobody re-adds the term to buy it back.** Under a GRACEFUL
/// `shutdown()`, a job that never prints and never returns — `ex.submit(fn(_) { while true { j = j + 1 } })`
/// — used to die with the queue and now runs forever, so `chezzi run x.chz | head -1` on that program
/// hangs where it exited in 4 ms. That is run-all keeping its promise, NOT a new uncancellable job
/// class: `cancel()` still kills the same job in 54 ms at `--threads=1` and at the default (a
/// loop back-edge is a cancellation point, and `cancel` trips the per-core cancel flag).
/// CPython hangs on the identical `ThreadPoolExecutor` shape (measured), so this follows the owning
/// ancestor. Go exits — but by taking SIGPIPE on fd 1 and killing the process, a signal policy Chezzi
/// does not adopt ([`Vm::print_halt`] records why: restoring SIGPIPE would break `std.net`'s
/// EPIPE-as-an-error contract — though note Go splits BY FD NUMBER, fd 1/2 signalling and every other
/// fd returning `EPIPE`, so that conflict is not actually forced). A `parallel`/`spawn` nursery is
/// unaffected either way — structured concurrency aborts siblings on ANY fault, by design, so the
/// same program under `spawn` still terminates promptly.
///
/// Not Executor-only despite the name: it is also `reduce_task_slots`'s hard-halt-over-ordinary error
/// precedence predicate (W7-5 review Fix 1), and `reduce_task_slots` is shared by every M:N nursery
/// join (`parallel`, `spawn`) as well as the Executor drain. Read every use of this predicate as "is
/// this fault a hard halt", not "is this an Executor".
pub(super) fn hard_halt(err: &RuntimeError) -> bool {
    err.is_over_memory || err.is_timed_out
}

impl std::fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "runtime error ({}): {}", self.span, self.message)
    }
}

/// One frame of a runtime stack trace: a function and the call site that entered it.
#[derive(Debug, Clone, PartialEq)]
pub struct TraceFrame {
    pub function: String,
    pub span: Span,
}

/// Where [`Vm::fault_trace`] was written: at what frame depth (the deepest fault wins; `usize::MAX`
/// pins another party's trace) and under how many `recover` handlers (a catch drops only a trace
/// written under its own handler).
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct TraceMark {
    depth: usize,
    handlers: usize,
}

/// `chezzi test` — where a fault that reached a test's invoke or reap came from. The runner owns
/// what a source means for the report (`test_runner`'s per-test owner).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaultSource {
    /// The invoke's own code: the test, the hook, the constructor or the module's top level.
    Own,
    /// A daemon the running test started.
    TestDaemon,
    /// A daemon outside every test: it ended the file.
    FileDaemon,
}

/// `chezzi test` — one fault with its source, its own frames and `seq`, the order the VM recorded
/// it in ([`quiesce::QuiesceState::next_fault_seq`]). A test entry point's `Err` lists them first
/// to last.
#[derive(Debug, Clone)]
pub struct Sourced {
    pub err: RuntimeError,
    pub trace: Vec<TraceFrame>,
    pub source: FaultSource,
    pub seq: u64,
}

/// How a root's reduce reads the run-wide job fault ([`Vm::reduce_slots_as`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum JobRung {
    /// It is the result, ahead of every slot's fault (`chezzi run`, every nursery join).
    Report,
    /// It stays in its cell for the invoke's ranker (a `chezzi test` root, `Vm::rank_sourced`).
    Leave,
}

/// A runtime error enriched with a stack trace, produced at the run boundary for an uncaught fault.
/// `Display` matches [`RuntimeError`] exactly (message only — the trace is printed separately).
#[derive(Debug, Clone)]
pub struct RunError {
    pub message: String,
    pub span: Span,
    pub trace: Vec<TraceFrame>,
    /// `Span::file` id → the module's source path, snapshotted from `Program::modules` at the run
    /// boundary — the last point where the compiled program is still in hand. Empty for a run whose
    /// program had no file ids (the synthetic single-module compile path) or that faulted before a
    /// `Program` existed (a resolve/compile-time error) — `render_span` falls back to the historical
    /// `line N, col M` form in either case, never a wrong or partial path.
    pub files: Vec<(u32, std::path::PathBuf)>,
    /// A deadlock verdict's blocked tasks (the run's listing, [`Vm::report`]); empty for every
    /// other fault. [`format_trace`] prints them in place of `trace`.
    pub blocked: Vec<deadlock::BlockedTask>,
}

impl RunError {
    /// `e` with its trace and files; a non-empty `blocked` makes it the deadlock report: the
    /// header, sited at its first task.
    fn from_error(
        e: RuntimeError,
        trace: Vec<TraceFrame>,
        files: Vec<(u32, std::path::PathBuf)>,
        blocked: Vec<deadlock::BlockedTask>,
    ) -> Self {
        RunError {
            message: if blocked.is_empty() {
                e.message
            } else {
                deadlock::header()
            },
            span: blocked.first().map_or(e.span, |t| t.span),
            trace,
            files,
            blocked,
        }
    }
    fn plain(e: RuntimeError) -> Self {
        RunError {
            message: e.message,
            span: e.span,
            trace: Vec::new(),
            files: Vec::new(),
            blocked: Vec::new(),
        }
    }
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "runtime error ({}): {}", self.span, self.message)
    }
}

/// When rendering a stack trace, after run-collapsing show at most this many collapsed lines from
/// the head (innermost — closest to the fault) and tail (outermost — includes `main`); the middle is
/// elided. Bounds deep non-recursive chains.
const TRACE_HEAD: usize = 10;
const TRACE_TAIL: usize = 10;

/// Render a runtime error plus its stack trace for the CLI: the error line, then one indented
/// `  at <function> (<call site>)` line per frame, innermost first.
///
/// Two bounding transforms keep an infinite-recursion fault from flooding ~10_001 lines (gap #8):
/// (1) runs of consecutive frames with the SAME function name collapse to the run's innermost `at`
/// line plus a `  … (× N more identical frames) …` marker when the run length N>1; (2) if the
/// collapsed line list still exceeds `TRACE_HEAD + TRACE_TAIL`, the head and tail collapsed lines are
/// kept and the middle replaced by a `  … (M frames elided) …` marker. Both transforms are no-ops on
/// small traces with distinct names, so existing exact-trace goldens are unchanged.
pub fn format_trace(e: &RunError) -> String {
    let path_for = |file: u32| {
        e.files
            .iter()
            .find(|(f, _)| *f == file)
            .map(|(_, p)| p.as_path())
    };
    let mut s = format!(
        "runtime error ({}): {}",
        render_span(e.span, path_for(e.span.source_file())),
        e.message
    );
    let entries = if e.blocked.is_empty() {
        format_frames(&e.trace, &e.files)
    } else {
        deadlock::render(&e.blocked, &e.files)
    };
    for entry in entries {
        s.push('\n');
        s.push_str(&entry);
    }
    s
}

/// Render a captured call trace as `at <fn> (called at <pos>)` lines: collapses consecutive
/// same-name runs into one entry with a `× N` marker, then caps to `TRACE_HEAD` + `TRACE_TAIL`
/// entries. The single producer both `format_trace` (`chezzi run`) and `chezzi test`'s fault
/// rendering call, so the collapse/cap behaviour can never drift between the two.
pub fn format_frames(trace: &[TraceFrame], files: &[(u32, std::path::PathBuf)]) -> Vec<String> {
    let path_for = |file: u32| {
        files
            .iter()
            .find(|(f, _)| *f == file)
            .map(|(_, p)| p.as_path())
    };
    // (1) Collapse consecutive same-name runs into one entry: the run's innermost `at` line plus an
    // optional `× N` marker (kept in the SAME entry so the cap below can never orphan the marker).
    let mut entries: Vec<String> = Vec::new();
    let mut i = 0;
    while i < trace.len() {
        let frame = &trace[i];
        let mut j = i + 1;
        while j < trace.len() && trace[j].function == frame.function {
            j += 1;
        }
        let mut entry = format!(
            "  at {} (called at {})",
            frame.function,
            render_span(frame.span, path_for(frame.span.source_file()))
        );
        let run = j - i;
        if run > 1 {
            entry.push_str(&format!("\n  … (× {} more identical frames) …", run - 1));
        }
        entries.push(entry);
        i = j;
    }
    // (2) Cap the collapsed entries: keep head + tail entries, elide the middle. Capping whole
    // entries (not raw lines) keeps each `× N` marker attached to its `at` line across the boundary.
    let mut out: Vec<String> = Vec::new();
    if entries.len() > TRACE_HEAD + TRACE_TAIL {
        let elided = entries.len() - TRACE_HEAD - TRACE_TAIL;
        let tail_start = entries.len() - TRACE_TAIL;
        out.extend(entries[..TRACE_HEAD].iter().cloned());
        out.push(format!("  … ({elided} frames elided) …"));
        out.extend(entries[tail_start..].iter().cloned());
    } else {
        out.extend(entries);
    }
    out
}

/// Maximum user-function call depth — infinite recursion is a clean runtime error rather than a host
/// stack overflow.
const MAX_CALL_DEPTH: usize = 10_000;

// M19 Tier-2 — adaptive opcode quickening (PEP 659) per-site states (see [`Vm::quicken`]).
/// Never executed yet: on first run, observe operand types and transition to `Q_INT` or `Q_GENERIC`.
const Q_COLD: u8 = 0;
/// Specialized: both operands were `Int` — take the int fast path, guarded (a non-int operand on a
/// later run deopts the site to `Q_GENERIC`).
const Q_INT: u8 = 1;
/// Deopted / polymorphic: always run the generic path. Sticky — never re-specializes, so a site that
/// sees mixed types never thrashes between fast and slow forms.
const Q_GENERIC: u8 = 2;

/// Stack size for the VM thread: the VM recurses on the host stack when a builtin/method re-enters
/// the dispatch loop (e.g. a `str`
/// method re-entering via `run_proto`), so a large dedicated stack decouples the call-depth limit from
/// the caller's thread. Co-tuned with `MAX_CALL_DEPTH` (10_000) so the depth guard fires *before* the
/// host stack overflows: the recursive frame here is `run_until` (one per call-depth level), so a new
/// dispatch arm that grows that frame eats into the margin. **That co-tuning assumes O(1) native
/// frames per call-depth level, and a structural walk nested under a protocol hook breaks the
/// assumption** — see [`MAX_STRUCTURAL_DEPTH`]'s note on `walk_base` (W8-43), which is what restores
/// it. Sized at 384 MiB (256 → 384, briefly 512,
/// back to 384 — see below) to keep headroom for per-arm growth in **debug** builds — debug frames are far larger than
/// release, and the depth-guard test (`self_referential_stringable_hits_depth_limit`) runs in debug.
///
/// **It is not only new dispatch arms that eat the margin — `sizeof` an AST/error type does too.**
/// 384 MiB stopped covering 10_000 levels while `Span` was briefly 24 bytes (`usize` line/col + the
/// `file` id, W7-49) and this was raised to 512 MiB. `Span` is now **12 bytes** (`u32` line/col/file
/// — see [`crate::lexer::Span`]), smaller than the 16 it was before W7-49, so 384 MiB is restored and
/// re-verified by `self_referential_stringable_hits_depth_limit`. Only virtual address space is
/// reserved, so a bump is free until touched — but re-measure here on any `sizeof` growth.
///
/// **It is reserved PER M:N WORKER, not once** (`src/vm/blocking_pool.rs:108`,
/// `src/vm/sched.rs:828`/`:1602`): 384 MiB × 12 workers is already 4.6 GiB of reservation on a
/// 12-core box. That is why raising this number to buy front-end depth margin is the LAST resort and
/// not the first — it is also the smaller of the two big stacks a front-end walk can land on
/// (`chezzi run` re-does `build_graph` + `compile_graph` here, not on the 1 GiB
/// [`crate::FRONTEND_STACK_BYTES`] thread), so it is what `parser::MAX_DEPTH` and
/// `parser::MAX_AST_DEPTH` are sized against.
const VM_STACK_BYTES: usize = 384 * 1024 * 1024;

/// Run `f` on a fresh thread with the VM's large [`VM_STACK_BYTES`] stack, returning its result.
/// The M:N engine's cooperative recursion (and any deep user recursion) needs this stack, so the
/// several `run_*_parallel` helpers spawn it inline. Exposed so the `chezzi test` runner can run
/// its M:N test pass on the same footing without duplicating the spawn boilerplate. Panics in `f`
/// propagate (the join re-panics), matching the run helpers.
pub fn on_vm_stack<F, R>(f: F) -> R
where
    F: FnOnce() -> R + Send + 'static,
    R: Send + 'static,
{
    std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(f)
        .expect("failed to spawn VM-stack thread")
        .join()
        .expect("VM-stack thread panicked")
}

/// Configured worker count for the M:N OS-thread engine. `0` = auto (size to
/// [`std::thread::available_parallelism`]). Set once at startup from `--threads=N` /
/// `CHEZZI_THREADS` (see `main::cmd_run`), BEFORE the run starts its workers ([`worker_count`]).
static WORKER_OVERRIDE: AtomicUsize = AtomicUsize::new(0);

/// The ONLY way production code sets a scope-cancel or ancestor-cancel flag, called only by the one
/// cancel entry's file (`mnsched_verdict.rs`). `Relaxed` is enough: a fiber re-checks the flag under
/// its sched's core lock before it parks, and the cancel's drain takes that same lock after this
/// store. So a park either reads the flag, or is filed before the drain and found by it (W13-8).
pub(crate) fn trip_cancel_flag(flag: &AtomicBool) {
    flag.store(true, Ordering::Relaxed);
}

/// TICKET-200 — THE answer to "is this scope cancelled": its own flag or any ancestor's (an
/// `Executor`'s `cancel` trips a flag a job's nursery scope carries in `JoinScope::ancestors`).
/// `SchedCore::scope_cancel_tripped` reads it under the core lock; `poller::register` reads a
/// snapshot of it under the registry lock, so a socket park re-checks the same flags every other
/// park path does (DEC-118).
pub(super) struct ScopeCancel {
    pub(super) own: Arc<AtomicBool>,
    pub(super) ancestors: Vec<Arc<AtomicBool>>,
}

impl ScopeCancel {
    pub(super) fn tripped(&self) -> bool {
        self.own.load(Ordering::Relaxed) || self.ancestors.iter().any(|a| a.load(Ordering::Relaxed))
    }
}

/// A process-wide lock serializing every test that WRITES [`WORKER_OVERRIDE`]. The override is
/// process-global and the harness runs tests on multiple threads, so an unguarded store would change
/// the worker count under every concurrent parallel test. Same shape and same reason as
/// `native::rand::TEST_RNG_LOCK`: hold it across the whole set-run-restore sequence. A test that
/// forces a count must start with [`rerun_in_child`].
#[cfg(any(test, feature = "test-api"))]
pub static TEST_WORKER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// TICKET-284 — test-only: set inside the forced child of
/// `an_adopted_exit_keeps_its_output_at_every_depth` (`src/vm/tests/executor_cut.rs`), the one test
/// that sets it. The two holds in `Disp::Finish` and
/// `MnSched::take_finished_streams` fire only while it is set, so no other test pays them or sees
/// the order they force.
#[cfg(test)]
pub(crate) static HOLD_ADOPTED_EXIT: AtomicBool = AtomicBool::new(false);

/// TICKET-230: `set_worker_count` sets the cap of the process-wide `width::RUNNERS`, so a test that
/// forces a count throttles every concurrently running lib test. It re-runs itself alone in a child
/// copy of the test binary, which has its own gate. Returns `true` in the parent (the child already
/// ran the body) and `false` in the child.
#[cfg(any(test, feature = "test-api"))]
pub fn rerun_in_child(module: &str, name: &str) -> bool {
    if std::env::var_os("CHEZZI_FORCED_COUNT_CHILD").is_some() {
        return false;
    }
    // libtest names a test by its path inside the crate: the caller's `module_path!()` without
    // the crate name, then the fn name.
    let module = module.split_once("::").map_or(module, |(_, rest)| rest);
    let test_path = format!("{module}::{name}");
    let out = std::process::Command::new(std::env::current_exe().expect("current_exe"))
        .args([
            test_path.as_str(),
            "--exact",
            "--test-threads=1",
            "--nocapture",
        ])
        .env("CHEZZI_FORCED_COUNT_CHILD", "1")
        .output()
        .expect("spawn forced-count child");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && stdout.contains(" 1 passed;"),
        "forced-count child {test_path} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    true
}

/// Override the M:N engine's worker count. `0` restores auto (= `available_parallelism()`). Must be
/// called before the first parallel run; see [`WORKER_OVERRIDE`].
///
/// `#[cfg(test)]` forces [`test_baseline_worker_count`] first — see its doc for why: this is the
/// defined point that makes a test's forced count immune to the `CHEZZI_THREADS` baseline racing in
/// after it, rather than before.
pub fn set_worker_count(n: usize) {
    #[cfg(any(test, feature = "test-api"))]
    test_baseline_worker_count();
    WORKER_OVERRIDE.store(n, Ordering::Relaxed);
}

/// Test-only: the process baseline worker count established by `CHEZZI_THREADS` for this test
/// binary — `0` (auto) if the var is unset/empty. Resolved into [`WORKER_OVERRIDE`] exactly once,
/// forced at TWO defined points rather than left to whichever thread happens to read
/// `worker_count()` first: [`worker_count`] forces it (as its own first statement, same as before)
/// for plain readers, and — this is what closes the hazard below — [`set_worker_count`] ALSO forces
/// it, before its own store, for every WRITER. That is what turns `CHEZZI_THREADS=2 cargo test` into
/// a real second-schedule differential over the whole suite (`docs/contributing/bug-discovery.md` Tier 2): every
/// test that ever reaches `worker_count()` gets the override, not just the ones that happen to run
/// late.
///
/// Returns the resolved baseline so callers that transiently override the count under
/// [`TEST_WORKER_LOCK`] can restore to it instead of hardcoding `0` — hardcoding `0` would silently
/// drop the `CHEZZI_THREADS` differential for every test that runs later in the same process, right
/// after the one that restores it.
///
/// An unparseable `CHEZZI_THREADS` panics with a clear message rather than falling back to auto: a
/// broken env var should fail the run loudly, not quietly execute the suite at `auto` while claiming
/// to gate a second schedule (deliberately stricter than `main::cmd_run`'s CLI path, which only warns
/// and keeps running the program — a differential gate that can silently do nothing is not a gate).
///
/// The init closure stores to [`WORKER_OVERRIDE`] DIRECTLY rather than through [`set_worker_count`]
/// — calling back into `set_worker_count` here would reenter this very `OnceLock::get_or_init` on the
/// thread that is still inside it, which is UB (the std docs: current implementation deadlocks).
/// That direct store is also why a test forcing a count is provably immune to this baseline, not just
/// probably immune: [`set_worker_count`] forces this `OnceLock` to finish resolving (running the
/// closure itself, or blocking on a concurrent racer who is) BEFORE it performs its own store, so by
/// the time a forced `set_worker_count(4)` returns, the baseline write — if the closure had one left
/// to do — has already happened and cannot land after it. Before this, the only synchronization was
/// [`TEST_WORKER_LOCK`], which does not exclude this `OnceLock`: the initializer runs under the same
/// lock, on the same thread, so `worker_count()` reached from inside a forced test's own body could
/// still be the FIRST call in the whole process and fire the closure there — at `CHEZZI_THREADS=1`
/// that clobbered a forced `4` down to `1` mid-test, voiding whatever the forced count existed to
/// arm.
#[cfg(any(test, feature = "test-api"))]
static TEST_WORKER_BASELINE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

#[cfg(any(test, feature = "test-api"))]
pub fn test_baseline_worker_count() -> usize {
    *TEST_WORKER_BASELINE.get_or_init(|| {
        let n = match std::env::var("CHEZZI_THREADS") {
            Ok(raw) if !raw.trim().is_empty() => {
                let s = raw.trim();
                s.parse::<usize>().unwrap_or_else(|_| {
                    panic!(
                        "CHEZZI_THREADS='{s}' is not a valid worker count for the test binary \
                         (expected a non-negative integer; 0 = all cores)"
                    )
                })
            }
            _ => 0,
        };
        if n != 0 {
            WORKER_OVERRIDE.store(n, Ordering::Relaxed);
        }
        n
    })
}

/// The effective M:N worker count: the configured override, or `available_parallelism()` when unset
/// (`0`). Always `>= 1`. Read by the scheduler's `nworkers` and the runner budgets so they agree.
pub fn worker_count() -> usize {
    #[cfg(test)]
    test_baseline_worker_count();
    // TICKET-213 — the auto count is read from the OS once per process: `available_parallelism()`
    // is a syscall plus cgroup file reads, and the task-start path asks several times per task
    // (measured: 2000 Executor round trips at the default count 374 ms, at `--threads=28` 117 ms).
    static AUTO: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    match WORKER_OVERRIDE.load(Ordering::Relaxed) {
        0 => *AUTO.get_or_init(|| {
            std::thread::available_parallelism()
                .map(|x| x.get())
                .unwrap_or(1)
                .max(1)
        }),
        n => n.max(1),
    }
}

/// Every demote of this process: a worker that handed its runner slot to a replacement thread
/// ([`Vm::demote_once`]). `CHEZZI_SCHED_STATS=1` prints it as `demotes=<n>`.
static DEMOTES: AtomicUsize = AtomicUsize::new(0);

/// How many workers this process has demoted so far (see [`DEMOTES`]).
pub fn demote_count() -> usize {
    DEMOTES.load(Ordering::Relaxed)
}

/// Every 5 ms re-arm or poll wakeup a wait took to notice a halt: a capped timed wait that
/// expired with its op not done ([`note_tick`]). An op's own deadline wake is not one.
/// `CHEZZI_SCHED_STATS=1` prints it as `ticks=<n>`.
static TICKS: AtomicUsize = AtomicUsize::new(0);

/// Count one poll wakeup (see [`TICKS`]).
pub(crate) fn note_tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

/// How many poll wakeups this process took so far (see [`TICKS`]).
pub fn tick_count() -> usize {
    TICKS.load(Ordering::Relaxed)
}

/// Every idle or spinning worker woken (`MnSched::take_runnable`): a wait on `idle_cv` or
/// `spin_cv` that returned without timing out. One ready fiber should wake at most one
/// (`MnSched::wake_idle`). `CHEZZI_SCHED_STATS=1` prints it as `wakes=<n>`.
static WAKES: AtomicUsize = AtomicUsize::new(0);

/// Count one worker wakeup (see [`WAKES`]).
pub(crate) fn note_wake() {
    WAKES.fetch_add(1, Ordering::Relaxed);
}

/// How many worker wakeups this process took so far (see [`WAKES`]).
pub fn wake_count() -> usize {
    WAKES.load(Ordering::Relaxed)
}

/// Every deadlock verdict of this process: its awake count dropped to 0 with tasks alive
/// ([`quiesce::Awake`], [`MnSched::on_deadlock`]). `CHEZZI_SCHED_STATS=1` prints it as
/// `deadlocks=<n>`.
static DEADLOCKS: AtomicUsize = AtomicUsize::new(0);

/// How many times the awake count of a run of this process reached 0 with tasks alive (see
/// [`DEADLOCKS`]).
pub fn deadlock_count() -> usize {
    DEADLOCKS.load(Ordering::Relaxed)
}

/// [`CallFrame::jit_resume`] of a frame with no compiled entry waiting. No proto has this `ip`.
const NO_RESUME: usize = usize::MAX;

/// One activation record.
// `Clone` is only used to snapshot a generator's suspended frames (experimental); the hot call
// paths never clone a frame.
#[derive(Clone)]
struct CallFrame {
    proto: ProtoId,
    ip: usize,
    /// Index into the operand stack where this frame's slots begin.
    base: usize,
    /// A `CALL_YIELD`-materialized `Call` frame keeps its callee word at `base - 1` (the
    /// caller's pending operand). Its return must truncate there, not at `base`, so the result
    /// lands on the callee's slot — `return_finish` reads this. Every other door drops the
    /// callee before `finish_frame` (`do_call`'s copy-within) and leaves this `false`.
    callee_below: bool,
    /// This frame was materialized by a `CALL_YIELD` unwind (`run_compiled` buffered it; the
    /// caller below is parked past ITS call awaiting this frame's return). When the frame
    /// returns compiled, `try_run_jit` marks that caller for compiled re-entry so the chain
    /// unwinds compiled. Ordinary frames — including loop-`YIELD`-resumed ones, whose
    /// `entry_ip > 0` is a loop header, not a materialized call — leave this `false`, so their
    /// return never marks the caller (marking it would re-nest the next call and re-deopt at
    /// its back-edge: `poly_method_compiles_with_zero_bails`).
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    yield_parked: bool,
    /// The `ip` at which this frame may go back into compiled code ([`NO_RESUME`]: none): the header
    /// of a loop whose proto is compiled, or the op a yield parked the frame at. The dispatcher
    /// enters there when the frame reaches that `ip`. A hint only: at a block start every operand
    /// is on the operand stack, and the compiled selector hands any other `ip` straight back. It is
    /// the frame's, so a call it makes, or another fiber on this `Vm`, does not lose it.
    #[cfg_attr(not(feature = "jit"), allow(dead_code))]
    jit_resume: usize,
    /// Module globals this frame resolves top-level names against (home-globals).
    home: GcRef,
    /// The closure object backing this frame, if it is a closure call (for `GetCaptured`).
    closure: Option<GcRef>,
    /// Whether this frame counts toward the call-depth limit (user calls do; module toplevels
    /// don't).
    counted: bool,
    /// Module toplevel frame — a `?` unhandled here is a top-level unhandled error that exits the
    /// program; a bare expression statement's value is discarded (`chezzi check` warns, W8-2).
    is_toplevel: bool,
    /// Calls registered by `defer` in this frame, in source order. Drained LIFO when the frame
    /// exits (return / `?` / panic). Receiver/args are evaluated at the `defer` statement and held
    /// here as values; the call runs at drain. GC-rooted in [`Vm::collect`].
    deferred: Vec<Deferred>,
    /// Stack of lexical defer-scope markers (each = `deferred.len()` at `EnterDeferScope`). A
    /// `LeaveDeferScope` drains `deferred` back down to the top marker, giving block-scoped defer:
    /// a block's defers run when that block exits, not when the whole frame does.
    defer_markers: Vec<usize>,
    /// `eager_scheds.len()` at frame entry (mirrors [`Handler::nursery_len`]). A `?`/return that escapes
    /// a `parallel` body in this frame jumps past the `JoinNursery` that would pop the nursery;
    /// `do_return` truncates `eager_scheds` back to this length so the stale nursery (and its GC-rooted
    /// pending-task args) is reclaimed instead of leaking to program exit.
    nursery_len: usize,
    /// Source span of the call site that pushed this frame (where the function was invoked). Used to
    /// build a runtime stack trace; not part of execution.
    call_span: Span,
    /// How many argument values this frame was actually entered with — `stack.len() - base` at
    /// [`Vm::finish_frame`], i.e. BEFORE the remaining local slots are nil-reserved. Read only by
    /// [`crate::base::op::Op::JumpIfProvided`], so the callee's own prologue can tell an OMITTED
    /// trailing argument (which it must fill from the parameter's declared default) from one the
    /// caller supplied. Computed at the single shared frame-entry point, so every door —
    /// `push_frame`, `push_frame_in_place`, generators, `spawn`, `defer` — gets it
    /// without threading anything through the call sites.
    argc: usize,
    /// What the return does with the value before the caller sees it: `Push` for a call, an
    /// operator's post-step for a hook frame ([`RetAction`]).
    ret: RetAction,
}

/// Experimental generators — a suspended generator's body: its one frame (a `yield` sits only in
/// the body frame, never in a call below it), the frame's stack slots and the `recover` handlers
/// it installed. A resume copies them onto the caller's stacks ([`Vm::gen_resume`]) and a `yield`
/// copies them back ([`Vm::gen_yield`]), so `frame.base` is 0 here and each handler's
/// `stack_len`/`frame_len`/`call_depth` counts from the frame.
#[derive(Clone, Default)]
struct GenCtx {
    frame: Option<CallFrame>,
    stack: Vec<Value>,
    handlers: Vec<Handler>,
}

/// Experimental generators — lifecycle of a generator object.
#[derive(Clone)]
enum GenState {
    /// Created but not yet started: holds the call args until the first `.next()` builds the frame.
    Pending(Vec<Value>),
    /// Started and suspended at a `yield`; its frame and slots live in [`Parked::ctx`].
    Suspended,
    /// Body returned / fell off the end (or faulted). Every further `.next()` yields `None`.
    Done,
}

/// Experimental generators — the half of a generator that a resume takes: its lifecycle state and
/// its suspended context. See [`GeneratorCore::parked`].
#[derive(Clone)]
pub(crate) struct Parked {
    state: GenState,
    ctx: GenCtx,
}

impl Parked {
    /// A finished generator's box: every later resume yields `None`.
    fn done() -> Parked {
        Parked {
            state: GenState::Done,
            ctx: GenCtx::default(),
        }
    }
}

// Many threads read a parked generator at once (`AtomicBox::with`), so `Parked` must be `Sync`;
// a `Cell` or `RefCell` added to it fails here.
const _: fn() = || {
    fn s<T: Send + Sync>() {}
    s::<Parked>();
};

/// Experimental generators — the heap payload of an `Obj::Generator`. A one-shot coroutine driven
/// by `.next()`: each call resumes it ([`Vm::gen_resume`]) until the next `Op::Yield`
/// (returns `Some(v)`) or the body ends (`None`, state → `Done`). Generators hold live VM frame
/// state; a task reaches one by handle (M3.4), and a second driver faults `generator already
/// running` (`yield` was never part of the removed interpreter's surface).
#[derive(Clone)]
pub(crate) struct GeneratorCore {
    proto: ProtoId,
    home: GcRef,
    closure: Option<GcRef>,
    /// M2.4 — the parked state and context behind one atomic owner pointer (`vm/rvec.rs`). A
    /// resume takes the box (`Vm::gen_take`) and puts it back when the body suspends or ends; a
    /// null pointer means a run holds the generator, so a second resume, on this thread or
    /// another, faults "generator already running" and never writes the frames twice. The `Arc`
    /// lets the running body frame's [`core::GenHold`] put it back from a dropped task context.
    parked: Arc<rvec::AtomicBox<Parked>>,
}

// Hand-rolled so `CallFrame`/`Handler`/`Deferred` need not derive `Debug` (keeps the hot call
// record free of an unused derive); prints lifecycle + frame count, not the whole parked stack.
impl std::fmt::Debug for GeneratorCore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (state, frames) = self.parked.with(|p| match p {
            Some(p) => (
                match &p.state {
                    GenState::Pending(_) => "Pending",
                    GenState::Suspended => "Suspended",
                    GenState::Done => "Done",
                },
                usize::from(p.ctx.frame.is_some()),
            ),
            None => ("Running", 0),
        });
        f.debug_struct("GeneratorCore")
            .field("proto", &self.proto)
            .field("state", &state)
            .field("parked_frames", &frames)
            .finish()
    }
}

impl GeneratorCore {
    /// GC roots held while the generator is suspended: its home + backing closure, every object on
    /// its parked stack, each parked frame's home/closure/deferred roots, and any not-yet-consumed
    /// `Pending` call args. Reachable only through the generator object, so missing one is a
    /// use-after-free. (When the generator is running, a run holds the parked box — its
    /// frames/stack are the live `Vm` roots — so this returns just home/closure.)
    fn gc_roots(&self) -> Vec<GcRef> {
        let mut out = vec![self.home];
        if let Some(c) = self.closure {
            out.push(c);
        }
        self.parked.with(|p| {
            if let Some(p) = p {
                if let GenState::Pending(args) = &p.state {
                    // `child_gcref` roots boxed floats too, not just true `Obj`s.
                    out.extend(args.iter().filter_map(|v| v.child_gcref()));
                }
                p.ctx.root_view().walk(&mut out);
            }
        });
        out
    }
}

/// The four set operators (gap #3): `|`→union, `&`→intersection, `-`→difference,
/// `^`→symmetric-difference. Selects the algebra in `Vm::set_op`.
#[derive(Clone, Copy)]
enum SetOp {
    Union,
    Intersection,
    Difference,
    SymmetricDifference,
}

/// A call registered by `defer`, with its receiver/arguments already evaluated. The held values are
/// GC roots while the deferred call is pending.
#[derive(Clone)]
enum Deferred {
    /// `defer f(args)` — invoke the callable value with the args (`invoke_value`).
    Call {
        callee: Value,
        args: Vec<Value>,
        span: Span,
    },
    /// `defer recv.name(args)` — dispatch the method on the receiver.
    Method {
        recv: Value,
        method: crate::base::method_table::MethodId,
        /// The `defer` site's own method-IC id.
        ic: u32,
        args: Vec<Value>,
        span: Span,
    },
}

impl Deferred {
    /// The GcRefs this deferred call keeps alive (callee/receiver + arguments).
    fn roots(&self) -> impl Iterator<Item = GcRef> + '_ {
        let (head, args) = match self {
            Deferred::Call { callee, args, .. } => (callee, args),
            Deferred::Method { recv, args, .. } => (recv, args),
        };
        // `child_gcref` roots BOTH true `Obj`s and boxed floats — a deferred/spawn arg may
        // be a boxed float and must stay alive until the call runs.
        std::iter::once(head)
            .chain(args.iter())
            .filter_map(|v| v.child_gcref())
    }
}

/// A task registered by `spawn`, awaiting its nursery's join barrier (C4). The callee/receiver and
/// arguments are evaluated at the `spawn` statement (Go's arg-evaluation timing) and held by
/// handle (M3.4); the body runs at the `parallel` `}`. A `spawn` block is lowered to
/// a zero-arg closure, so it rides the `Call` variant.
/// The held values are GC roots while the task is pending (see [`Vm::collect`]).
/// `Clone` is shallow (a `Value`/`GcRef` copy — both originals and clones stay rooted).
#[derive(Clone)]
enum PendingCall {
    /// `spawn f(args)` (or a `spawn` block, lowered to a zero-arg closure) — invoke the callable.
    /// `spawn recv.m(args)` is this shape too: its callee is the site's entry thunk and the
    /// receiver is argument 0 (TICKET-235, `Vm::task_entry`).
    Call {
        callee: Value,
        args: Vec<Value>,
        span: Span,
    },
}

impl PendingCall {
    /// The GcRefs this pending task keeps alive (callee + arguments).
    fn roots(&self) -> impl Iterator<Item = GcRef> + '_ {
        let PendingCall::Call {
            callee: head, args, ..
        } = self;
        // `child_gcref` roots BOTH true `Obj`s and boxed floats — a deferred/spawn arg may
        // be a boxed float and must stay alive until the call runs.
        std::iter::once(head)
            .chain(args.iter())
            .filter_map(|v| v.child_gcref())
    }
}

/// M19 Phase 4/5b — a struct-field inline-cache cell: the field `idx` last resolved at this call
/// site, plus the `tid` (struct layout id) it was resolved against. Holds plain ints (no `GcRef`), so
/// it is invisible to GC, snapshots, and `swap_ctx`. A hit requires `tid == obj.tid` (a pure-int
/// compare — every instance of a given `tid` shares the field layout, so the cached `idx` is the
/// right slot), replacing P4's field-name string re-verify. `tid == TID_NONE` is the empty/sentinel
/// state: it never matches a live struct (unregistered structs also carry `TID_NONE`, so they fall to
/// the probe), forcing a fill on first use and barring a false hit across distinct unregistered types.
#[derive(Clone, Copy)]
struct IcCell {
    idx: u32,
    tid: u32,
}

impl IcCell {
    /// `tid` is the sole liveness gate (a hit requires `tid != TID_NONE && tid == obj.tid`); the
    /// `idx: u32::MAX` is just a defensive default, not a sentinel — don't reintroduce idx-based
    /// empty-checking.
    const EMPTY: IcCell = IcCell {
        idx: u32::MAX,
        tid: TID_NONE,
    };
}

/// M19 Phase 6 — one *way* of a method-call inline cache. `tid` is the struct layout id the cached
/// dispatch was resolved for (the sole liveness gate, like [`IcCell`]); a hit requires
/// `tid != TID_NONE && tid == recv.tid`, so an empty way or a different receiver type re-resolves.
/// `proto` is the resolved method body (program-global, stable across heaps); `module_idx` recovers
/// the method's home module from the *current* heap's `module_objs` on the fast path — held as an
/// index, NOT a `GcRef`, so the way stays heap-independent (invisible to GC / snapshots / `swap_ctx`,
/// exactly like the field IC). Module-member / core-type calls never fill a way (they don't match
/// the `Obj::Struct` guard) and so always take the slow path.
#[derive(Clone, Copy)]
struct MethodIcCell {
    tid: u32,
    proto: ProtoId,
    module_idx: u32,
}

impl MethodIcCell {
    const EMPTY: MethodIcCell = MethodIcCell {
        tid: TID_NONE,
        proto: 0,
        module_idx: 0,
    };
}

/// Number of ways in the polymorphic method-call IC. A bounded-megamorphic site (e.g. a
/// `List[Shape]` walked at one `.area()` call across N≤4 distinct struct types) keeps every receiver
/// type cached so each call HITS a way and flattens — no monomorphic-refill thrash. Four covers the
/// common protocol fan-out; a 5th+ distinct type tips the site sticky-generic (see [`MethodIcSite`]).
const METHOD_IC_WAYS: usize = 4;

/// M19 — an N-way *polymorphic* method-call inline cache, one per `CallMethod` call site (indexed by
/// the baked `ic` id). Generalises the old single [`MethodIcCell`] to [`METHOD_IC_WAYS`] tid-keyed
/// ways with the binop quickening's sticky-deopt discipline: fill the next free way on a miss; once
/// all ways are occupied AND a further distinct `tid` arrives, latch `sticky` so the site stops
/// probing the ways and goes straight to the (clone-free) slow path — mirroring `Q_GENERIC` (one-way,
/// never clears, so a polymorphic site never thrashes). Holds only ints (tids / proto ids / u32
/// module indices), no `GcRef`, so it stays heap-independent like `field_ic`/`method_ic`/`quicken`:
/// never snapshotted, never swapped in [`Vm::swap_ctx`]. Each way is tid+arity re-guarded on every
/// hit, so a wrong body can never dispatch.
#[derive(Clone, Copy)]
struct MethodIcSite {
    ways: [MethodIcCell; METHOD_IC_WAYS],
    /// One-way latch: set when a 5th distinct `tid` overflows a full set of ways. Once sticky, the
    /// fast-path probe is skipped entirely (every receiver type beyond the 4 cached goes slow).
    sticky: bool,
}

impl MethodIcSite {
    const EMPTY: MethodIcSite = MethodIcSite {
        ways: [MethodIcCell::EMPTY; METHOD_IC_WAYS],
        sticky: false,
    };
}

/// TICKET-215 — what names a bare fn value in [`Vm::fn_values`]: a Chezzi fn item by proto, a native
/// std fn by member name + fn pointer, an extern fn by its shared `Arc<Cffi>` address, a universe
/// builtin by name (TICKET-226).
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) enum FnKey {
    Proto(ProtoId),
    Native(Box<str>, usize),
    Cffi(usize),
    Builtin(crate::base::builtin::Builtin),
}

/// TICKET-226 — how a callable value runs: [`Vm::callable`]'s answer, read by call,
/// `prepare_worker`, `Executor.submit` and the entrypoint. Holds only `Copy`/cheap fields, so reading it allocates
/// nothing on the hot user-fn/closure paths.
pub(crate) enum Callee {
    Func {
        proto: ProtoId,
        home: GcRef,
    },
    Closure {
        proto: ProtoId,
        home: GcRef,
    },
    Native {
        func: crate::native::NativeFn,
        kind: crate::native::Kind,
        defaults: &'static crate::base::builtin_method::DeclDefaults,
    },
    Builtin(crate::base::builtin::Builtin),
    Cffi(std::sync::Arc<crate::native::cffi::Cffi>),
}

pub struct Vm {
    program: Arc<Program>,
    heap: Heap,
    stack: Vec<Value>,
    frames: Vec<CallFrame>,
    /// Captured stdout. BYTES, not `String` (W6-9): `Writer.write_bytes` on an `io.stdout()` backing
    /// must be byte-exact like Python's `sys.stdout.buffer.write` / Go's `os.Stdout.Write`, and a
    /// `String` buffer forced a `from_utf8_lossy` hop. Decoded once, at the Rust capture boundary
    /// ([`Vm::take_out`] and the `run_*` helpers) — and NEVER where a comparison is made: a lossy
    /// decode maps `ff` and `fe` alike and would blind any byte-level comparator, so callers that need
    /// one (the CPython differential, `src/difftest/`) diff these raw bytes via `crate::run::run_file_bytes`
    /// ([`RunOutputRaw`]) instead.
    out: Vec<u8>,
    /// Captured stderr (written by `std.io.eprint`). Separate from `out` so streams don't mix.
    stderr: Vec<u8>,
    /// `Some` while a daemon runs: a buffered run keeps what it prints in its group's streams, at the
    /// print. `out` and `stderr` reach a reader only at the task's end, and `main` can end first.
    daemon_streams: Option<DaemonStreams>,
    /// Runtime configuration the native std modules read (args/env/stdin). Default = inert.
    host: crate::native::HostConfig,
    call_depth: usize,
    /// M3.1 — the run's one module table (`vm/module_table.rs`): each module's namespace object,
    /// by module index (run-once cache + import targets). Every `Vm` of the run holds this one
    /// table (`Vm::spawn_worker`), so a module that initializes after a task started is visible
    /// to that task.
    module_objs: Arc<module_table::ModuleTable>,
    /// The run's shared one-character ASCII strings (`vm/char_table.rs`), one table for every `Vm` of
    /// the run like `fn_values`. GC roots (`Vm::gc_roots`); never swapped.
    char_strs: Arc<char_table::CharTable>,
    /// M19 Phase 3 — per-heap intern cache for `ConstStr` literals. Keyed by the literal's data
    /// pointer (`s.as_ptr()`), which is stable for the program's lifetime (the `String` lives in the
    /// immutable `Arc<Program>`). A `ConstStr` push reuses the cached `Obj::Str` instead of
    /// alloc+clone+box every time — strings are never mutated in place, and there is no identity
    /// operator, so aliasing is unobservable. The cached `GcRef`s are GC roots (see [`Vm::collect`])
    /// so they're never swept; the cache is per fiber, so a context that owns side state swaps it in
    /// [`Vm::swap_ctx`] (like `executors`).
    str_intern: fxhash::FxHashMap<usize, GcRef>,
    /// TICKET-215 / M3.1 — the one fn object per [`FnKey`] for the whole run (see
    /// [`Vm::fn_value`]): every `Vm` of a run holds this one table (`Vm::spawn_worker`), as it
    /// holds the run's module objects, so a fn a task reads from a global and one it received by
    /// copy are one value. GC roots (`Vm::gc_roots`); never swapped.
    fn_values: Arc<std::sync::Mutex<fxhash::FxHashMap<FnKey, GcRef>>>,
    /// Run-shared stable callback identities for FFI callback args (`vm/root_registry.rs`
    /// `CallbackRoots`): process-unique token -> rooted closure/function `GcRef`. Shared with every
    /// worker `Vm` like `fn_values`, and walked by `gc_roots`.
    callback_roots: Arc<std::sync::Mutex<CallbackRoots>>,
    /// Run-shared `ffi.pin` table (`vm/root_registry.rs` `PinnedCallbacks`): process-unique pin id ->
    /// rooted callback closure `GcRef`. Shared with every worker `Vm` like `callback_roots`, and
    /// walked by `gc_roots`. `ffi.unpin` removes the root and poisons the cffi trampolines.
    callback_pins: Arc<std::sync::Mutex<PinnedCallbacks>>,
    /// M19 Phase 4 — per-call-site struct-field inline caches, indexed by the `ic` id baked into
    /// `GetField`/`SetField` ops (dense `0..program.field_ic_sites`). Holds field indices, not
    /// `GcRef`s, so it carries no heap state: never snapshotted, never swapped in [`Vm::swap_ctx`].
    /// Safe because a worker shell's `Vm` runs one OS thread with one fiber swapped in at a time — many
    /// fibers share the shell's `field_ic`, but never concurrently (no race). Each cell self-verifies,
    /// so sharing is always sound.
    field_ic: Vec<IcCell>,
    /// M19 Phase 6 / N-way poly — per-call-site method inline caches, indexed by the `ic` id baked
    /// into `CallMethod` ops (dense `0..program.method_ic_sites`). Each site is an N-way
    /// [`MethodIcSite`] holding proto ids + module indices, not `GcRef`s, so it carries no heap state:
    /// never snapshotted, never swapped in [`Vm::swap_ctx`]. Same sharing argument as `field_ic` —
    /// sequential heap-less fibers / per-worker `Vm`s, each way tid-guarded so it self-verifies.
    method_ic: Vec<MethodIcSite>,
    /// DEC-301 Task 4 — the optional Cranelift JIT (feature `jit`). The feature is the switch: a
    /// build without it has no JIT and `jit_enabled` is absent; the CLI's default build enables it
    /// and starts with it on. Program-derived compiled code, so it is not per-fiber state: never
    /// swapped in [`Vm::swap_ctx`].
    #[cfg(feature = "jit")]
    jit_enabled: bool,
    #[cfg(feature = "jit")]
    jit: Option<jit::Jit>,
    /// The run's shared JIT module and eligibility table, made by the root `Vm` and cloned into
    /// every worker (`Vm::spawn_worker`), so a spawn-heavy program scans and compiles each proto
    /// once per run instead of once per task `Vm`.
    #[cfg(feature = "jit")]
    jit_shared: Option<Arc<jit::SharedJit>>,
    /// Successful compiled entries, shared by every shell of the run (the spike's test reads it).
    #[cfg(feature = "jit")]
    jit_runs: Arc<std::sync::atomic::AtomicUsize>,
    /// Compiled entries that deopted to the interpreter, shared like `jit_runs`. Not counted: a
    /// planned exit (an interpreted op, a `return` the interpreter runs) and any exit of a module body.
    /// So a zero count proves that no native op of a function body deopted.
    #[cfg(feature = "jit")]
    jit_bails: Arc<std::sync::atomic::AtomicUsize>,
    /// A fault captured by a compiled loop back-edge, waiting for `Vm::on_step_fault`.
    #[cfg(feature = "jit")]
    jit_halt: Option<RuntimeError>,
    /// A compiled safepoint collected since the last `--max-heap` check ([`Vm::jit_over_cap`]).
    #[cfg(feature = "jit")]
    jit_collected: bool,
    /// What compiled code reads about the run ([`jit_poll::JitRun`]).
    #[cfg(feature = "jit")]
    jit_run: jit_poll::JitRun,
    /// The interpreter `ip` a `YIELD` status resumes at (a loop header).
    #[cfg(feature = "jit")]
    jit_resume_ip: usize,
    /// Frames a `CALL_YIELD` unwind materialized (`run_compiled`), innermost first — the unwind
    /// meets the deepest callee first, but the frames Vec wants call order. `try_run_jit` drains
    /// this buffer above its own frame, reversed, when the yield reaches it. Empty outside a
    /// `CALL_YIELD` unwind.
    #[cfg(feature = "jit")]
    jit_yield_frames: Vec<CallFrame>,
    /// Compiled-call nesting depth while `try_run_jit`'s entry is on the Rust stack. Only the outermost
    /// compiled frame has an interpreter frame; a nested one gets its own when the chain stops
    /// (`CALL_YIELD`).
    #[cfg(feature = "jit")]
    jit_nest: u32,
    /// Field values of a `NewStruct` helper, put back on a deopt so the interpreter builds the struct
    /// from the operands it had. Any `Value` can cross, so the walker roots this buffer.
    #[cfg(feature = "jit")]
    jit_saved_args: Vec<Value>,
    /// The run has exactly one runner slot (`worker_count() == 1`), so nothing else can pick up
    /// task work that becomes runnable: a compiled call chain must charge the reduction budget and
    /// yield its slice (`host_call`). Cached at construction; the override cannot change mid-run.
    #[cfg(feature = "jit")]
    jit_one_runner: bool,
    /// Test-only: method-table resolutions this run made through [`Vm::method_entry`], shared
    /// across the run's worker `Vm`s: the program may run on a worker thread, not the test's.
    #[cfg(test)]
    method_entry_calls: Arc<std::sync::atomic::AtomicU64>,
    /// Test-only: method bodies inlined at a `CallMethod`/`CallHook` site this run, shared across
    /// the run's worker `Vm`s. Incremented by `host_method_dispatch` once per inlined call, so a
    /// test can prove the inline path ran (before the change the counter stays 0).
    #[cfg(test)]
    inline_method_calls: Arc<std::sync::atomic::AtomicU64>,
    /// M19 Tier-2 — adaptive opcode quickening (PEP 659) state, one byte per program instruction,
    /// indexed by site `quicken_base[pid] + ip`. The un-fused generic binop arms (`Add..GtEq` reached
    /// by stack operands; `Eq`/`NotEq` always) specialize to an int/int fast path behind a deopt
    /// guard: `Q_COLD` → on first run observe operand types → `Q_INT` (int/int) or `Q_GENERIC`
    /// (sticky; never re-specializes, so a polymorphic site never thrashes). Holds only state bytes
    /// (no `GcRef`, no proto/heap handle), so it is heap-independent like `field_ic`/`method_ic`:
    /// never snapshotted, never swapped in [`Vm::swap_ctx`]. Behaviour is byte-identical to the
    /// generic (unquickened) path by construction.
    quicken: Vec<u8>,
    /// Prefix sum of per-proto `code.len()` over `program.protos` — the base offset into `quicken`
    /// for each proto, so a site id is `quicken_base[pid] + ip`. Built once in `Vm::new`; program-
    /// derived (heap-independent), so never swapped (mirrors `quicken`).
    quicken_base: Vec<u32>,
    /// The current frame's slot base — cached so local access doesn't re-walk `frames` each op.
    cur_base: usize,
    /// Active `recover` boundaries (a stack; the innermost is last). A runtime fault unwinds to the
    /// nearest handler whose frame is owned by the currently-running dispatch loop.
    handlers: Vec<Handler>,
    /// Set by `std.os.exit(code)` (clamped to `0..=255`). While set, the fault dispatch bypasses
    /// every `recover` handler and unwinds to the top — a hard, uncatchable halt; the driver then
    /// reports `code` as the process exit status.
    pending_exit: Option<i32>,
    /// TICKET-270 — this party is a fiber that called `os.exit` and counted itself with
    /// `QuiesceState::begin_exit_origin`; the `Disp::Finish` arm ends the count after the slot
    /// store. Per-`Vm` scratch like `pending_exit`: an exiting fiber unwinds without parking, so the
    /// worker that ran the call also runs its `Disp::Finish`. TICKET-284 — also set by
    /// `Vm::adopt_exit_output` on a fiber that took exit output out of a slot while `pending_exit`
    /// is set; that fiber also unwinds without parking.
    exit_origin: bool,
    /// The stack trace of the uncaught fault that propagates, captured before frames unwind. The
    /// **deepest** fault wins (`fault_trace_mark.depth` = frame count at capture): the original
    /// fault site captures first; a `defer`red call that itself faults runs while its owning frame
    /// is still on the stack (so it is deeper) and supersedes — matching Go's defer-supersedes
    /// semantics. A fault a `recover` entered after the write catches never supersedes it
    /// ([`Vm::on_step_fault`]'s capture). Dropped when the `recover` it was written under catches
    /// its fault ([`Vm::set_aside_caught_trace`]). Read by the driver.
    fault_trace: Option<Vec<TraceFrame>>,
    fault_trace_mark: TraceMark,
    /// The running task's place in the run's spawn tree, the key of its deadlock listing entry
    /// ([`deadlock::TaskPath`]). Each spawned task's is set at [`Vm::prepare_worker`].
    pub(super) task: deadlock::TaskPath,
    /// Test mode: collect before *every* instruction, to surface any missing GC root.
    gc_stress: bool,
    /// TASK B — parallel to [`Vm::eager_scheds`] (same length, pushed/popped in lockstep): the value of
    /// the current frame's `deferred.len()` captured when each nursery was entered (`EnterNursery`),
    /// i.e. the defer floor of that `parallel` body (plus its defer-scope marker count). Every
    /// exit but fall-through (`return`, `?`, `break`/`continue`, a fault, a cancel) reads it in
    /// `Vm::leave_level` / `Vm::leave_level_now`: the body's defers (those at `deferred[floor..]`)
    /// run BEFORE the nursery is reclaimed, and only THEN the enclosing blocks' defers.
    nursery_defer_floors: Vec<LevelFloor>,
    /// TICKET-048 — parallel to [`Vm::eager_scheds`] (same length, pushed and popped in lockstep): the
    /// source span of the `parallel` keyword that OPENED each nursery. Read when building the `DEADLOCK_MSG` fault so its
    /// headline names a real `path:line:col` instead of `Span::RUNTIME`.
    nursery_spans: Vec<Span>,
    /// Active `parallel` nurseries (C4), innermost last: `EnterNursery` pushes, `JoinNursery` and
    /// an escape pop. Its length is the nursery depth that [`CallFrame::nursery_len`] and
    /// [`Handler::nursery_len`] record. `Some` holds the nursery's scope on the fiber's sched; a
    /// `spawn` injects its task fiber there, to run concurrently with the body. See [`EagerScope`].
    eager_scheds: Vec<Option<EagerScope>>,
    /// TICKET-103 — the scope id of the fiber this shell is running; set on every swap-in by
    /// `run_one_fiber`.
    fiber_scope: Option<usize>,
    /// The daemon group of the running task: where a `spawn` outside `parallel` starts its task.
    /// Built at its first such `spawn`. `run_root` hands it to the root fiber and each task inherits
    /// it ([`ReadyWorker::into_fiber`]).
    daemons: DaemonGroup,
    /// gaps.md W7-56 — every `MnSched` alive in this run, so a wake with NO scheduler in scope can
    /// still reach a fiber parked on one. An eager `Executor` job's `Vm` had `mn == None`
    /// (`spawn_worker` does not set it — only `spawn_shell` sets `mn`), so its
    /// `send`/`close` took the no-sched branch and notified only the channel condvar; a fiber parked
    /// in `SchedCore::parked` is reachable ONLY through that sched's `wake_bucket`, and idle workers
    /// `cv.wait` untimed. The measured symptom was a job's value sitting in the queue while the
    /// nursery slept, then faulted `deadlock`. Walked by [`Vm::wake_on_send`] — the shared tail of
    /// every no-sched wake site (`send`/`close`/`trip`/bounded enqueue/bounded slot-free).
    ///
    /// `Weak`, so a finished nursery's sched drops normally and needs no deregistration; each walk
    /// prunes the dead entries. Shared (not copied) with every worker by [`Vm::spawn_worker`], and
    /// per-run for the same reason [`Vm::exec_registry`] is.
    sched_registry: SchedRegistry,
    /// Concurrency B1/B2: set by a blocking `recv` (empty channel) running inside an active nursery
    /// scheduler. It records the channel handle the running fiber is waiting on; `run_until` and the
    /// re-entrant call path break (without unwinding defers) when it is set, returning control to the
    /// scheduler so a sibling can run. Cleared by the scheduler when it resumes a fiber. It is a
    /// VM-global (not part of [`FiberCtx`]): only one fiber runs at a time per shell, so at most one
    /// suspend is pending.
    suspend: Option<GcRef>,
    /// TICKET-103 — origin scope of the fiber-owned nursery whose `JoinNursery` parked the running
    /// fiber; consumed by `run_one_fiber` into `Disp::JoinPark`.
    join_suspend: Option<usize>,
    /// TICKET-287 — the fault unwind the running fiber parked with ([`frames::FaultPark`]);
    /// moved into `Fiber::fault_park` at the park and back at the resume.
    fault_park: Option<frames::FaultPark>,
    /// `wait` (§6d) — the multi-channel analogue of `suspend`: the live arm-channel handles a blocking
    /// `wait` parked the running fiber on. Set by [`Vm::op_wait_poll`]'s M:N snapshot-park, consumed
    /// by [`Vm::run_one_fiber`]'s dispatch (`Disp::WaitPark`), which files the fiber under every key
    /// so any sibling `send` re-runs the `WaitPoll` and re-polls. Mutually exclusive with `suspend`
    /// (a fiber parks via one or the other, never both). A VM-global like `suspend` (one fiber runs
    /// at a time).
    /// Each entry is `(arm-channel handle, is_send)` so the park-gap re-check applies the right
    /// readiness predicate per arm: a recv arm wakes when its channel has a value / is closed; a SEND
    /// arm wakes when its bounded channel has a free slot (a receiver popped) / is closed.
    /// The leading `u32` is the arm's SOURCE index (an off arm is left out), so a rendezvous slot
    /// `park_wait` publishes settles to the right arm.
    wait_suspend: Option<Vec<(u32, GcRef, bool)>>,
    /// Bounded-channel backpressure — the send-side analogue of `suspend`: set by a blocking `send`
    /// on a FULL `Channel[T](cap)` running inside an active scheduler. Records the channel handle the
    /// running fiber is waiting for SPACE on. Routed by the worker loop to [`MnSched::park_send`],
    /// whose gap re-check waits for the OPPOSITE condition of a `recv` park (space-available, not
    /// message-waiting). A sibling `recv` that frees a slot wakes it ([`Vm::wake_senders`]). Mutually
    /// exclusive with `suspend`/`wait_suspend` (a fiber parks via exactly one). VM-global like
    /// `suspend` (one fiber runs at once).
    send_suspend: Option<GcRef>,
    /// The `Shared`/`RwShared` guard wait that parked the running fiber: the box lock's bucket key
    /// ([`core::BoxLock::park_key`]), consumed by `run_one_fiber` into `Disp::GuardPark`. The box
    /// method re-pushed its operands and rewound ([`Vm::take_update_guard`]).
    guard_suspend: Option<usize>,
    /// The `Executor` join that parked the running fiber: the joined sched, the join's slack and
    /// whether it settles past the deadline ([`Vm::join_daemons`]), consumed by `run_one_fiber`
    /// into `Disp::DaemonJoinPark`. The `shutdown` call re-pushed its receiver and rewound.
    daemon_join_suspend: Option<(Arc<MnSched>, usize, bool)>,
    /// TICKET-208 — where and why the running fiber asked to park: the deadlock text the in-place
    /// path raises for the same op, and the op's span. Set beside `suspend` / `send_suspend` /
    /// `wait_suspend`, moved to [`Fiber::park_site`] by `run_one_fiber`.
    park_site: Option<(&'static str, Span)>,
    /// The timer the running fiber is about to park on ([`ChannelCore::timer_wait`]): set beside
    /// `suspend` / `wait_suspend` by a timer park, moved to [`Fiber::timer_wait`] by
    /// `run_one_fiber`.
    timer_wait: Option<core::TimerWait>,
    /// The wait this thread is in right now, as the deadlock listing names it (its phrase and
    /// span): set by [`Vm::wait_begin`] / [`Vm::wait_demote`] from the wait's [`block::Blocked`],
    /// cleared by [`Vm::wait_end`]. A party the run's latched verdict ends reports this wait, not
    /// the first party's ([`Vm::run_exit_err`]).
    wait_site: Option<(&'static str, Span)>,
    /// TICKET-185 — the blocked party this `Vm` is running (a parked `send`'s offer, a parked
    /// `recv`'s slot, a `wait`'s offers and slots), carried across a park by [`Fiber::pending`].
    /// The re-run op settles it first ([`crate::vm::core::PendingOp::settle`]).
    pending: Option<crate::vm::core::PendingOp>,
    /// D5 — set when a blocking native call ([`crate::native::Kind::blocks`]) is reached under the M:N
    /// engine: instead
    /// of running inline (pinning the worker), `invoke_native` records the call here and returns a
    /// sentinel; the worker loop hands it to the dirty/blocking pool ([`Disp::Offload`]) and is freed.
    /// Like `suspend` it is a VM-global (one fiber runs at a time) and gates the result-push at the
    /// call site (via [`Vm::paused`]). Reset per schedule-in; never preserved across a park/offload.
    offload: Option<OffloadReq>,
    /// D6 — set when a non-blocking socket op (`read`/`write`/`accept`) returns `WouldBlock` under the
    /// M:N engine: instead of busy-retrying, `socket_method`/`listener_method` rewinds `ip` (the op
    /// re-executes on resume), records the fd + interest here, and returns a sentinel; the worker loop
    /// hands it to the netpoller ([`Disp::PollPark`]) and is freed. Sibling of `offload`/`suspend` (one
    /// fiber runs at a time) — gates the result-push at the call site via [`Vm::paused`]. Reset per
    /// schedule-in; never preserved across a park.
    poll_park: Option<PollPark>,
    /// D6b — a non-blocking `connect` whose handshake is in flight: the connecting stream + its poll
    /// key + guard (see [`ConnectInProgress`]). Unlike `poll_park` (reset per schedule-in), this must
    /// SURVIVE the writability park, so it lives in [`FiberCtx`] and swaps with the fiber; this `Vm`
    /// field just holds it while the fiber is swapped in. The resumed `net.connect` re-run takes it to
    /// finish the connect. `None` whenever no connect is mid-flight.
    pending_connect: Option<ConnectInProgress>,
    /// The guards this task's box-closure frames hold (`RetAction::Box`), innermost last. Live
    /// mirror of [`FiberCtx::held_guards`]: a parked holder keeps them, and a dropped task releases
    /// them. The frame's exit releases its guard ([`Vm::drop_ret`]).
    held_guards: Vec<core::UpdateGuard>,
    /// The place in line of a task parked for a guard (its writer count or reader admission),
    /// from its park to the re-run acquire, which takes the guard through it. Live mirror of
    /// [`FiberCtx::guard_ticket`]; dropping it leaves the line.
    guard_ticket: Option<core::WaitTicket>,
    /// The holds this task's generator body frames (`RetAction::Gen`) keep on their generators'
    /// slots, innermost last. Live mirror of [`FiberCtx::held_gens`]: a dropped task's holds put
    /// its generators back `Done`. The frame's `yield` or exit disarms its hold.
    held_gens: Vec<core::GenHold>,
    /// D6c — live mirror of [`FiberCtx::poll_timed_out`] while the fiber is swapped in: set by the poll
    /// thread on the detached fiber's ctx when a socket op's `timeout_ms` deadline elapsed before the
    /// fd became ready, swapped in here on schedule-in. `socket_method`/`listener_method` consume it at
    /// op ENTRY (after the `run_until` loop-top cancel check, so a sibling fault still wins): if set,
    /// clear it and return `Err("timeout")` instead of retrying the syscall. Snapshot-park path only.
    poll_timed_out: bool,
    /// B1 — live mirror of [`FiberCtx::poll_deadline`]: the absolute deadline of the `Socket.read`
    /// currently in flight on this fiber. A park REWINDS `ip` and re-executes the whole op, which would
    /// recompute `now + timeout_ms` from scratch — so a read that parks more than once (the ordinary
    /// outcome when a chunk ends mid-codepoint and the rest of it has not arrived) would restart its
    /// timeout budget on every park and could block forever. Latched on the first park of a `read` and
    /// cleared when that `read` finally returns a value. `None` = no read in flight.
    poll_deadline: Option<std::time::Instant>,
    /// N3(a) — live mirror of [`FiberCtx::poll_partial`]: `Some(owed)` iff the in-flight str `read`
    /// took 1-3 bytes off the fd that completed NO codepoint (they are carried, `owed` = carry len).
    /// A subsequent timeout on that read (netpoller-park re-entry or the demote loop) then reports the
    /// poll-once `Err("incomplete utf-8: …")` classification instead of `Err("timeout")` (which is
    /// documented as "nothing arrived"). Set at the same NeedMore points as the poll-once path, twinned
    /// with [`Vm::poll_deadline`] across [`Vm::swap_ctx`] (a park re-executes the op, so the flag must
    /// survive the ip-rewind), and cleared alongside it by [`Vm::drop_poll_latch`] on completion — a
    /// stale `Some` would make the NEXT read's timeout wrongly say "incomplete". Only str `read` sets
    /// it; `read_bytes`/`write`/`accept` never do. `None` = no partial taken.
    poll_partial: Option<usize>,
    /// W15-3 — bytes of the in-flight `write` already sent; survives a park's ip-rewind re-run,
    /// cleared by `drop_poll_latch`.
    poll_written: Option<usize>,
    /// Depth of native (Rust) callbacks currently on the host stack that re-enter Chezzi (operator
    /// overloads, `compare`/`hash`/`str` hooks, list HOFs, sorts, `Shared.update`, the executor
    /// drain, deferred calls). Their loop / recursion state lives on the Rust stack and cannot be
    /// parked into a [`Fiber`], so a `recv` reached while this is `> 0` cannot suspend — it faults
    /// `deadlock` instead (B1 v1 limitation). Maintained by [`Vm::guarded`].
    native_reentry: usize,
    /// TICKET-016 (W8-3) — the running task's identity in the process-global `Shared`/`RwShared`
    /// update guard registry. Live mirror of [`FiberCtx::guard_token`]: a task switch swaps it, so
    /// a holder parked in its box closure keeps its identity and a sibling on the same worker has
    /// its own. From the process-wide counter ([`fresh_guard_token`]).
    pub guard_token: u64,
    /// Structural depth already consumed by the ENCLOSING structural walks, when a user protocol
    /// hook (`eq` / `str`) runs from inside one. Every FAULTING [`MAX_STRUCTURAL_DEPTH`] guard tests
    /// `walk_base + depth`, so the budget is ONE shared allowance across a chain of nested
    /// protocol-hook calls — CPython's model, and the only thing that bounds the PRODUCT of
    /// hook-nesting depth × per-hook walk depth. Raised by [`Vm::guarded_walk`] (a hook run nested on
    /// the host stack) and by a parked `==` walk's or render's hook frame (`walk.rs`,
    /// `display.rs`), which its return or its unwind ([`Vm::drop_ret`]) lowers again.
    ///
    /// Per-fiber: a hook frame parks with it raised, so it travels in [`FiberCtx`] ([`Vm::swap_ctx`]),
    /// as Go keeps such state on the goroutine. Not in [`GenCtx`]: a `yield` runs in the generator
    /// body frame, never under a hook frame, so the value at a `yield` is the one its resume found.
    ///
    /// `recover` needs no restoration: a guarded walk unwinds through Rust `?` and restores, and a
    /// walk's hook frame restores in [`Vm::drop_ret`] as the unwind pops it.
    walk_base: usize,
    /// While `true`, [`Vm::values_equal_guarded`] does NOT dispatch a user `eq` — it compares
    /// structurally, all the way down. Set for exactly one window: `Atomic.cas`'s compare, which runs
    /// while holding the box's value mutex, where re-entering user code could block on that same
    /// `Atomic` and deadlock a non-reentrant lock with no deadlock report. The checker rejects an
    /// `Atomic[T]` payload that reaches a user `eq`, but that walk cannot see through a `Protocol`
    /// existential or an unresolved type param, so the safety property is enforced HERE and merely
    /// diagnosed there. No user code can run inside the window (that is the point), so it cannot
    /// leak across a yield — the flag is per-`Vm` and always cleared on the same statement that set it.
    eq_hook_off: bool,
    /// Monotonic count of streamed stdout writes made by this `Vm`. Read ONLY as a before/after delta
    /// around a native call, to answer "did THIS call emit to stdout" — see the `print_halt` gate in
    /// `call.rs`'s `invoke_native`. A counter, not a flag, so a native that re-enters Chezzi
    /// (`[1].map(f)` where `f` prints) still reports the write to every frame that spans it. Never
    /// reset; wrapping is unreachable (2^64 writes).
    ///
    /// The gate is only as good as "every streamed stdout write is counted here", so the ONLY writer
    /// is [`stream::write_out`], which is also the only door to the streamed handle — one statement
    /// does both (`gaps.md` W7-5e). A native cannot emit uncounted bytes without a `&mut Vm` it would
    /// have to bump. Do NOT collapse that into a static beside `stream::OUT`: a process-global counter
    /// means a sibling thread's write during my native call fires MY halt — the same cross-job
    /// contamination W7-5d removed, one layer down. Per-`Vm` is the correct shape.
    stdout_writes: u64,
    /// B3.4: the cancel flag of the `parallel` nursery this worker `Vm` runs under, cloned in when
    /// the worker is spawned (`sched.rs`). The first sibling to fault or `os.exit`
    /// sets it; every other worker observes it at a dispatch back-edge (loop top) or inside a
    /// blocking `recv`'s re-checking wait, and unwinds as the `cancelled` sentinel — so a faulted
    /// nursery aborts running siblings instead of join-then-report. `None` on the top-level VM
    /// (never a worker).
    cancel: Option<Arc<AtomicBool>>,
    /// The cancel flags of the ENCLOSING scopes of the scope this VM currently runs in (outermost
    /// first; empty at the top level and in the outermost nursery). Cancelling a scope must cancel its
    /// descendants, so every checkpoint reads these too ([`Vm::halt_requested`]) — a nested nursery
    /// keeps its OWN `cancel` (an inner fault must not cancel an outer sibling) but its fibers still
    /// die when an outer scope is cancelled. Re-pointed per fiber swap-in from
    /// [`JoinScope::ancestors`], exactly like `cancel`.
    cancel_outer: Vec<Arc<AtomicBool>>,
    /// TICKET-195 — why this party is unwinding when the fault is not its own ([`block::Cut`]).
    /// `Cut::Cancelled` (B3.4): this worker observed [`Vm::cancel`] and bailed, so the join can tell
    /// a swallowed cooperative abort apart from a real fault. `Cut::Delivered { floor }`
    /// (TICKET-096): a recorded child fault — or a reduced job fault — is unwinding this owner; with
    /// `floor = Some(n)`, a `recover` installed INSIDE nursery `n`'s body must not catch it, while
    /// one installed outside it still must (`tests/chz/spec/nursery_fault_verdict_test.chz`). Not in
    /// [`FiberCtx`] — like `pending_exit`, it is reset at every fiber schedule-in.
    cut: Option<block::Cut>,
    /// TICKET-147 (W14-12): set by a cancel funnel when a `defer` (or a nested nursery it aborted)
    /// replaced the `cancelled` sentinel with a real, non-deadlock fault. Read (and cleared) by
    /// [`Vm::classify_mn_outcome`], which then reports `CancelledFault` instead of swallowing it.
    cancel_unwind_faulted: bool,
    /// The run's registry of blocked parties — the process-wide deadlock verdict (`future.md` §2d
    /// step 0, closing `gaps.md` `W7-12r`). Shared (not copied) with every worker by
    /// [`Vm::spawn_worker`], and per-run rather than process-global for the same reason
    /// [`Vm::exec_registry`] is: the test harness runs many programs at once in one process.
    quiesce: Arc<quiesce::QuiesceState>,
    /// `chezzi test --timeout=<MS>` — the per-test wall-clock cap in ms (`0` = OFF, the default; the
    /// `chezzi run` engine never sets it). Kept only for the abort message. VM config, NOT part of
    /// [`FiberCtx`] (not swapped): armed once per invoke entry and threaded onto M:N workers.
    timeout_ms: u64,
    /// `chezzi test --timeout` — the absolute wall-clock instant this test must finish by
    /// (`now + timeout_ms`), or `None` when the cap is OFF. Observed at the loop back-edge
    /// ([`Vm::jump_checked`]); the `None` guard there short-circuits BEFORE any clock read, so a
    /// cap-off run does ZERO added `Instant::now()` calls on the hottest dispatch path. Threaded onto
    /// M:N workers as the SAME absolute instant, so a spawned task shares the parent's deadline.
    deadline: Option<std::time::Instant>,
    /// A deterministic step budget for a run that must be bounded exactly (the macro expander's
    /// sandbox), or `None` (the default: one branch per dispatched op, no atomic). It is SHARED
    /// (`Arc`), not copied, with every worker of the run ([`Vm::spawn_worker`]), so a spawned fiber
    /// or a compiled loop charges the same allowance instead of multiplying it. Charged one unit per
    /// interpreter op ([`Vm::run_until`]'s dispatch safepoint) and by op count per compiled
    /// back-edge ([`Vm::jit_back_edge`]). Exhaustion is a resource-cap hard halt ([`Vm::fuel_err`]).
    fuel: Option<Arc<AtomicU64>>,
    /// A wrapping counter throttling the SAMPLED rungs of the two CPU-side checkpoints to one in 1024,
    /// shared by both (it is a sampler, not a position — an interleaved loop and HOF simply sample more
    /// often, which is harmless):
    ///
    /// * [`Vm::jump_checked`]'s loop back-edge — the `--timeout` clock read and the W7-57 `os.exit`
    ///   flag. Ticks unconditionally there, because the exit rung needs the sample with `--timeout`
    ///   off; the clock read itself stays behind `deadline.is_some()`.
    /// * [`Vm::guarded`]'s per-element native-HOF re-entry — the `--timeout` clock read only (its exit
    ///   rung is a bare atomic load and needs no throttle). Ticks only when `deadline.is_some()`.
    ///
    /// Either way a cap-off run does ZERO added `Instant::now()` calls on either hot path.
    back_edge_tick: u16,
    /// Depth of deferred calls running on the Rust stack ([`Vm::run_one_deferred`]: the
    /// synchronous hard-halt drains, `--max-heap` / `--timeout`); the drains on the dispatch loop
    /// are [`Vm::drains`]. [`Vm::block_ctx`] reads it.
    /// A cancel is NEVER delivered while either is non-empty ([`Vm::in_defer`]): a `defer` IS the
    /// cleanup a cancelled task is being unwound to run, so its body (loops, blocking ops, HOF
    /// callbacks — every cancellation checkpoint) must run to completion. Defers also drain on the
    /// NORMAL-return and own-fault paths, where `cancelled` is still false while the scope flag is
    /// already tripped by a faulted sibling — without this the first checkpoint inside the first
    /// deferred call would eat it. See [`Vm::halt_requested`].
    deferring: usize,
    /// The running task's live drains on the dispatch loop, innermost last: one per trampoline
    /// frame (`vm/defer_drain.rs`). Per task, swapped by [`Vm::swap_ctx`]: a drain parks with its
    /// task.
    drains: Vec<Drain>,
    /// The fault a drain trampoline's `DrainStep::Next` step just returned went through the fault
    /// arm already (an unwind's or a catch's continuation): [`Vm::on_step_fault`] hands it on
    /// unchanged. Set and read inside one step.
    unwound: bool,
    /// D2b — set on an M:N **worker shell** to the scheduler of the `parallel` nursery it is draining.
    /// `Some` flips the `recv`/`send` arms onto the park/wake protocol ([`MnSched`]) instead of the
    /// legacy condvar-block; `None` on the run's top-level `Vm`, which runs no code of its own
    /// (`main` is fiber 1 on a shell, [`Vm::run_root`]), and on a bare test `Vm`.
    mn: Option<Arc<MnSched>>,
    /// D3 — reduction budget of the fiber currently swapped in: the number of ops it may still
    /// dispatch before it must yield its worker (BEAM-style preemption). Reset to [`CONTEXT_REDS`]
    /// on every schedule-in ([`Vm::run_one_fiber`]) and decremented at the `run_until` loop-top
    /// safepoint. Live per-VM scratch (like `pending_exit`/`cancelled`), NOT part of [`FiberCtx`]:
    /// it is reset per schedule, never preserved across a park. Only consulted under the M:N engine
    /// (`mn.is_some()`); when `mn` is `None` (the top-level VM, the inline outermost-`parallel`
    /// builder VM, or an eager `Executor` job's `Vm`) there is no scheduler loop driving preemption, so
    /// it goes unused.
    reds: u32,
    /// D3 — transient signal: the safepoint set this when `reds` hit 0, asking the worker loop to
    /// requeue this fiber (round-robin) instead of treating its `run_until` return as a finish.
    /// Set at the safepoint, consumed in [`Vm::run_one_fiber`]; mutually exclusive with `suspend`.
    yield_now: bool,
    /// An empty generator box ([`Parked`]) a resume left, for the next `yield` to fill
    /// ([`Vm::gen_yield`]), so a generator loop allocates no box per step. It holds no values, so
    /// any task on this worker may take it.
    gen_spare: Option<Box<Parked>>,
    /// TICKET-150 (W14-35c) — the list/map/set/struct objects whose default `print`/`str` render is
    /// currently OPEN, innermost last (CPython's `Py_ReprEnter`). An object met again while open is a
    /// back edge and renders as `[...]` / `{...}` / `Set(...)` / `...`. An in-progress STACK, not a
    /// visited set, so a shared but acyclic child (`[x, x]`) still prints in full. Every push is
    /// popped on both the `Ok` and `Err` path, and by a render's hook frame's unwind
    /// ([`Vm::drop_ret`]).
    ///
    /// Per-fiber: a render's `str` hook frame parks with its containers open (`display.rs`), so it
    /// travels in [`FiberCtx`] ([`Vm::swap_ctx`]), as [`Vm::walk_base`] does. Not in [`GenCtx`]: a
    /// `yield` runs in the generator body frame, never under a render's hook frame, so the stack
    /// at a `yield` is the one its resume found.
    repr_active: Vec<GcRef>,
    /// D5 owe #3 (Path C) — this M:N worker shell's worker id (its `locals[wid]` slot), set at the top
    /// of [`Vm::mn_worker_loop`]. Read by [`Vm::demote_recv_block`] so a demoted worker's raw
    /// replacement thread reuses the same `wid` (safe: a demoted worker never touches `locals[wid]`
    /// again — it exits after settling its current fiber). `0` on the top-level VM and any fiber
    /// with no heap of its own (`mn_worker_loop` is the only setter).
    wid: usize,
    /// D5 owe #3 (Path C) — set true the first time THIS worker thread blocks in place on a `recv`
    /// reached inside a native callback (a "thread demotion", Go's `handoffp`). Once demoted, a fresh
    /// replacement worker covers this thread's `wid`, so after its current fiber settles
    /// [`Vm::mn_worker_loop`] returns (the demoted thread exits) — keeping the net live-worker count at
    /// N. A per-WORKER-thread flag, NOT per-fiber: it is deliberately NOT reset in
    /// [`Vm::run_one_fiber`] and NOT part of [`FiberCtx`] (a demoted thread runs exactly one fiber to
    /// settle, then exits, so it never carries the flag into another fiber).
    demoted: bool,
    /// Set on a root worker's visit to an Executor's sched ([`Vm::visit_guest`]): the host root
    /// sched this shell gives its thread back to once the host has a runnable fiber.
    guest_of: Option<Arc<MnSched>>,
    /// The replacement worker this worker armed for the watcher of long C calls (`sysmon`): the
    /// watcher starts it in place of [`Vm::demote_once`] when it retakes a call's permit.
    extern_spare: Option<sysmon::Armed>,
    /// TICKET-230 — the run's main thread holds one runner permit from `Vm::run` until the root
    /// `Vm` drops.
    run_permit: Option<width::RunPermit>,
    /// M1.4 — every fiber context of this RUN, so a collection can root the parked ones (see
    /// [`RootRegistry`]). Shared (not copied) with every worker `Vm` by [`Vm::spawn_worker`], and
    /// per-run for the same reason [`Vm::exec_registry`] is.
    root_registry: RootRegistry,
    /// M1.5 — the run's stop-the-world coordinator. Shared (not copied) with every worker `Vm` by
    /// [`Vm::spawn_worker`], per run for the same reason [`Vm::exec_registry`] is.
    gc_coord: Arc<gc_coord::GcCoord>,
    /// M1.5 — this thread's GC token while it drives this `Vm` (`gc_door.rs`).
    attached: Option<gc_door::ThreadToken>,
    /// M1.8 — the ticket of the open `Vm::gc_blocking` door while its closure runs; a re-entry
    /// (`Vm::gc_reenter`) takes it for the span of a callback.
    detached: Option<gc_coord::DetachTicket>,
}

/// D3 — a fiber's reduction budget per schedule-in: how many ops it dispatches before yielding its
/// worker so a queued sibling runs (BEAM's default is 4000; tuning it is an open
/// backlog item). Large enough that the per-op decrement is negligible, small enough that a
/// CPU-bound fiber relinquishes its worker promptly.
const CONTEXT_REDS: u32 = 4000;

/// D6 — per-call `Socket::read(n)` buffer cap (16 MiB). A huge caller-supplied `n` is clamped to this
/// so it can't eagerly allocate gigabytes before any data arrives; the caller loops for larger
/// payloads (`read` returns the actual byte count). Mirrors `io::read_file`'s read limit.
const MAX_SOCKET_READ: usize = 16 * 1024 * 1024;

/// D6b — wall-clock cap on the blocking (no-fiber-to-park) `connect` wait, so a black-hole address
/// returns a clean timeout instead of waiting out the kernel's ~2-minute connect timeout. Generous
/// (the M:N engine, which parks instead of blocking, is the real target).
///
/// W7-59 — this is the op's OWN deadline, handed to [`Vm::demote_block_socket`], and it is
/// deliberately **not** clamped by the run's `--timeout`. That loop re-reads the run deadline at the
/// top of every iteration and raises it as a HARD `Err`, while its own deadline expiring yields the
/// CATCHABLE `Err("timeout")` — so clamping the two to the same instant would not shorten anything,
/// it would only make which of the two fires a race, and half of that race is a `--timeout` a
/// `recover` can swallow.
const CONNECT_BLOCK_TIMEOUT_SECS: u64 = 10;

/// The 5 ms cap of two timed sleeps: a demoted socket wait's `poll(2)` (`Vm::demote_block_socket`),
/// which no condvar can wake, and a listed idle worker's `idle_cv` wait (TICKET-205: it waits for a
/// permit ticket, not a cancel). Every other demoted wait sleeps until a wake (`block::Wake`).
const DEMOTE_POLL_BACKOFF: std::time::Duration = std::time::Duration::from_millis(5);

/// TICKET-213 — how long an Executor's runner thread waits for a next job before it leaves. It
/// decides thread reuse only, never what a program computes: a `submit` during the wait wakes the
/// runner through the sched's condvar, and one after it starts a fresh runner as before.
const EXEC_RUNNER_LINGER: std::time::Duration = std::time::Duration::from_millis(5);

mod arith;
mod block;
mod compare;
mod equality;
mod hash;
use block::{BlockMode, Blocked, WaitReg, WaitSpec};
mod call;
mod defer_drain;
use defer_drain::{DRAIN_PROTO, Drain, DrainCont};
mod core_method;
mod json_decode;
mod json_text;
mod list_hof;
use list_hof::{CmpMethod, HofKind, SortKind};
use shared_methods::BoxCall;
mod method_call;
mod ret_action;
mod walk;
use crate::lexer::strip_num_underscores_radix;
use display::StrThen;
use ret_action::{Cmp, GenThen, RetAction};
use walk::{EqThen, Scan};
mod blocking;
mod builtins;
mod channel;
mod child;
mod demote;
mod display;
mod exec;
mod field_index;
mod fileio;
mod frames;
mod globals;
mod netio;
mod nursery;
use nursery::{LevelFloor, LevelThen};
mod range;
mod sched;
mod shared_methods;
mod socket;
mod step;
mod stmt;
mod worker_loop;
mod worker_vm;
use crate::base::words::{MAX_STRUCTURAL_DEPTH, OPTION_VALUE_WORD, RESULT_VALUE_WORD};
mod sched_types;
mod stream;
use sched_types::*;
mod mnsched;
mod mnsched_park;
mod mnsched_take;
mod mnsched_verdict;
use mnsched::*;
mod sched_core;
use sched_core::*;
mod host;
pub(crate) use host::*;
mod entry;
pub use entry::*;

pub use stream::{flush_stream, out_dead_reason, stream_error};

#[cfg(test)]
mod gc_tests;
#[cfg(test)]
mod golden_tests;
#[cfg(test)]
mod tests;
