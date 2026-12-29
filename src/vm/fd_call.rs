//! VM: a call of a native on an open fd (`std._fd`, `Kind::Fd`): it runs detached from the GC, waits
//! as its fd does, and parks when it answers `NativeRet::Park` ([`Vm::park_on_fd`], and the limit of
//! such a wait). `super::*` is the parent module.

use super::call::STEP_PROTO;
use super::host::{ArgCopy, DoorHost, VmHost};
use super::*;
use crate::native::{NativeFn, NativeRet};

impl Vm {
    /// Call the [`crate::native::Kind::Fd`] native `func`, whose callable value is `callee`.
    pub(super) fn call_fd_native(
        &mut self,
        callee: Value,
        func: NativeFn,
        args: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        self.sched_seed_point();
        // The latch says that this call parked and runs again; then its own limit is judged first.
        let refused = std::mem::take(&mut self.poll_refused);
        let r = match self.poll_limit.is_some() {
            true if refused != 0 => {
                let e = std::io::Error::from_raw_os_error(refused);
                Ok(self.sock_err(e.to_string()))
            }
            true => match self.poll_timeout_check(span) {
                Ok(true) => Ok(self.sock_err("timeout")),
                Ok(false) => self.run_fd_native(callee, func, args, span),
                Err(e) => Err(e),
            },
            false => self.run_fd_native(callee, func, args, span),
        };
        self.drop_poll_latch();
        r
    }

    fn run_fd_native(
        &mut self,
        callee: Value,
        func: NativeFn,
        args: Vec<Value>,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let writes_before = self.stdout_writes;
        // A console `Fd` never waits (its write is a push to the sink), so it runs attached.
        if self.is_console_fd(&args) {
            let raw = func(&mut VmHost { vm: self, args });
            return self.native_result(raw, writes_before, span);
        }
        // The door body reads copies of the args, so only a call that may park needs a pin: it runs
        // again on the values themselves, and a part of a big write is in no slot of the caller.
        let copies = self.copy_args(&args);
        let again = self.is_pollable_fd(&args).then(|| copies.clone());
        let pins: Vec<GcRef> = match again {
            Some(_) => std::iter::once(&callee)
                .chain(&args)
                .filter_map(|v| v.child_gcref())
                .collect(),
            None => Vec::new(),
        };
        let row = WaitSpec::of_fd(self.fd_waits(&copies));
        // What an fd op did is never dropped for a halt: the next checkpoint delivers it.
        let raw = self.wait_once(row, "a FIFO or pipe syscall", span, &pins, |door| {
            func(&mut DoorHost::of_native(door, copies))
        })?;
        match (raw, again) {
            (Ok(NativeRet::Park { interest, limit_ms }), Some(copies)) => {
                let wait = (interest, limit_ms);
                self.park_fd_native(callee, func, args, copies, wait, span)
            }
            (raw, _) => self.native_result(raw, writes_before, span),
        }
    }

    /// The fd of the first arg is not ready for `interest`: park until it is, then the call runs
    /// again. Under a host frame it waits in place.
    fn park_fd_native(
        &mut self,
        callee: Value,
        func: NativeFn,
        args: Vec<Value>,
        copies: Vec<ArgCopy>,
        (interest, limit_ms): (Interest, Option<i64>),
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let (poll_once, deadline) = self.latch_timeout(limit_ms);
        if poll_once {
            return Ok(self.sock_err("timeout"));
        }
        let core = copies[0]
            .clone()
            .fd(0)
            .map_err(|e| self.err(e.message, span))?;
        let poll = core.poll.as_ref().expect("a pollable fd");
        let target = PollPark {
            key: poll.key,
            fd: poll.fd,
            interest,
            closed: Arc::clone(&core.closed),
            deadline,
        };
        if let Some(v) = self.park_on_fd(target, span, |vm| vm.rerun_call(callee, &args, span))? {
            return Ok(v); // parked (sentinel; `poll_park` gates the result-push)
        }
        self.demote_block_socket(poll.fd, interest, deadline, span, move |vm| {
            let copies = copies.clone();
            let writes_before = vm.stdout_writes;
            let raw = vm.wait_door(&[], |door| func(&mut DoorHost::of_native(door, copies)));
            match raw {
                Ok(NativeRet::Park { .. }) => SockPoll::WouldBlock,
                raw => SockPoll::Ready(vm.native_result(raw, writes_before, span)),
            }
        })
    }

    /// Call `callee` on `args` again on resume. The op that made the call may be any (`Op::Call`, a
    /// module member through `CallMethod`, a loop's step), so the call moves to a step frame, whose
    /// return pushes the result where the op's own would be.
    fn rerun_call(&mut self, callee: Value, args: &[Value], span: Span) {
        if self.frames.last().is_some_and(|f| f.proto == STEP_PROTO) {
            self.push(callee);
            self.stack.extend_from_slice(args);
            self.rewind_op();
        } else {
            self.push_call_step(callee, args, RetAction::Push, span);
        }
    }

    /// Is the first argument a console `Fd` (`std._fd.console`)?
    fn is_console_fd(&self, args: &[Value]) -> bool {
        self.fd_arg(args).is_some_and(|core| core.is_console())
    }

    fn is_pollable_fd(&self, args: &[Value]) -> bool {
        self.fd_arg(args).is_some_and(|core| core.poll.is_some())
    }

    fn fd_arg(&self, args: &[Value]) -> Option<&crate::native::fd::FdCore> {
        if let Obj::Fd(core) = self.heap.get(args.first()?.as_obj()?) {
            return Some(core);
        }
        None
    }

    /// Can the native called with `args` wait without end? Its `Fd` knows; an open has a path instead,
    /// whose stat runs through the door too.
    fn fd_waits(&mut self, args: &[ArgCopy]) -> bool {
        let Some(first) = args.first() else {
            return false;
        };
        if let Ok(fd) = first.clone().fd(0) {
            return fd.waits;
        }
        first.clone().bytes(0).is_ok_and(|path| {
            let path = crate::native::fs::bytes_path(&path);
            self.wait_door(&[], |_| crate::native::fd::path_waits(&path))
        })
    }

    /// D6 — build the `Result::Err(msg)` of a socket op.
    pub(super) fn sock_err(&mut self, msg: impl Into<String>) -> Value {
        let ev = self.alloc_str(msg.into());
        self.alloc_enum("Result", "Err", &[ev])
    }

    /// N2 — drop the fiber's `poll_limit` latch once a socket op is over, UNLESS it parked
    /// (`poll_park` set ⇒ the very same call resumes and still owns it): a leaked one would be the
    /// limit of the NEXT op on this fiber.
    pub(super) fn drop_poll_latch(&mut self) {
        if self.poll_park.is_none() {
            self.poll_limit = None;
        }
    }

    /// The limit of the op in flight as `(polls once, deadline)`: `ms` counted from when the call
    /// STARTED. A park's ip-rewind re-runs the op, and the re-run keeps the first answer, so a
    /// re-park does not re-arm the budget and a `set_timeout` from another task does not touch a
    /// call that already waits.
    pub(super) fn latch_timeout(&mut self, ms: Option<i64>) -> (bool, Option<std::time::Instant>) {
        match self.poll_limit.get_or_insert(ms.map(SockTimeout::after)) {
            None => (false, None),
            Some(t) if t.poll_once => (true, None),
            Some(t) => (false, Some(t.deadline)),
        }
    }

    /// W7-18 — the resume half of the socket-park deadline story, shared by every op that can be
    /// re-injected by the netpoller. Returns `true` when THIS op's own D6c `timeout_ms` is what
    /// fired, i.e. when the caller should surface its catchable `Err("timeout")` exactly as before.
    ///
    /// The two wake causes are told apart by the CLOCK, not by a second marker: `park_on_fd` clamped
    /// the park to `min(op deadline, run deadline)`, both are absolute `Instant`s, and `self.deadline`
    /// is `Some` only under `chezzi test --timeout` — so `now >= self.deadline` at resume is true iff
    /// the RUN deadline is what expired. A run-deadline expiry must be a hard, `recover`-proof halt;
    /// an op-timeout expiry must stay an ordinary catchable value.
    ///
    /// Two orderings here are load-bearing and both were got wrong in the obvious version:
    ///
    /// 1. **Consume `poll_timed_out` FIRST, unconditionally.** Halting with `?` while the flag is still
    ///    set leaves it for the unwind: the first socket op inside any `defer` then consumes it and
    ///    reports a fabricated `Err("timeout")` for an op that was never given a `timeout_ms`, so the
    ///    cleanup silently does nothing. That is the "stopped promptly ≠ cleaned up" failure W7-16 was
    ///    caught on, and no existing fence sees it (their `defer`s only `print`).
    /// 2. **Inside a `defer`, a run-deadline wake is NOT this op's timeout** — hence `Ok(false)`, which
    ///    retries the syscall so a cleanup write that can complete immediately still does (W7-17's
    ///    `in_defer()` suppression, same term `halt_requested` uses). If the retry would block,
    ///    `park_on_fd`'s ungated check halts it there — which is what makes that check load-bearing.
    ///
    /// Accepted degeneracy: with an op deadline SHORTER than the run deadline by less than the
    /// poller-inject-to-schedule latency, the op's honest timeout fires but the fiber is not scheduled
    /// until the run deadline has also passed, converting a catchable `Err("timeout")` into a hard
    /// halt. That window is scheduling latency — normally sub-millisecond, but it widens with worker
    /// contention (`--threads=1` plus a CPU-bound sibling makes it reachable), so it is bounded by
    /// load rather than by a constant. Accepted, not fenced, because it is correct by consequence: a
    /// fiber that resumes past the run deadline hard-halts at its very next checkpoint regardless, so
    /// the only thing lost is which of two aborts is reported, and a test that pinned it would pass
    /// either way.
    pub(super) fn poll_timeout_check(&mut self, span: Span) -> Result<bool, RuntimeError> {
        let fired = std::mem::take(&mut self.poll_timed_out);
        match self.deadline_halt(span) {
            // The run's deadline this fiber parked under can have moved on since
            // ([`Vm::live_deadline`]): that wake is no timeout, and the op goes on.
            Ok(()) => Ok(fired
                && matches!(self.poll_limit, Some(Some(t))
                    if t.poll_once || std::time::Instant::now() >= t.deadline)),
            Err(e) if !self.in_defer() => Err(e),
            Err(_) => Ok(false),
        }
    }

    /// D6 — the would-wait decision shared by every would-block socket op. Returns `Ok(Some(v))`
    /// when the op settles here: `v` is the parked sentinel (the fiber was parked on the
    /// netpoller). Returns `Ok(None)` when the caller must block in place: under a host frame (the
    /// `Demote` cell of the `Socket` row of `block::mode`) it falls through to
    /// [`Vm::demote_block_socket`] and BLOCKS there, bounded only by the op's `timeout_ms`,
    /// the run's `--timeout`, or a cancel — and on top-level `main` under `chezzi run` **only the first
    /// of those three exists**: `--timeout` is a `chezzi test` flag (`chezzi run` rejects it as an
    /// unknown flag) and `main` has no scope cancel to trip, so an untimed op there blocks until SIGINT
    /// (see [`Vm::demote_block_socket`]'s doc).
    /// `Err` only for a halt: the run's `--timeout` deadline or a cancel. Any number of fibers may park
    /// on one fd ([`poller::register`]). On the park path `put_back` makes the call run again
    /// on resume ([`Vm::rerun_call`]), and the `poll_park` sentinel is set for the worker loop.
    ///
    /// D6c — `target.deadline` (the optional `timeout_ms`) is honored on this snapshot-park path (the
    /// netpoller wakes the fiber on readiness OR at the deadline) AND, since the deadline was threaded
    /// into [`Vm::demote_block_socket`], on the in-callback demote path too (`native_reentry > 0`, where
    /// this returns `Ok(false)` — the demote loop caps its kernel wait by the remaining budget and
    /// expires with the same timeout `Err`). Every socket op latches its deadline on the fiber the same
    /// way (`Vm::poll_limit`, N2), so a re-park does not re-arm the budget.
    ///
    /// W7-18 — the park also observes the RUN's `--timeout` deadline, in two halves that are one fix:
    /// the halt below (a fiber must not park PAST a deadline that has already passed) and the clamp
    /// further down (a park already under way wakes at the sooner of the two deadlines). There is
    /// deliberately no [`deadline_gap_wake`] analogue here, and that is worth stating because W7-17
    /// needed one three functions away: there `timer::submit_at` armed a *job* before `MnSched::park`
    /// had filled the fiber's bucket, so an early fire found an empty bucket and was LOST. Here the
    /// deadline is not a job but a FIELD IN THE REGISTRY ROW, and [`poller::register`] inserts the row
    /// and the fiber together under the registry lock — the wake is re-derived by re-reading the
    /// registry (`next_timeout` / `fire_due_socket_timeouts`), so no fire can precede the park. An
    /// already-expired row just makes `next_timeout` return `ZERO`, and `register`'s `notify()` covers
    /// the insert-after-`next_timeout`-was-read window.
    pub(super) fn park_on_fd(
        &mut self,
        target: PollPark,
        span: Span,
        put_back: impl FnOnce(&mut Vm),
    ) -> Result<Option<Value>, RuntimeError> {
        // W7-18 — `--timeout` ABOVE the cancellation checkpoint, mirroring W7-17's ordering in
        // `chan_recv_step`: the deadline outranks a cancel, so a fiber reaching here after the run
        // deadline reports the honest hard halt rather than `cancelled`. UNGATED by `in_defer()`
        // (unlike `poll_timeout_check`'s entry check): everything above a park settles without
        // blocking, and a `defer` that would PARK past the deadline is a hang, not cleanup.
        self.deadline_halt(span)?;
        let mode = self.block_mode(WaitSpec::Socket);
        // CANCELLATION CHECKPOINT — a socket op that would wait is a cancel-delivery point
        // (the single choke point for `accept`/`read`/`write`): the check sits OUTSIDE the
        // `mn.is_some()` gate, because top-level `main` (and any other non-worker-shell context) runs
        // the op as a BLOCKING syscall below and would otherwise have no cancel-delivery point at a
        // socket at all. On M:N a cancelled fiber must also not RE-park: `poller::drain_where`
        // re-injects a poller-parked fiber on cancel and the rewound op re-runs here — without this
        // check it would would-block and re-park forever (the every-instruction check that used to
        // kill it at the dispatch loop top is gone; see `run_until`), wedging the nursery.
        self.wait_halt(span)?;
        if mode == BlockMode::Park {
            put_back(self);
            // W7-18 — wake at the SOONER of the op's own D6c budget and the run's `--timeout`
            // deadline, so a park with no `timeout_ms` at all (`deadline: None` — the shape that
            // HUNG: a nursery `l.accept()` nobody connects to) is still reached by the wall clock.
            // `poll_timeout_check` then tells the two causes apart at resume by re-reading the clock,
            // which is why no second marker beside `poll_timed_out` is needed.
            //
            // Clamp `target.deadline` ONLY — never `self.poll_deadline` (the per-op budget latch, N2,
            // which survives an ip-rewind re-park): `demote_block_socket` reads that latch as the op's
            // own budget and expiring it yields a CATCHABLE `Err("timeout")`, so folding the run
            // deadline into it would report a hard `--timeout` abort as an ordinary socket timeout.
            let target = PollPark {
                deadline: match (target.deadline, self.live_deadline()) {
                    (Some(op), Some(run)) => Some(op.min(run)),
                    (op, run) => op.or(run),
                },
                ..target
            };
            self.poll_park = Some(target);
            Ok(Some(Value::nil())) // parked sentinel; `poll_park` gates the result-push at `do_call`
        } else {
            Ok(None)
        }
    }
}
