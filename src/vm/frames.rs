//! VM: frames and traces, `run_until`, step faults, GC roots, jumps, halts and cancellation,
//! nurseries.
//! Split out of `src/vm/exec.rs`. `super::*` is the parent module.

use super::block::{self, Cut, Halt, OwnedScope, WakeSet};
use super::*;

/// [`Vm::halt_latch`]: this party's halt state before a wait, restored by
/// [`Vm::settled_over_halt`] when the op settled over the halt.
pub(super) struct HaltLatch {
    cut: Option<Cut>,
    fault_trace: Option<Vec<TraceFrame>>,
    fault_trace_mark: TraceMark,
    pending_exit: Option<i32>,
}

/// TICKET-287 — a fault this fiber parks with: an unwind parked at a fiber-owned nursery whose
/// cancelled family is not done (route (a) of w23 E1), or a catch or an escape parked at its
/// nursery. The fiber's OS thread returns to its runner instead of running other fibers on the
/// faulting fiber's stack; `MnSched::park_join` requeues the fiber when the family is done, and
/// [`Vm::resume_fault_unwind`] runs the rest. A fault has no op to rewind, so the fault itself is
/// what the fiber carries (`Fiber::fault_park`).
pub(super) enum FaultPark {
    /// In a frame unwind ([`Unwind`]), before the abort and the `defer`s of the frame it stopped at.
    Unwind(Unwind),
    /// At the catching `recover`'s level leave ([`Vm::reclaim_caught`]), after the body `defer`s
    /// of the level it stopped at and before its abort.
    Catch(Caught),
    /// A `return` or `?` escape that parked with a body `defer` fault in hand. Nothing resumes
    /// here: the rewound op re-runs and takes the fault back ([`Vm::take_escape_park`]).
    Escape(RuntimeError),
}

/// A catch's view of [`Vm::fault_trace`]: the trace (and its mark) of an outer fault that is still
/// unwinding, written before the catching `recover` was entered; `None` when there is none.
pub(super) type OuterTrace = Option<(Vec<TraceFrame>, TraceMark)>;

/// TICKET-299: a `recover` that caught a fault, between the frame unwind and the bound `Err`
/// ([`Vm::reclaim_caught`]); held by a parked fiber ([`FaultPark::Catch`]) or by the drain of the
/// recover block's `defer`s ([`DrainCont::Catch`]).
pub(super) struct Caught {
    /// The trace of an outer fault still unwinding, set aside while the recover block's `defer`s
    /// run ([`Vm::set_aside_caught_trace`]).
    outer: OuterTrace,
    base_level: usize,
    nursery_len: usize,
    /// The boundary frame's `defer` count at the `recover`: the recover block's own sit above it.
    defer_len: usize,
    markers_len: usize,
    rte: RuntimeError,
}

/// THE state of a frame unwind that runs `defer`s ([`Vm::unwind_on`]): where it resumes, held by
/// a parked fiber ([`FaultPark::Unwind`]) or by the drain of the frame it is at
/// ([`DrainCont::Unwind`]).
pub(super) struct Unwind {
    /// The unwind drops frames down to this count.
    target: usize,
    /// The fault that started it.
    rte: RuntimeError,
    /// The latest `defer` fault of the frames unwound so far (a lower frame's supersedes).
    defer_err: Option<RuntimeError>,
    /// The first child fault of a nursery the unwound frames aborted.
    escaped_err: Option<RuntimeError>,
    then: UnwindThen,
}

/// What an [`Unwind`] ends with.
pub(super) enum UnwindThen {
    /// [`Vm::on_step_fault`]'s fault unwind: rank, then catch at a `recover` of the loop entered
    /// at `base_level` or propagate.
    Fault {
        base_level: usize,
        std_site: Option<(Span, Span)>,
    },
    /// [`Vm::fault_in`]'s unwind of a failed `assert`'s operand `str` hook frame (the last frame
    /// it drops), uncaught inside the hook: the assert faults at `span` with no operand text
    /// ([`Vm::assert_hook_fault`]), as a fault of the loop entered at `base_level`.
    AssertHook { base_level: usize, span: Span },
    /// The cancel funnel of a fiber's outermost loop ([`Vm::cancel_unwind`]).
    Cancel,
    /// A hard halt (`--timeout`, `--max-heap`), or a cancel below a fiber's outermost loop
    /// ([`Vm::unwind_halt`]): past every `recover`, with the halt's marker kept on what emerges.
    /// Every `defer` of the unwound frames runs, on frames, so a wait in one parks the task and
    /// counts it asleep (plan 2026-11-18, owner; Go runs defers on the goroutine). Only a cut party
    /// (`report`: a cancel) leaves and aborts each level; it waits for them
    /// inline.
    Bypass { report: bool },
}

impl Unwind {
    /// Is a `--max-heap` abort the unwind's cause? A deadlock verdict that ends the task in one of
    /// its `defer`s keeps the marker, as [`Vm::unwind_result`] ranks a hard halt's cleanup fault.
    pub(super) fn over_memory(&self) -> bool {
        self.rte.is_over_memory
    }
}

impl Vm {
    /// Push a frame for `proto` and run the dispatch loop until it returns; yield its result.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_proto(
        &mut self,
        proto: ProtoId,
        home: GcRef,
        closure: Option<GcRef>,
        args: Vec<Value>,
        counted: bool,
        is_toplevel: bool,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let base_level = self.frames.len();
        self.push_frame(proto, home, closure, args, counted, is_toplevel, span)?;
        self.run_until(base_level)?;
        // B1/D3: the call paused mid-flight — a blocking `recv` parked it, or it exhausted its D3
        // reduction budget and is yielding its worker. The frames stay live (they replay on resume);
        // propagate the signal up without popping a result — the caller gates on `paused()` before
        // using the (sentinel) return value.
        if self.paused() {
            return Ok(Value::nil());
        }
        Ok(self.stack.pop().unwrap_or(Value::nil()))
    }

    /// Re-run the current op when this task resumes. Every running task has a frame:
    /// `Vm::task_entry` gives a task whose head pushes none an entry thunk, and `start_task`
    /// refuses any other (TICKET-235).
    #[inline]
    pub(super) fn rewind_op(&mut self) {
        self.frames
            .last_mut()
            .expect("a running task has a frame")
            .ip -= 1;
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_frame(
        &mut self,
        proto: ProtoId,
        home: GcRef,
        closure: Option<GcRef>,
        args: Vec<Value>,
        counted: bool,
        is_toplevel: bool,
        span: Span,
    ) -> Result<(), RuntimeError> {
        self.frame_depth_guard(counted, span)?;
        let base = self.stack.len();
        for a in args {
            self.stack.push(a);
        }
        self.finish_frame(
            proto,
            home,
            closure,
            base,
            counted,
            is_toplevel,
            span,
            RetAction::Push,
        );
        Ok(())
    }

    /// P1 — push a frame whose `argc` parameters are *already* contiguous on the operand stack at
    /// `[base..base + argc]` (the bytecode `Op::Call` fast path leaves them there to avoid the
    /// per-call `Vec<Value>` round-trip). Identical to [`Vm::push_frame`] minus the arg copy; never a
    /// top-level frame. The depth guard runs after the args are positioned — on overflow the args
    /// stay on the stack, but a `recover` handler truncates to its saved `stack_len` and an uncaught
    /// overflow aborts, so the leftover slots are unobservable (same end state as the `Vec` path).
    pub(super) fn push_frame_in_place(
        &mut self,
        proto: ProtoId,
        home: GcRef,
        closure: Option<GcRef>,
        base: usize,
        span: Span,
    ) -> Result<(), RuntimeError> {
        self.frame_depth_guard(true, span)?;
        self.finish_frame(
            proto,
            home,
            closure,
            base,
            true,
            false,
            span,
            RetAction::Push,
        );
        Ok(())
    }

    /// Bump + bound-check the call-depth counter (the infinite-recursion guard). Shared by the
    /// `Vec` and in-place frame-entry paths so both raise the identical overflow error.
    pub(super) fn frame_depth_guard(
        &mut self,
        counted: bool,
        span: Span,
    ) -> Result<(), RuntimeError> {
        if counted {
            if self.quiesce.run_halt_hint() {
                self.call_halt(span)?;
            }
            self.call_depth += 1;
            if self.call_depth > MAX_CALL_DEPTH {
                self.call_depth -= 1;
                return Err(self.err(
                    format!("maximum call depth ({MAX_CALL_DEPTH}) exceeded (infinite recursion?)"),
                    span,
                ));
            }
        }
        Ok(())
    }

    /// TICKET-224 — the run-wide halt at a function entry. A loop-free recursion emits no back-edge
    /// and no wait, so an `os.exit`, a job's `--max-heap` abort or a latched deadlock verdict
    /// waited for the whole recursion (`fib(36)` printed 8.5 s after a 100 ms exit). Only the
    /// run-wide halt lands here, through [`Vm::exit_halt`] (DEC-208: one predicate, one funnel). A
    /// cancel and a nursery child's fault do not: cancellation stays at waits and loop back-edges
    /// (owner decision 2026-10-07, DEC-194), as Go's `context` and Python's `TaskGroup`.
    /// Cold and out of line: every call runs `frame_depth_guard`, and a run with no pending halt
    /// pays only the `run_halt_hint` load there.
    #[cold]
    #[inline(never)]
    fn call_halt(&mut self, span: Span) -> Result<(), RuntimeError> {
        match self.exit_halt(span) {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    /// Reserve the non-parameter local slots above `[base..]` and push the `CallFrame`. Assumes the
    /// `argc` parameters are already on the stack starting at `base`. Shared frame-install tail.
    /// `ret` is what the frame's return does with its value ([`RetAction`]).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_frame(
        &mut self,
        proto: ProtoId,
        home: GcRef,
        closure: Option<GcRef>,
        base: usize,
        counted: bool,
        is_toplevel: bool,
        span: Span,
        ret: RetAction,
    ) {
        let n_slots = self.program.protos[proto].n_slots;
        // How many arguments actually arrived, BEFORE the nil-reservation below makes that
        // unknowable. A short count means the caller omitted trailing defaulted parameters and the
        // callee's own prologue must fill them (`Op::JumpIfProvided`).
        let argc = self.stack.len() - base;
        // Reserve the remaining (non-parameter) local slots.
        while self.stack.len() < base + n_slots {
            self.stack.push(Value::nil());
        }
        self.frames.push(CallFrame {
            proto,
            ip: 0,
            base,
            callee_below: false,
            yield_parked: false,
            jit_resume: NO_RESUME,
            home,
            closure,
            counted,
            is_toplevel,
            deferred: Vec::new(),
            defer_markers: Vec::new(),
            nursery_len: self.eager_scheds.len(),
            call_span: span,
            argc,
            ret,
        });
        self.cur_base = base;
    }

    /// Build a stack trace from the live frames (innermost first), skipping module-toplevel frames.
    /// Valid only while the frames are intact — i.e. on the uncaught-error path, before unwinding.
    pub(super) fn capture_trace(&self) -> Vec<TraceFrame> {
        self.trace_of(&self.raw_frames())
    }

    /// The live frames as [`raw_frames`] lists them: what [`Vm::capture_trace`] names.
    pub(super) fn raw_frames(&self) -> Vec<(ProtoId, Span)> {
        raw_frames(&self.frames)
    }

    /// Name the frames `raw` (a proto and the call site that entered it, innermost first): a live
    /// trace, or a parked fiber's frames ([`TaskOutcome::Deadlocked`]).
    pub(super) fn trace_of(&self, raw: &[(ProtoId, Span)]) -> Vec<TraceFrame> {
        raw.iter()
            .map(|&(proto, span)| TraceFrame {
                // Rendered, not raw: a W7-51 default-argument provider's internal name is
                // deliberately unspellable (`$def$2$f.x$`) and would be unreadable in a trace.
                function: crate::base::provider_name::display_fn_name(
                    &self.program.protos[proto].name,
                )
                .into_owned(),
                span,
            })
            .collect()
    }

    /// TICKET-148 — where a NATIVE fault raised inside std should point: the call site in user code
    /// that entered the innermost run of std frames (Rust's `#[track_caller]`). `None` when the
    /// innermost frame is user code or no frame's caller is a user file: decline, never guess.
    pub(super) fn std_entry_call_site(&self) -> Option<Span> {
        for f in self.frames.iter().rev().filter(|f| !is_trampoline(f.proto)) {
            let own = self.program.protos[f.proto]
                .lines
                .iter()
                .find(|s| s.file != 0);
            if !own.is_some_and(|s| self.program.file_is_std(s.source_file())) {
                return None;
            }
            if f.call_span.file != 0 && !self.program.file_is_std(f.call_span.source_file()) {
                return Some(f.call_span);
            }
        }
        None
    }

    // ----- the dispatch loop -----

    pub(super) fn run_until(&mut self, base_level: usize) -> Result<(), RuntimeError> {
        // M19 — hoist the per-entry `Arc::clone(&self.program)`: borrow the program by raw
        // pointer instead of bumping the refcount. `self.program` is an immutable
        // `Arc<Program>` set once in `Vm::new` and NEVER reassigned (M:N workers each build
        // their own `Vm`; `swap_ctx` swaps heap/frames/stack, not `program`), so the pointee
        // outlives this loop and the borrow is disjoint from
        // the `&mut self` fields `step` mutates (`step` only reads program data). Post-flatten
        // this entry is hit per top-level run + per native re-entry (HOF callbacks, operator
        // overloads, deferred calls) + per fiber resume — so the saved atomic shows on
        // callback-heavy code (see `benches/chz/hof.chz`).
        let program: *const Program = Arc::as_ptr(&self.program);
        while self.frames.len() > base_level {
            // Collect at instruction boundaries only: here every live value is reachable from the
            // VM roots (operand stack, frame slots, frame homes/closures, module namespaces) —
            // there are no mid-opcode temporaries off the stack to miss.
            if self.gc_stress || self.heap.should_collect() {
                self.gc_collect();
                // `chezzi test --max-heap` — if this test's live heap tripped the cap during the
                // sweep just run, hard-abort it. Modeled on the `Cut::Cancelled` funnel below: unwind
                // with `report = false` so `recover` CANNOT catch it. The check is RE-OBSERVED like a
                // cancel checkpoint — no latch — so a `defer` that itself allocates runaway during the
                // abort's cleanup unwind is bounded too (its own nested `run_until` re-trips here and
                // aborts it at its first GC boundary). `should_collect()` resets after each collect, so
                // a non-allocating defer never re-checks and runs to completion; only an allocating one
                // re-trips. Zero cost when the cap is off (`over_cap()` is false forever when
                // `mem_cap == 0`, and this only runs after an actual — infrequent — collect).
                if let Some(over_rte) = self.over_cap_abort(Span::default()) {
                    // FORCE the `is_over_memory` marker onto whatever error emerges (a `defer` may
                    // fault mid-unwind and replace it), so the marker travels WITH the error through
                    // every enclosing `run_until` (native re-entry) and the worker→parent fault
                    // boundary — that is what keeps the abort un-catchable by `recover` (the Err
                    // funnel below bypasses `recover` whenever the marker is set) and correctly
                    // bucketed `OverMemory`.
                    // Inside a drain this loop owns, the abort ends the running `defer` body
                    // and is that drain's fault, as a fault there is ([`Vm::on_step_fault`]);
                    // between two of its `defer`s it waits for the next collection.
                    match self.owned_drain(base_level) {
                        None => {
                            // `Ok`: the unwind runs on as a drain of this loop.
                            self.unwind_halt(base_level, false, over_rte)?;
                            continue;
                        }
                        Some(t) if self.frames.len() > t + 1 => {
                            if let Err(e) = self.unwind_halt(t + 1, false, over_rte) {
                                self.drain_fault(e);
                            }
                        }
                        Some(_) => {}
                    }
                }
            }
            // M1.5 — the safepoint: one Relaxed load unless another thread asked for a stop.
            self.gc_poll();
            // CANCELLATION POINTS (the every-instruction cancel check that used to sit here is GONE).
            // A cancel is observed only at CHECKPOINTS: loop back-edges (`jump_checked`, below) and
            // blocking/park ops (`chan_recv_step` / `op_wait_poll` / the blocking-native offload).
            // Consequence, intended (Trio-style structured concurrency): a STARTED task always runs
            // its straight-line prologue, so a `defer` it registers is ALWAYS registered before
            // anything can kill it — "does my cleanup run?" no longer depends on scheduler timing.
            // The cancel still unwinds like an uncaught fault that bypasses `recover` — see the
            // post-step funnel below (`Cut::Cancelled` ⇒ [`Vm::on_step_fault`]).
            //
            // D3: reduction-counting preemption — gated on `self.mn` (an M:N worker shell running fibers
            // off the shared queue). Decrement the budget per dispatched op; at
            // exhaustion yield this worker so a queued sibling runs (round-robin fairness). A yielded
            // cancelled fiber observes the cancel at its next checkpoint. The
            // `native_reentry == 0` guard mirrors `recv`-park: a yield inside a native callback can't
            // save the caller's Rust-stack state, so the fiber cannot be swapped off. Instead the
            // THREAD hands its width permit to a sibling turn in place (TICKET-141,
            // `slice_end_in_place`). Outside a callback this reuses the suspend/rewind contract —
            // frames stay intact, resume re-enters `run_until(0)` — but carries no channel handle (a
            // voluntary park).
            if self.mn.is_some() {
                if self.reds == 0 {
                    debug_assert!(
                        width::holds(),
                        "TICKET-230: a Chezzi slice ran without a runner permit"
                    );
                    // A task that holds a box guard (its closure is a frame) is preempted like any
                    // other: a fiber that waits for its guard parks (Go preempts a goroutine that
                    // holds a `sync.Mutex`).
                    if self.block_ctx().parks() {
                        self.yield_now = true;
                        return Ok(());
                    } else {
                        self.slice_end_in_place();
                    }
                } else {
                    self.reds -= 1;
                }
            }
            let fi = self.frames.len() - 1;
            let pid = self.frames[fi].proto;
            let ip = self.frames[fi].ip;
            // DEC-301 Task 4/6 — enter compiled code at a proto prologue, or at the loop header a
            // reduction yield parked this frame at. A deopt leaves `ip` on the exact instruction
            // the interpreter must run (its operand stack is already restored), so execution falls
            // through to the dispatch below with the refreshed `ip`.
            #[cfg(feature = "jit")]
            let ip = if self.jit_enabled && (ip == 0 || self.frames[fi].jit_resume == ip) {
                self.frames[fi].jit_resume = NO_RESUME;
                if self.try_run_jit(pid, base_level, ip)? {
                    // A fault delivered in there can park this fiber (it joins a cancelled child
                    // whose `defer` still runs), as one from an interpreted op can.
                    if self.paused() {
                        return Ok(());
                    }
                    continue;
                }
                self.frames[fi].ip
            } else {
                ip
            };
            self.frames[fi].ip = ip + 1;
            // Borrow the instruction (no per-step clone — the hot path must not allocate).
            // SAFETY: `program` points into `self.program`'s immutable, never-reassigned
            // `Arc<Program>` (see the loop-entry note); the pointee outlives the loop and `op`
            // borrows program data disjoint from the `&mut self` fields `step` touches.
            // The ids past `Program::protos` are the VM's trampolines' ([`is_trampoline`]).
            let proto_ref = match unsafe { &*program }.protos.get(pid) {
                Some(p) => p,
                None if pid == DRAIN_PROTO => defer_drain::drain_proto(),
                None => call::step_proto(),
            };
            let op = &proto_ref.code[ip];
            let span = proto_ref.lines[ip];
            // The deterministic step budget (the macro sandbox's fuel), when an embedder armed
            // one: one unit per dispatched op, shared by every worker of this run. It is a
            // resource cap like `--timeout`, so a spent budget is handed to the same fault funnel
            // (hard halts bypass `recover` there); unarmed runs pay one inline branch.
            if !self.charge_fuel(1) {
                let rte = self.fuel_err(span);
                self.on_step_fault(base_level, rte)?;
            }
            // M19 Phase 7 — inline the hottest opcodes here so they skip the per-op `self.step(op, span)`
            // call + its big match jump-table; the long tail delegates to `step`. The inlined arms call
            // the SAME helpers as `step` (or copy its 1–3-line body verbatim), so there is one source of
            // truth per op — keep these in lock-step with `step` if either is edited. `fi` is the current
            // frame index (valid for the `Jump` ip write: jumps never change the frame; `Call`/`Return`
            // re-read frames in their helpers).
            let step_result = match op {
                Op::GetLocal(slot) => {
                    let v = self.stack[self.cur_base + slot];
                    self.stack.push(v);
                    Ok(())
                }
                Op::SetLocal(slot) => {
                    let v = self.pop();
                    self.stack[self.cur_base + slot] = v;
                    Ok(())
                }
                Op::BinLocalLocal { a, b, kind } => self.op_bin_local_local(*a, *b, *kind, span),
                Op::BinLocalConst { slot, val, kind } => {
                    self.op_bin_local_const(*slot, *val, *kind, span)
                }
                Op::IncLocal { slot, delta } => self.op_inc_local(*slot, *delta, span),
                // A cancellation CHECKPOINT: a backward `Op::Jump` is a loop back-edge (see
                // `jump_checked`) — keep in lock-step with `step`'s arm.
                Op::Jump(t) => self.jump_checked(*t, span),
                Op::JumpIfFalse(t) => {
                    if self.pop().as_bool() == Some(false) {
                        self.frames[fi].ip = *t;
                    }
                    Ok(())
                }
                Op::Call(argc) => self.do_call(*argc, span),
                Op::CallProto { proto, argc } => self.do_call_proto(*proto, *argc, span),
                Op::Return => self.do_return(false),
                // The defer-drain trampoline's steps: two per `defer` record.
                Op::Drain(step) => self.defer_drain_step(*step),
                // M19 Tier-2 — inline the index ops (hot in the `map` bench) so they skip the `step`
                // call + big-match jump; the helpers carry the Int-key fast path. One source of truth.
                Op::IterNext { slot, exit, next } => self.iter_next(*slot, *exit, *next, span),
                Op::GetIndex => self.get_index(true, span),
                Op::SetIndex => self.set_index(true, span),
                // M19 Tier-2 — adaptive opcode quickening (PEP 659). These are the UN-FUSED generic
                // binop arms: `Add..GtEq` here are reached only by stack-operand binops (the
                // `local⊕local`/`local⊕const` windows already fused to superinstructions); `Eq`/`NotEq`
                // are never fused. Each consults a per-site (proto,ip) deopt cell and takes an int/int
                // fast path once warm. Handled here (not in `step`) because the site id needs `pid`+`ip`,
                // which only `run_until` has. The slow path is byte-identical to the kept `step` arms.
                Op::Add => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::Add,
                    span,
                ),
                Op::Sub => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::Sub,
                    span,
                ),
                Op::Mul => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::Mul,
                    span,
                ),
                Op::Div => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::Div,
                    span,
                ),
                Op::Mod => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::Mod,
                    span,
                ),
                Op::Lt => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::Lt,
                    span,
                ),
                Op::LtEq => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::LtEq,
                    span,
                ),
                Op::Gt => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::Gt,
                    span,
                ),
                Op::GtEq => self.q_arith(
                    self.quicken_base[pid] as usize + ip,
                    crate::base::op::BinKind::GtEq,
                    span,
                ),
                Op::Eq => self.q_eq(self.quicken_base[pid] as usize + ip, false, span),
                Op::NotEq => self.q_eq(self.quicken_base[pid] as usize + ip, true, span),
                other @ Op::ConstInt(_)
                | other @ Op::ConstFloat(_)
                | other @ Op::ConstStr(_)
                | other @ Op::ConstBytes(_)
                | other @ Op::True
                | other @ Op::False
                | other @ Op::Nil
                | other @ Op::Pop
                | other @ Op::Assert { .. }
                | other @ Op::LoadBuiltin(_)
                | other @ Op::GetGlobalSlot(_)
                | other @ Op::DefineGlobalSlot(_)
                | other @ Op::SetGlobalSlot(_)
                | other @ Op::GetCaptured(_)
                | other @ Op::Neg
                | other @ Op::Not
                | other @ Op::BitAnd
                | other @ Op::BitOr
                | other @ Op::BitXor
                | other @ Op::Shl
                | other @ Op::Shr
                | other @ Op::Contains
                | other @ Op::AsBool
                | other @ Op::AsInt
                | other @ Op::JumpIfFalseKeep(_)
                | other @ Op::JumpIfTrueKeep(_)
                | other @ Op::PushHandler(_)
                | other @ Op::PopHandler
                | other @ Op::CallMethod { .. }
                | other @ Op::CallHook { .. }
                | other @ Op::CallStatic { .. }
                | other @ Op::CallStaticDyn { .. }
                | other @ Op::CallBuiltin(..)
                | other @ Op::CallNativeStatic(..)
                | other @ Op::CallPrint(_)
                | other @ Op::CallPrintSep { .. }
                | other @ Op::Yield
                | other @ Op::DeferCall(_)
                | other @ Op::DeferMethod(..)
                | other @ Op::EnterDeferScope
                | other @ Op::LeaveDeferScope
                | other @ Op::DrainHandlerDefers
                | other @ Op::Try
                | other @ Op::JsonDecode(_)
                | other @ Op::Json(_)
                | other @ Op::ErrorOrigin
                | other @ Op::RangeCursor
                | other @ Op::NewList(_)
                | other @ Op::NewTuple(_)
                | other @ Op::NewMap(_)
                | other @ Op::NewSet(_)
                | other @ Op::NewStruct(..)
                | other @ Op::NewCell
                | other @ Op::CellLoad
                | other @ Op::CellStore
                | other @ Op::NewEnum { .. }
                | other @ Op::MakeFunc(_)
                | other @ Op::MakeFuncIn(_)
                | other @ Op::MakeMethodFunc { .. }
                | other @ Op::JumpIfProvided(..)
                | other @ Op::MakeCffi(_)
                | other @ Op::MakeClosure(..)
                | other @ Op::GetField { .. }
                | other @ Op::SliceRange
                | other @ Op::SetField { .. }
                | other @ Op::Dup
                | other @ Op::Dup2
                | other @ Op::ToStr
                | other @ Op::ToStrFmt(_)
                | other @ Op::BuildStr(_)
                | other @ Op::IterInit
                | other @ Op::ChanRecvOrClosed
                | other @ Op::EnsureEnum(_)
                | other @ Op::MatchArm { .. }
                | other @ Op::MatchNoArm(_)
                | other @ Op::EnterNursery
                | other @ Op::JoinNursery
                | other @ Op::ReclaimNursery
                | other @ Op::SpawnCall(..)
                | other @ Op::SpawnRecv(..)
                | other @ Op::SpawnBlock(..)
                | other @ Op::WaitPoll(_)
                | other @ Op::NewChannel(_)
                | other @ Op::NewShared
                | other @ Op::NewRwShared
                | other @ Op::NewAtomic
                | other @ Op::NewAtomicInt => self.step(other, span),
            };
            if let Err(rte) = step_result {
                self.on_step_fault(base_level, rte)?;
            }
            // B1/D3: the running fiber paused — a blocking `recv` parked it, or (D3) it exhausted its
            // reduction budget at the safepoint above and is yielding. Stop the dispatch loop WITHOUT
            // unwinding (frames + defers stay intact to replay on resume) and hand control back up.
            // For a yield detected in a NESTED `run_until`, this is how each outer level bails after
            // its in-flight call op returns — propagating the yield all the way to the worker loop.
            if self.paused() {
                return Ok(());
            }
        }
        Ok(())
    }

    /// `run_until`'s post-step fault arm, out of line: a caught fault resumes at its `recover`
    /// boundary (`Ok`), anything else propagates (`Err`). TICKET-188: `run_one_fiber`'s offload
    /// resume delivers a halt through this same arm, so a `recover` outside the faulting nursery
    /// still catches a child fault that arrives there (DEC-096).
    ///
    /// A drain this loop owns is a loop boundary: a fault above its trampoline frame unwinds no
    /// lower than the `defer` body ([`Vm::fault_in`] at the frame above the trampoline), and one
    /// that reaches the trampoline is the drain's latest fault, so the drain goes on. An exit still
    /// unwinds past it. A nested test's step frame is such a boundary too ([`Vm::owned_test`]).
    #[cold]
    #[inline(never)]
    pub(super) fn on_step_fault(
        &mut self,
        base_level: usize,
        rte: RuntimeError,
    ) -> Result<(), RuntimeError> {
        let unwound = std::mem::take(&mut self.unwound);
        let drain = self
            .owned_drain(base_level)
            .filter(|_| self.pending_exit.is_none());
        let test = self
            .owned_test(base_level, &rte)
            .filter(|&t| drain.is_none_or(|d| d < t));
        let target = test.or(drain).map_or(base_level, |t| t + 1);
        let r = if unwound && self.frames.len() <= target {
            Err(rte)
        } else {
            self.fault_in(target, rte)
        };
        match r {
            Ok(()) => Ok(()),
            Err(e) if test.is_some() => {
                if self.owned_test(base_level, &e) == test {
                    self.test_fault(e);
                    return Ok(());
                }
                // A `defer` of the body met what ends the test around it too: unwind on.
                self.on_step_fault(base_level, e)
            }
            Err(e) if drain.is_some() => {
                self.drain_fault(e);
                Ok(())
            }
            Err(e) => Err(e),
        }
    }

    /// [`Vm::on_step_fault`] for the frames above `base_level`: the dispatch loop's own, or a
    /// `defer` body's above its trampoline.
    fn fault_in(&mut self, base_level: usize, rte: RuntimeError) -> Result<(), RuntimeError> {
        // `std.os.exit(code)` is a hard halt: unwind past every `recover` to the top.
        if self.pending_exit.is_some() {
            return Err(rte);
        }
        // B3.4: a cancel observed deeper in this step (a blocking `recv` that woke on the
        // nursery cancel flag set `Cut::Cancelled` and returned the sentinel) unwinds the
        // whole worker — run defers, bypass `recover`, mirroring the loop-top check. A
        // cancelled task must not be caught and resumed.
        //
        // `--max-heap`: an over-memory hard-abort raised in a NESTED `run_until` (a HOF
        // callback / operator overload / deferred call) bubbles here as an ordinary `?`-error
        // carrying the `is_over_memory` marker. It gets the SAME bypass-recover unwind as a
        // cancel — the loop-top check only fires within its own `run_until` level, so without
        // this sibling arm an outer `recover` would catch the fault and defeat the guard. Re-
        // stamp the marker onto whatever emerges (a mid-unwind `defer` fault) so it keeps
        // travelling up.
        //
        // `--timeout`: identical treatment for the `is_timed_out` marker — a wall-clock abort
        // raised at a back-edge in a nested `run_until` (a HOF callback's own loop) bubbles
        // here and must keep bypassing `recover` the same way.
        //
        // W7-3 CARVE-OUT — the (a) `Cut::Cancelled` marker ONLY. `Cut::Cancelled` is a
        // task-wide LATCH that stays set while the cancelled task's `defer`s run, but "a
        // `defer` is never itself cancelled" (docs/reference/concurrency/) and `cancel_suppressed`
        // already carries the same `in_defer()` suppression. So a `recover` owned by
        // THIS nested dispatch loop (`frame_len > base_level` — i.e. installed inside the
        // defer body, not outside it) catches while `in_defer()`. A `recover` OUTSIDE
        // the defer sits at/below `base_level`, so it still cannot defeat the cancel, and
        // once the defer body finishes the pending cancel resumes travelling up.
        // (b) `is_over_memory` and (c) `is_timed_out` are NOT gated: a `--max-heap` /
        // `--timeout` abort stays recover-proof everywhere, including inside a defer.
        //
        // `caught_here` is the CONSERVATIVE arm, not a load-bearing one: measured on the real
        // binary, dropping it (`!self.in_defer()`) leaves every test in
        // `tests/chz/spec/cancel_defer_recover_test.chz` byte-identical — with
        // no handler above `base_level` the fault returns `Err` either way. It is kept because
        // it preserves the bypass in MORE cases (a cancelled task is more likely to die), which
        // is the safe direction. Do not "simplify" it away without re-deriving that.
        // TICKET-135 (D1): a deadlock verdict is fatal like Go's `all goroutines are asleep`.
        // `recover` is transparent to every fault of a run whose verdict is latched: the fault
        // takes the uncaught path (defers and escaped-nursery reports unchanged).
        let fatal = self.deadlocked();
        // A failed `assert`'s operand `str` hook frame the fault would unwind is its floor: base
        // ran that hook nested, as a loop of its own, and a fault in it only drops the operand
        // text ([`Vm::assert_text`]), so the unwind ends in the assert's own fault
        // ([`UnwindThen::AssertHook`]). A bypass (a cancel, a hard halt) and a verdict pass it.
        let hook = if fatal {
            None
        } else {
            self.assert_hook_frame(base_level)
        };
        let floor = hook.unwrap_or(base_level);
        if !fatal && !escapes_recover(&rte) {
            self.drop_cancelled_handlers(floor);
        }
        let caught_here =
            !fatal && matches!(self.handlers.last().copied(), Some(h) if h.frame_len > floor);
        // TICKET-208 — a delivered job fault (`Cut::RunFault`) bypasses `recover` as a cancel
        // does: it ends the run, and this party's `defer`s still run.
        let cancel_bypass = (self.is_cancelled() || matches!(self.cut, Some(Cut::RunFault)))
            && !(self.in_defer() && caught_here);
        if cancel_bypass || escapes_recover(&rte) {
            let over_mem = rte.is_over_memory;
            let timed = rte.is_timed_out;
            // TICKET-135 (W14-39): a cancelled task aborts and joins every nursery it unwinds
            // past, like a faulting one. With `false` its nested nursery's parked children
            // were orphaned, and at CHEZZI_THREADS=1 the join hung. The hard halts
            // (`--max-heap`, `--timeout`) keep `false`.
            // At a fiber's outermost loop the cancel funnel parks where the fault unwind parks. A
            // hard halt still waits inline. The task goes on after a nested test's hard halt, so
            // that one aborts its nurseries; so does a `skip`, which is no halt.
            let report = cancel_bypass || rte.is_skip || self.below_is_test(base_level);
            if report && base_level == 0 && !over_mem && !timed {
                return self.cancel_unwind(rte);
            }
            return self.unwind_halt(base_level, report, rte);
        }
        // Capture the stack trace of an uncaught fault now, while the frames are still intact
        // (the unwind below drops them). The deepest fault wins among the faults no newer
        // `recover` catches: the original fault captures first, and a deeper deferred-call fault
        // (run while its frame is still live) replaces it. A fault raised under a handler entered
        // after the trace was written (a hook's nested loop under a `recover` in an unwinding
        // fault's `defer`) is that handler's to catch, so it never replaces the outer trace; a
        // verdict escapes every `recover` and still does. A fault this loop CAN catch resets the
        // capture below, so no stale trace survives a `recover`.
        let newer_handler_catches = !fatal
            && self.fault_trace.is_some()
            && self.fault_trace_mark.handlers < self.handlers.len();
        if !caught_here
            && !newer_handler_catches
            && self.trace_depth() > self.fault_trace_mark.depth
        {
            // `chezzi test`: the invoke's own fault takes its place among the faults it meets.
            if self.fault_trace.is_none() && self.on_root_fiber() {
                self.quiesce.stamp_own_fault();
            }
            let trace = self.capture_trace();
            self.write_fault_trace(trace, self.trace_depth());
        }
        // The nearest `recover` boundary owned by THIS dispatch loop catches the fault; a
        // handler at/below `base_level` belongs to an outer loop, so we unwind to
        // `base_level` and propagate. Either way, every frame discarded on the way runs its
        // deferred calls first (Go: defers run as the panic unwinds, before recover regains
        // control). A fault inside a deferred call supersedes the original.
        // TICKET-148 — computed while the frames are intact; applied below (at the catch's
        // stamp, and to the uncaught headline) only if the error is still this one (a
        // faulting `defer` may supersede it).
        let std_site =
            if !fatal && !rte.is_panic && self.program.file_is_std(rte.span.source_file()) {
                self.std_entry_call_site().map(|site| (rte.span, site))
            } else {
                None
            };
        let target = match self.handlers.last().copied() {
            Some(h) if !fatal && h.frame_len > floor => h.frame_len,
            _ => floor,
        };
        // A genuine fault (not a B3.4 cancel / `std.os.exit`, both handled above) cancels-and-
        // reports each unwound frame's escaped nurseries — emitted PER FRAME: each `parallel`
        // level runs its body `defer`s, then is aborted, innermost first (TICKET-299); then the
        // frame's remaining `defer`s run. `unwind_on` does the interleaving; this covers BOTH the uncaught arm
        // (no handler) and the frames discarded above a catching `recover`.
        // TICKET-152 (W14-37): a FATAL deadlock drops its frames without running their
        // `defer`s, as Go's all-goroutines-asleep abort does (parked siblings already run
        // none, DEC-092). Per-call, never a VM latch: `chezzi test` keeps running.
        // TICKET-287 — at a fiber's outermost loop the unwind parks at a fiber-owned nursery that
        // is not done, instead of running other fibers on this stack while it waits.
        if fatal {
            // The aborted nurseries' cut tasks are in the run's listing already.
            self.unwind_no_defer(target);
            return self.finish_fault(base_level, rte, true, std_site);
        }
        let then = match hook {
            Some(f) if f == target => UnwindThen::AssertHook {
                base_level,
                span: self.frames[f].call_span,
            },
            Some(_) | None => UnwindThen::Fault {
                base_level,
                std_site,
            },
        };
        self.unwind_on(Unwind {
            target,
            rte,
            defer_err: None,
            escaped_err: None,
            then,
        })
    }

    /// A child's fault is unwinding this party, the owner of nursery `n` ([`Cut::Delivered`]): drop
    /// the `recover` handlers of the loop above `floor` that were installed inside nursery `n`'s
    /// body, the cancelled scope (`Handler::nursery_len > n`). The nearest handler left is outside
    /// the block and catches the fault as an ordinary one (TICKET-096). A `defer` is never cut
    /// ([`Vm::adopt_child_fault`]), so a `recover` in one still catches that `defer`'s own fault.
    /// The `n < self.eager_scheds.len()` term is a liveness guard: a floor whose nursery has ended
    /// drops no unrelated later handler.
    fn drop_cancelled_handlers(&mut self, floor: usize) {
        let Some(Cut::Delivered { floor: Some(n) }) = self.cut else {
            return;
        };
        if self.in_defer() || n >= self.eager_scheds.len() {
            return;
        }
        while matches!(self.handlers.last(), Some(h) if h.frame_len > floor && h.nursery_len > n) {
            self.handlers.pop();
        }
    }

    /// The innermost frame at or above `base_level` that is a failed `assert`'s operand `str`
    /// hook ([`StrThen::Assert`]).
    fn assert_hook_frame(&self, base_level: usize) -> Option<usize> {
        self.frames[base_level..]
            .iter()
            .rposition(|f| matches!(f.ret, RetAction::StringifyWalk(StrThen::Assert)))
            .map(|i| base_level + i)
    }

    /// The frame count a trace is as deep as: the live frames but the drain trampolines, so a
    /// `defer` body is one frame above the frame it drains, as on the synchronous drain.
    fn trace_depth(&self) -> usize {
        self.frames.len() - self.drains.len()
    }

    /// THE one writer of [`Vm::fault_trace`]: `trace` at `depth` (`usize::MAX` pins another
    /// party's trace, so this party's capture never replaces it), under the `recover` handlers
    /// installed now.
    pub(super) fn write_fault_trace(&mut self, trace: Vec<TraceFrame>, depth: usize) {
        self.fault_trace = Some(trace);
        self.fault_trace_mark = TraceMark {
            depth,
            handlers: self.handlers.len(),
        };
    }

    /// A `recover` (or a recover-scoped `?`) caught a fault, and its handler is popped, so
    /// `handlers.len()` is its index; the recover block's `defer`s have not run yet. A trace
    /// written while that handler was installed belongs to the caught fault: drop it, with the
    /// root fiber's own-fault stamp taken with it. A trace written before it belongs to an outer
    /// fault still unwinding (this `recover` sits in one of its `defer`s): set it aside, so the
    /// recover block's `defer`s capture their own ([`Vm::restore_outer_trace`]).
    pub(super) fn set_aside_caught_trace(&mut self) -> OuterTrace {
        let mark = std::mem::take(&mut self.fault_trace_mark);
        match self.fault_trace.take() {
            Some(trace) if mark.handlers <= self.handlers.len() => Some((trace, mark)),
            Some(_) => {
                self.clear_root_stamp();
                None
            }
            None => None,
        }
    }

    /// The recover block's `defer`s ran: what they captured belongs to a fault the catch handles
    /// (dropped, with its stamp), and the outer fault's trace returns. With an outer trace, the
    /// stamp is the outer fault's (the first writer wins), so it stays.
    pub(super) fn restore_outer_trace(&mut self, outer: OuterTrace) {
        let wrote = self.fault_trace.take().is_some();
        self.fault_trace_mark = TraceMark::default();
        match outer {
            Some((trace, mark)) => {
                self.fault_trace = Some(trace);
                self.fault_trace_mark = mark;
            }
            None if wrote => self.clear_root_stamp(),
            None => {}
        }
    }

    /// A handled fault's own-fault stamp goes with its trace (root fiber only).
    pub(super) fn clear_root_stamp(&mut self) {
        if self.on_root_fiber() {
            self.quiesce.clear_own_seq();
        }
    }

    /// Does the unwind `u` park at a fiber-owned nursery that is not done? Only at a fiber's
    /// outermost loop, which runs the body of a nested test too: `run_one_fiber` hands the fault
    /// of a resumed unwind back to it.
    fn unwind_parks(&self, u: &Unwind) -> bool {
        match u.then {
            UnwindThen::Fault { base_level, .. } | UnwindThen::AssertHook { base_level, .. } => {
                base_level == 0 || self.below_is_test(base_level)
            }
            UnwindThen::Cancel => true,
            UnwindThen::Bypass { .. } => self.below_is_test(u.target),
        }
    }

    /// Run the unwind `u` on from the top frame, frame by frame: leave each of the frame's
    /// `parallel` levels (its body `defer`s, then the abort, innermost first; TICKET-299), run its
    /// remaining `defer`s, drop it. The dispatch loop runs a frame's `defer`s as a drain ([`Vm::drain_then`], [`DrainCont::Unwind`] resumes here after
    /// it); under a synchronous native caller they run on the Rust stack. At a fiber's outermost
    /// loop it parks at a fiber-owned nursery that is not done ([`FaultPark::Unwind`]) and
    /// [`Vm::resume_fault_unwind`] re-enters here at the same frame. A drain trampoline it meets (a
    /// hard halt met a fiber inside a `defer`) ends its drain ([`Vm::drop_drain_frame`]): the fault
    /// its records raised ranks as a `defer` fault of this unwind, and the drained frame's other
    /// `defer`s run next.
    pub(super) fn unwind_on(&mut self, mut u: Unwind) -> Result<(), RuntimeError> {
        let park = self.unwind_parks(&u);
        let joins = match u.then {
            UnwindThen::Fault { .. } | UnwindThen::AssertHook { .. } | UnwindThen::Cancel => true,
            UnwindThen::Bypass { report } => report,
        };
        while self.frames.len() > u.target {
            let fi = self.frames.len() - 1;
            if self.frames[fi].proto == DRAIN_PROTO {
                let e = self.drop_drain_frame(fi);
                u.defer_err = later_fault(u.defer_err, e);
                self.pop_unwound_frame();
                continue;
            }
            // TICKET-299: a `parallel` level of the frame runs its body `defer`s, then its abort,
            // innermost first (`Vm::leave_level`); the frame's `defer`s follow.
            if joins && self.eager_scheds.len() > self.level_floor(fi) {
                let top = self.eager_scheds.len() - 1;
                // A `defer` that will not run (a pending `os.exit`, a halt that cuts cleanup) stays
                // in the frame: only a record that runs makes the drain below progress.
                if self.drains_on_frames()
                    && matches!(
                        self.has_next_deferred(fi, self.nursery_defer_floors[top].defers),
                        Ok(true)
                    )
                {
                    return self.leave_level(LevelThen::Unwind(Box::new(u)));
                }
                let e = self.leave_level_now(fi);
                u.defer_err = later_fault(u.defer_err, e);
                if park && let Some(origin) = self.park_abort_origin(top) {
                    self.join_suspend = Some(origin);
                    self.fault_park = Some(FaultPark::Unwind(u));
                    return Ok(());
                }
                let child = self.drain_escaped_nursery(top);
                u.escaped_err = u.escaped_err.or(child);
                continue;
            }
            if self.drains_on_frames() && !self.frames[fi].deferred.is_empty() {
                return self.drain_then(0, DrainCont::Unwind(Box::new(u)));
            }
            let e = self.drain_deferred(fi, 0);
            u.defer_err = later_fault(u.defer_err, e);
            self.pop_unwound_frame();
        }
        match u.then {
            UnwindThen::Fault {
                base_level,
                std_site,
            } => {
                let rte = self.unwind_result(u.rte, u.defer_err, false);
                self.finish_fault(base_level, rte, false, std_site)
            }
            UnwindThen::AssertHook { base_level, span } => {
                let rte = self.unwind_result(u.rte, u.defer_err, false);
                match self.assert_hook_fault(rte, span) {
                    Ok(e) => self.fault_in(base_level, e),
                    Err(halt) => self.cleanup_met_halt(base_level, halt),
                }
            }
            // A lower frame's `defer` runs later and supersedes; the first escaped child fault
            // stays first.
            UnwindThen::Cancel => {
                Err(self.unwind_result(u.rte, u.defer_err.or(u.escaped_err), true))
            }
            UnwindThen::Bypass { report } => {
                let (over_mem, timed) = (u.rte.is_over_memory, u.rte.is_timed_out);
                let rte = self.unwind_result(u.rte, u.defer_err.or(u.escaped_err), report);
                let rte = if over_mem { rte.over_memory() } else { rte };
                Err(if timed { rte.timed_out() } else { rte })
            }
        }
    }

    /// [`Vm::unwind_on`] after the drain of the top frame's `defer`s (`drained`: their latest
    /// fault): drop the frame and go on.
    pub(super) fn unwind_drained(
        &mut self,
        mut u: Unwind,
        drained: Option<RuntimeError>,
    ) -> Result<(), RuntimeError> {
        u.defer_err = later_fault(u.defer_err, drained);
        self.pop_unwound_frame();
        self.unwind_on(u)
    }

    /// [`Vm::unwind_on`] after a level's body `defer`s ran on a drain (`drained`: their latest
    /// fault): go on at the same frame, which now parks at or aborts that level.
    pub(super) fn unwind_level_drained(
        &mut self,
        mut u: Unwind,
        drained: Option<RuntimeError>,
    ) -> Result<(), RuntimeError> {
        u.defer_err = later_fault(u.defer_err, drained);
        self.unwind_on(u)
    }

    /// TICKET-287 — a `return` or recover-scoped `?` parks with a body `defer` fault in hand; the
    /// rewound op takes it back on its re-run ([`Vm::take_escape_park`]), so the park loses nothing.
    pub(super) fn store_escape_park(&mut self, defer_err: RuntimeError) {
        self.fault_park = Some(FaultPark::Escape(defer_err));
    }

    /// TICKET-287 — the body `defer` fault an escape parked with ([`Vm::store_escape_park`]).
    pub(super) fn take_escape_park(&mut self) -> Option<RuntimeError> {
        // Every return asks: test in place, so the common no-park case moves no `FaultPark`.
        if !matches!(self.fault_park, Some(FaultPark::Escape(_))) {
            return None;
        }
        match self.fault_park.take() {
            Some(FaultPark::Escape(e)) => Some(e),
            other => {
                self.fault_park = other;
                None
            }
        }
    }

    /// TICKET-287 — the cancel funnel of a fiber's outermost loop: an unwind down to frame 0 that
    /// runs every `defer` and parks at a fiber-owned nursery that is not done ([`Vm::unwind_on`]).
    fn cancel_unwind(&mut self, rte: RuntimeError) -> Result<(), RuntimeError> {
        self.unwind_on(Unwind {
            target: 0,
            rte,
            defer_err: None,
            escaped_err: None,
            then: UnwindThen::Cancel,
        })
    }

    /// TICKET-287 — resume a fault that parked once the family it waited for is done. The abort it
    /// parked at now finds the family done and waits for nothing. A lower level that is not done
    /// parks it again.
    pub(super) fn resume_fault_unwind(&mut self, p: FaultPark) -> Result<(), RuntimeError> {
        match p {
            // The rewound op re-runs next and takes its fault back (`take_escape_park`).
            FaultPark::Escape(e) => {
                self.fault_park = Some(FaultPark::Escape(e));
                Ok(())
            }
            FaultPark::Unwind(u) => self.unwind_on(u),
            FaultPark::Catch(c) => self.reclaim_caught(c),
        }
    }

    /// THE hard-halt unwind: down to `target` past every `recover`, its `defer`s drained on
    /// frames ([`UnwindThen::Bypass`]), and the hard-halt marker of `rte` (`--max-heap`,
    /// `--timeout`) re-stamped on what emerges: a `defer` that faults mid-unwind replaces the error,
    /// and the marker must travel with it. `Ok` while a drain runs on; the drain's end returns the
    /// `Err`. Every hard-halt bypass reaches it: [`Vm::on_step_fault`]'s, [`Vm::cleanup_met_halt`]'s,
    /// `run_until`'s `--max-heap` check and the worker loop's resume arms.
    pub(super) fn unwind_halt(
        &mut self,
        target: usize,
        report: bool,
        rte: RuntimeError,
    ) -> Result<(), RuntimeError> {
        self.unwind_on(Unwind {
            target,
            rte,
            defer_err: None,
            escaped_err: None,
            then: UnwindThen::Bypass { report },
        })
    }

    /// The tail of [`Vm::on_step_fault`] after the frame unwind: relocate a std fault, then catch
    /// at the nearest `recover` of this loop or propagate.
    fn finish_fault(
        &mut self,
        base_level: usize,
        rte: RuntimeError,
        fatal: bool,
        std_site: Option<(Span, Span)>,
    ) -> Result<(), RuntimeError> {
        // TICKET-148 — relocate a NATIVE std fault to the user's call into std, for the
        // caught stamp below AND the uncaught headline (the trace keeps its frames). A
        // superseding `defer` fault (a different span) and a `panic` stay where they are.
        let rte = match std_site {
            Some((raised, site)) if raised == rte.span && !rte.is_panic => {
                RuntimeError { span: site, ..rte }
            }
            _ => rte,
        };
        // A deferred `std.os.exit`, or a cleanup that met the latched verdict, turns the unwind
        // into a hard halt.
        let rte = match self.cleanup_halt(rte) {
            Ok(rte) => rte,
            Err(e) => return self.cleanup_met_halt(base_level, e),
        };
        match self.handlers.last().copied() {
            Some(h) if !fatal && h.frame_len > base_level => {
                self.handlers.pop();
                self.cancel_unwind_faulted = false;
                // The unwind already dropped frames down to `h.frame_len`; restore the
                // operand stack / call-depth / ip to the boundary's snapshot.
                self.stack.truncate(h.stack_len);
                self.call_depth = h.call_depth;
                self.cur_base = self.frames.last().map(|f| f.base).unwrap_or(0);
                self.frames[h.frame_len - 1].ip = h.ip;
                // The unwind ran the defers of frames ABOVE the boundary. The boundary frame's
                // own `parallel` levels (each body `defer`s, then its abort) and recover-block
                // `defer`s remain: `reclaim_caught` leaves them, innermost first, before binding
                // the result (`catch_drained`). A fault in one supersedes the original.
                let outer = self.set_aside_caught_trace();
                self.reclaim_caught(Caught {
                    outer,
                    base_level,
                    nursery_len: h.nursery_len,
                    defer_len: h.defer_len,
                    markers_len: h.markers_len,
                    rte,
                })
            }
            // Uncaught: the unwind above already cancelled-and-reported every unwound frame's
            // escaped nurseries (the toplevel module nursery preserved).
            _ => Err(rte),
        }
    }

    /// The catch of [`Vm::finish_fault`] after the recover block's `defer`s ran (`drained`: their
    /// latest fault): rank, bind the recover's `Err`, resume at the boundary's `ip`.
    pub(super) fn catch_drained(
        &mut self,
        c: Caught,
        drained: Option<RuntimeError>,
    ) -> Result<(), RuntimeError> {
        self.restore_outer_trace(c.outer);
        let rte = self.unwind_result(c.rte, drained, false);
        // TICKET-096 — this handler is outside the faulting nursery, so the fault is
        // handled; the floor must not survive it and bypass an unrelated later handler.
        // TICKET-195 — cleared only AFTER the recover-block drain just above, which still
        // ranks its `defer` fault below the delivered one.
        // A `recover` in a `defer` caught that `defer`'s own fault: the cut is of the unwind the
        // `defer` runs under, and goes on.
        if matches!(self.cut, Some(Cut::Delivered { .. })) && !self.in_defer() {
            self.cut = None;
        }
        // Drop the scope markers of any defer scopes opened inside the recover block:
        // the fault jumped past their `LeaveDeferScope`s, so they would otherwise leak
        // and corrupt later drains in this frame.
        self.frames
            .last_mut()
            .expect("the catching frame")
            .defer_markers
            .truncate(c.markers_len);
        // Every `parallel` level the fault unwound past was left by `reclaim_caught` before the
        // recover-block drain (TICKET-299).
        self.finish_catch(c.base_level, c.nursery_len, rte)
    }

    /// TICKET-287/TICKET-294/TICKET-299 — the catching `recover` after the frame unwind. It leaves
    /// each `parallel` level the fault left inside the recover block ([`Vm::leave_level`],
    /// innermost first), then drains the recover block's own `defer`s ([`Vm::catch_drained`]). The
    /// first run and every resume ([`FaultPark::Catch`]) enter here (DEC-294).
    fn reclaim_caught(&mut self, c: Caught) -> Result<(), RuntimeError> {
        if self.eager_scheds.len() > c.nursery_len {
            return self.leave_level(LevelThen::Catch(Box::new(c)));
        }
        let defer_len = c.defer_len;
        self.drain_then(defer_len, DrainCont::Catch(Box::new(c)))
    }

    /// [`Vm::reclaim_caught`] after level `top`'s body `defer`s ran (`drained`: their latest fault,
    /// which supersedes the caught one as a recover-block `defer`'s does). At a fiber's outermost
    /// loop it parks at a fiber-owned level that is not done. The owner's `Cut::Delivered` is still
    /// set here; `catch_drained` clears it after the recover block's `defer`s (TICKET-195).
    pub(super) fn catch_level_drained(
        &mut self,
        top: usize,
        mut c: Caught,
        drained: Option<RuntimeError>,
    ) -> Result<(), RuntimeError> {
        c.rte = self.unwind_result(c.rte, drained, false);
        if c.base_level == 0
            && let Some(origin) = self.park_abort_origin(top)
        {
            self.join_suspend = Some(origin);
            self.fault_park = Some(FaultPark::Catch(c));
            return Ok(());
        }
        // TICKET-147 — the caught fault is the root cause; a child's fault is dropped.
        let _ = self.drain_escaped_nursery(top);
        self.reclaim_caught(c)
    }

    /// The end of a `recover` catch: every level above `nursery_len` is left, so push the caught
    /// fault as the boundary's `Err` value.
    fn finish_catch(
        &mut self,
        base_level: usize,
        nursery_len: usize,
        rte: RuntimeError,
    ) -> Result<(), RuntimeError> {
        debug_assert!(
            self.eager_scheds.len() <= nursery_len,
            "reclaim_caught left every level"
        );
        let rte = match self.recovered(rte) {
            Ok(rte) => rte,
            Err(e) => return self.cleanup_met_halt(base_level, e),
        };
        // Convert the fault message (a `str`, i.e. an `Error`) into `Err(msg)`; the
        // boundary's `done` label receives a ready `Result`.
        let sp = rte.span;
        let msg = self.alloc_str(rte.message);
        // W8-22 — stamp the fault's origin on the message handle so `e.origin()`
        // can read it back later. `msg` is always a fresh `Obj::Str`
        // (`alloc_str` allocates one per call), so this can never alias an
        // unrelated string's span. A stdlib-raised span is not stamped
        // (TICKET-045), except a NATIVE fault, which is relocated above to the
        // user's call into std (TICKET-148).
        self.stamp_err_span(msg, sp);
        let err = self.alloc_enum("Result", "Err", &[msg]);
        self.push(err);
        Ok(())
    }

    /// Mark-sweep collection by a `Vm` that collects alone (its handle is its core's only one, see
    /// `Vm::gc_collect`): this `Vm`'s roots ([`Vm::gc_roots`]) are every attached root of the run.
    pub(super) fn collect(&mut self) {
        let roots = self.gc_roots();
        self.collect_from(roots);
    }

    /// M1.7 — the collector of the run's one heap. `work` is the union of the attached roots: the
    /// requester's own, each stopped thread's and each detached thread's (`GcCoord`). This adds the
    /// parked contexts of the run's registry (fibers and box contexts, `vm/root_registry.rs`) and the
    /// shared objects of values with no data, marks, and sweeps the whole core. Everything else is
    /// garbage. Called with every other handle stopped or detached, which is also the registry walk's
    /// contract.
    pub(super) fn collect_from(&mut self, mut work: Vec<GcRef>) {
        work.extend(self.root_registry.roots());
        work.extend(self.heap.empty_roots());
        // `work` holds each object once, marked: a list of 3 million `None` adds one entry.
        work.retain(|&h| self.heap.mark(h));
        while let Some(h) = work.pop() {
            self.heap.mark_children(h, &mut work);
        }
        self.heap.sweep();
    }

    /// The GC roots: the live context's fields through the one walker ([`RootView`]) and the run's
    /// fn values, shared characters and literals. A running generator's frame, slots and handle are on the
    /// live stacks.
    pub(super) fn gc_roots(&self) -> Vec<GcRef> {
        let mut work: Vec<GcRef> = Vec::new();
        self.root_view().walk(&mut work);
        // TICKET-215 / M3.1 — the run's fn-value table.
        work.extend(
            self.fn_values
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .values()
                .copied(),
        );
        work.extend(self.char_strs.iter());
        work.extend(self.literals.iter());
        // The run's rooted FFI callback identities keep their closure values (and captures) alive
        // for the cache lifetime.
        work.extend(
            self.callback_roots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .roots(),
        );
        // The run's `ffi.pin` roots keep pinned callbacks (and captures) alive while C may call them.
        work.extend(
            self.callback_pins
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .roots(),
        );
        work
    }

    pub(super) fn base(&self) -> usize {
        self.cur_base
    }

    pub(super) fn jump(&mut self, target: usize) {
        #[cfg(feature = "jit")]
        self.jit_follow_jump(target);
        self.frames.last_mut().unwrap().ip = target;
    }

    /// The loop-BACK-EDGE cancellation checkpoint (the only per-instruction cancel check left; the
    /// old every-instruction one at the dispatch-loop top is gone — see `run_until`). The frame's
    /// stored `ip` is already `ip + 1` for the op being dispatched, so `target < ip` is exactly a
    /// backward jump, i.e. a loop back-edge (pinned by `compiler::back_edge_tests`). A long-running
    /// CPU loop therefore stays promptly cancellable, while straight-line code (a task's prologue,
    /// its `defer` registration) runs to completion first.
    ///
    /// `!self.is_cancelled()` latches on the first observation: a `defer` containing a loop must not
    /// re-fire the check and skip the remaining defers while the cancel unwind is already in flight.
    /// The `Err` is funnelled by `run_until`'s post-step handler into the cancel unwind
    /// ([`Vm::on_step_fault`]) — defers run, `recover` inside the task is bypassed (a cancelled
    /// task must die).
    /// A run-wide halt also lands at a function entry ([`Vm::call_halt`], TICKET-224); a cancel does not.
    pub(super) fn jump_checked(&mut self, target: usize, span: Span) -> Result<(), RuntimeError> {
        let ip = self.frames.last().unwrap().ip;
        let backward = target < ip;
        if backward {
            // `chezzi test --timeout` — observe the wall-clock deadline at THE loop back-edge, the
            // hottest engine-independent checkpoint. It covers both the top-level test body
            // (`invoke_test → run_proto → run_until`, which runs OUTSIDE the fiber scheduler) AND a
            // `spawn`ed fiber (its loop routes through here too), so a single check catches both.
            // Zero clock reads when the cap is OFF: the `Some` guard short-circuits before any
            // `Instant::now()`. Throttled to one read per 1024 back-edges (the read is the cost). The
            // `is_timed_out` marker alone drives the recover-bypass — no `Cut::Cancelled` latch.
            // The 1/1024 sample is shared by both wall-clock rungs below. Hoisted OUT of the `deadline`
            // guard (W7-57) because the exit rung needs it even when `--timeout` is off; the clock read
            // itself stays behind `Some(dl)`, so an uncapped run still reads no clock.
            self.back_edge_tick = self.back_edge_tick.wrapping_add(1);
            let sampled = self.back_edge_tick.is_multiple_of(1024);
            if sampled {
                self.deadline_halt(span)?;
            }
            // TICKET-188 — a cancel, or a child fault of a nursery this party owns: one predicate.
            // The owned half rides the 1-in-1024 sample (see `halt_read`).
            if let Some(e) = self.take_halt_at(span, sampled) {
                return Err(e);
            }
            // W7-57 — a run-wide `os.exit` from another party. This is the checkpoint for the
            // shapes NO blocking wait can reach: a spinning top-level `main` (`cancel == None`,
            // `cancel_outer` empty — it hung forever) and a spinning eager `Executor` job (whose
            // `cancel` is its executor's `cancel` token, which an `os.exit` must NOT trip). So the
            // rung is deliberately NOT gated on "has no cancel flag" — the job HAS one, it is just the
            // wrong one.
            //
            // BELOW cancel, and routed through [`Vm::exit_halt`] rather than `run_exit_err` — that
            // helper is what makes a SCOPED fiber unwind as `Cancelled` (defers intact) while a
            // flagless one gets the exit sentinel, and what suppresses both inside a `defer`.
            if sampled && let Some(e) = self.exit_halt(span) {
                return Err(e);
            }
        }
        self.frames.last_mut().unwrap().ip = target;
        #[cfg(feature = "jit")]
        if backward && self.jit_enabled {
            self.jit_heat_loop(target);
        }
        Ok(())
    }

    /// TICKET-188 — THE halt predicate: must this party stop now, and why? Every checkpoint (`jump_checked`'s
    /// loop back-edge, `guarded`'s native-HOF re-entry, the would-wait path of every blocking op ([`Vm::wait_halt`]),
    /// every demote loop, [`Vm::join_daemons`]) asks exactly this, through
    /// [`Vm::take_halt`]. It is [`block::halt_of`] over this party's cancel flags and open nurseries: a
    /// cancel, or a recorded fault of a child of a nursery it owns (unless a run-wide exit is pending).
    /// `None` while [`Vm::cancel_suppressed`]: two suppressions, both load-bearing:
    ///
    /// * `Cut::Cancelled` — latch: once the cancel unwind is in flight, a checkpoint inside it must
    ///   not re-fire and skip the remaining `defer`s.
    /// * [`Vm::in_defer`] — a deferred call is the cleanup the cancel exists to run. Defers drain
    ///   on the normal-return / own-fault paths too, where `cancelled` is still false while the scope
    ///   flag is already tripped by a faulted sibling; without this, the first checkpoint inside the
    ///   first deferred call returns `cancelled` and the defer body never executes.
    pub(super) fn halt_requested(&self) -> Option<Halt> {
        self.halt_read(true)
    }

    /// [`Vm::halt_requested`], with the owned half read only when `owned`. The two CPU checkpoints
    /// ([`Vm::jump_checked`], [`Vm::guarded_checkpoint`]) pass their 1-in-1024 sample: walking the
    /// open nurseries on every element cost +11.6 % on `benches/chz/hof_nursery.chz` (TICKET-188). The cancel half still runs every time; it is the same `halt_of`.
    fn halt_read(&self, owned: bool) -> Option<Halt> {
        if self.cancel_suppressed() {
            return None;
        }
        if !owned || !self.owns_nursery() {
            return block::halt_of(self.cancel_flags().map(|a| &**a), std::iter::empty(), false);
        }
        self.halt_requested_owned()
    }

    /// [`Vm::halt_requested`] for a party with an open nursery. Out of line so a nursery-free loop
    /// pays one `is_empty()`.
    #[cold]
    #[inline(never)]
    fn halt_requested_owned(&self) -> Option<Halt> {
        block::halt_of(
            self.cancel_flags().map(|a| &**a),
            self.owned_nurseries(),
            self.quiesce.run_halt_hint(),
        )
    }

    /// [`Vm::halt_requested`], delivered: a cancel latches `cancelled` and returns the `cancelled`
    /// sentinel; a child fault records `Cut::Delivered { floor }` (DEC-096: only a `recover` INSIDE the
    /// faulting nursery is bypassed) and returns the child's error.
    pub(super) fn take_halt(&mut self, span: Span) -> Option<RuntimeError> {
        self.take_halt_at(span, true)
    }

    /// [`Vm::take_halt`] over [`Vm::halt_read`]: the owned half only when `owned`.
    pub(super) fn take_halt_at(&mut self, span: Span, owned: bool) -> Option<RuntimeError> {
        let h = self.halt_read(owned)?;
        Some(self.deliver_halt(h, span))
    }

    pub(super) fn read_halts(&mut self, read: Option<Halt>, span: Span) -> Option<RuntimeError> {
        // The latched deadlock verdict cut this wait before any cancel it now reads: a cut owner's
        // abort tripped that cancel, and a task the verdict cut cancels no sibling. The wait ends
        // with its own cut, as it would had it woken first.
        if matches!(read, Some(Halt::Cancelled))
            && self.quiesce.run_halt() == RunHalt::Deadlock
            && let Some(e) = self.run_exit_err(span)
        {
            return Some(e);
        }
        if let Some(h) = read {
            return Some(self.deliver_halt(h, span));
        }
        self.run_exit_err(span)
    }

    pub(super) fn blocked_halt(&mut self, read: Option<Halt>, span: Span) -> Option<RuntimeError> {
        if let Err(e) = self.deadline_halt(span) {
            return Some(e);
        }
        self.read_halts(read, span)
    }

    /// Deliver a [`Halt`] read by [`Vm::halt_requested`]. A wait that settles under its sched's core
    /// lock reads the halt BEFORE taking that lock (a child fault's `scope_fault` takes it too, and a
    /// fiber-owned nursery lives on the same sched) and delivers it here, below its settle. Out of
    /// line: it runs once per halt, and inlined it bloats the per-element checkpoints.
    #[cold]
    #[inline(never)]
    fn deliver_halt(&mut self, h: Halt, span: Span) -> RuntimeError {
        match h {
            Halt::Cancelled => {
                self.cut = Some(Cut::Cancelled);
                self.err("cancelled".to_string(), span)
            }
            Halt::ChildFault { floor, err, trace } => {
                self.adopt_child_fault(Some(floor), trace);
                err
            }
        }
    }

    /// What a halt check writes on this party as it returns its halt ([`Vm::deliver_halt`],
    /// [`Vm::adopt_child_fault`], [`Vm::adopt_run_fault`], the exit rung of [`Vm::run_exit_err`]),
    /// taken before a wait whose op can still settle. [`Vm::settled_over_halt`] reads it.
    pub(super) fn halt_latch(&self) -> HaltLatch {
        HaltLatch {
            cut: self.cut,
            fault_trace: self.fault_trace.clone(),
            fault_trace_mark: self.fault_trace_mark,
            pending_exit: self.pending_exit,
        }
    }

    /// DEC-185 — THE settle-wins rule of a wait: an op that settled (a receiver took the offer, a
    /// sender filled the slot, a `wait` arm fired) happened, so it outranks the halt its wait
    /// returned (`halted`), and that halt was not delivered: what its check latched (`latch`, taken
    /// before the wait) is undone. A kept latch (`Cut::Cancelled`) suppresses every later cancel
    /// check of this party (`cancel_suppressed`), so a cancelled sender ping-pongs forever.
    pub(super) fn settled_over_halt<T>(
        &mut self,
        latch: HaltLatch,
        settled: Option<Result<T, RuntimeError>>,
        halted: Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        let Some(r) = settled else {
            return halted;
        };
        if halted.is_err() {
            self.cut = latch.cut;
            self.fault_trace = latch.fault_trace;
            self.fault_trace_mark = latch.fault_trace_mark;
            self.pending_exit = latch.pending_exit;
        }
        r
    }

    /// TICKET-195 — THE one writer of [`Cut::Delivered`]: another party's fault (a child's, or a
    /// job's) is about to unwind this party. Installs the faulting party's own trace with
    /// depth `usize::MAX`, so the capture in [`Vm::on_step_fault`] never replaces it
    /// with this party's frames. A cancel already latched keeps precedence (`halt_of`: cancel first).
    /// A party running a `defer` is never cut (as in [`Vm::cancel_suppressed`]): a fault a join
    /// inside the cleanup reduces is the cleanup's own, and supersedes the fault being unwound.
    /// On the root fiber the delivered fault is the invoke's own: `chezzi test` orders it by its
    /// delivery (first writer wins, so an earlier own fault keeps its place).
    pub(super) fn adopt_child_fault(&mut self, floor: Option<usize>, trace: Vec<TraceFrame>) {
        if self.is_cancelled() || self.in_defer() {
            return;
        }
        if self.on_root_fiber() {
            self.quiesce.stamp_own_fault();
        }
        self.cut = Some(Cut::Delivered { floor });
        self.write_fault_trace(trace, usize::MAX);
    }

    /// TICKET-208 — this party is cut by the run-wide job fault: no `recover` of its own catches
    /// it ([`Cut::RunFault`]), and the report carries the faulting job's frames.
    pub(super) fn adopt_run_fault(&mut self, trace: Vec<TraceFrame>) {
        self.cut = Some(Cut::RunFault);
        self.write_fault_trace(trace, usize::MAX);
    }

    /// TICKET-223 — `on_step_fault`'s end of a cleanup that met a halt (`e`, the `Err` of
    /// [`Vm::cleanup_halt`]): on a verdict it also drops the frames left above `base_level`
    /// without their `defer`s (DEC-152). TICKET-289: a hard halt (`--timeout`, `--max-heap`) a
    /// cleanup met unwinds them past every `recover` through [`Vm::unwind_halt`], which keeps the
    /// marker on what emerges.
    fn cleanup_met_halt(&mut self, base_level: usize, e: RuntimeError) -> Result<(), RuntimeError> {
        if self.deadlocked() {
            self.unwind_no_defer(base_level);
            return Err(e);
        }
        if escapes_recover(&e) {
            let report = e.is_skip || self.below_is_test(base_level);
            return self.unwind_halt(base_level, report, e);
        }
        Err(e)
    }

    /// TICKET-195 — is this party unwinding a cancel ([`Cut::Cancelled`])?
    pub(super) fn is_cancelled(&self) -> bool {
        matches!(self.cut, Some(Cut::Cancelled))
    }

    /// W7-57 — how the three CPU-side checkpoints ([`Vm::jump_checked`]'s loop back-edge,
    /// [`Vm::guarded`]'s native-HOF re-entry, [`Vm::frame_depth_guard`]'s function entry via
    /// [`Vm::call_halt`], TICKET-224) deliver a run-wide `os.exit`. These three are the only
    /// halts a spinning party ever reaches, and they need one thing the blocking rungs' bare
    /// [`Vm::run_exit_err`] does not give them:
    ///
    /// **A fiber that HOLDS a cancel flag unwinds as `Cancelled`, not as an exit.** Its unwind runs
    /// no `defer`: `Vm::has_next_deferred` reads the published exit before each pop. Ordering the publication (`request_exit` → `halt_all_scheds` → flag) does NOT
    /// achieve this and the claim that it did was wrong: an `Acquire` load orders only the reads that
    /// FOLLOW it, and both sites read cancel BEFORE exit, so `cancel == false` + `exit == true` is a
    /// legal interleaving. Measured as a nondeterministic `defer`: 2/8 runs, and one killed mid-body.
    /// Deciding it HERE, from the flag's mere presence, makes it deterministic instead.
    ///
    /// A party with NO flag at all still gets `pending_exit` + the `"exit"` sentinel: a top-level
    /// `main` (`cancel == None`, `cancel_outer` empty), which is precisely the shape that hung
    /// forever. An eager `Executor` job DOES hold one (its executor's `cancel` token), so it
    /// takes the cancel path — it still dies promptly, and its submitter's join reports the code.
    ///
    /// Nothing suppresses this rung (TICKET-213, owner decision 5): an exit cuts a running `defer`
    /// body, and it cuts an already-cancelled fiber too, which runs user code only inside a `defer`
    /// of its own unwind (keeping an `is_cancelled()` exemption hangs the exit on a spinning
    /// `defer`, measured). A job fault still waits for a `defer` to end: `run_halt_due` holds that.
    /// `pending()` — the `Mutex` cell, the authority — is confirmed before either arm, because the
    /// atomic is only a lock-free HINT and a `chezzi test` reset clears the cell.
    pub(super) fn exit_halt(&mut self, span: Span) -> Option<RuntimeError> {
        if !self.quiesce.run_halt_hint() || !self.run_halt_due() {
            return None;
        }
        if self.quiesce.pending().is_some() && self.cancel_flags().next().is_some() {
            self.cut = Some(Cut::Cancelled);
            return Some(self.err("cancelled".to_string(), span));
        }
        self.run_exit_err(span)
    }

    /// The cancel flags [`Vm::halt_requested`] reads: this fiber's own scope flag plus every ENCLOSING scope's
    /// (structured concurrency — an outer cancel cancels this one too; a nested nursery keeps its own
    /// flag for its own faults, and `cancel_outer` is normally empty).
    ///
    /// SINGLE SOURCE — [`Vm::wake_set`] (the N4 watch set) MUST stay exactly the flags the resume
    /// path re-reads, so both go through this + [`Vm::cancel_suppressed`] rather than hand-copying the
    /// set. (A watch that misses a flag ⇒ a cancel-wakeable demoted fiber is called a deadlock and its
    /// cleanup is truncated; a watch that misses a suppression ⇒ the veto never lifts and a genuine
    /// deadlock hangs silently.)
    pub(super) fn cancel_flags(&self) -> impl Iterator<Item = &Arc<AtomicBool>> {
        self.cancel.iter().chain(self.cancel_outer.iter())
    }

    /// The two suppressions of the cancel predicate — a tripped flag does NOT cancel this fiber while
    /// either holds, and neither can change while it is blocked in place.
    pub(super) fn cancel_suppressed(&self) -> bool {
        self.is_cancelled() || self.in_defer()
    }

    /// TICKET-188 — THE wake set of this party: the cancel flags [`Vm::halt_requested`] reads plus
    /// the flags of every nursery it owns, i.e. every flag whose trip may make it halt. EMPTY when
    /// nothing could cut it at all (`cancel_suppressed`: already unwinding, or inside a `defer`) — a
    /// party nothing can wake is exactly the one that IS a genuine deadlock. Every wait registration
    /// reads it: a demoted `Waiter` ([`Vm::block_enter`]) and a fiber's timer sleep (`TimerSleep`).
    pub(super) fn wake_set(&self) -> WakeSet {
        if self.cancel_suppressed() {
            return WakeSet::default();
        }
        WakeSet {
            cancel: self.cancel_flags().cloned().collect(),
            owned: self.owned_nurseries().map(|o| OwnedScope::of(&o)).collect(),
        }
    }

    /// The cancel-flag chain a nursery CREATED FROM THIS VM must inherit: the scopes enclosing it, i.e.
    /// this VM's own scope flag appended to its own ancestors. Empty at the top level.
    ///
    /// …and EMPTY inside a `defer` ([`Vm::in_defer`]): a `parallel`/`spawn` opened by a cancelled task's
    /// CLEANUP is the cleanup's own work and must not inherit the already-tripped enclosing flag, or its
    /// children die at their first checkpoint and the cleanup is silently truncated through the back
    /// door. The `in_defer` suppression that makes a defer uncancellable is this task's and does NOT
    /// reach a child task (a fiber with no drain of its own), so the severance has
    /// to happen HERE, where the child's flag chain is built. The defer's OWN nursery still gets a
    /// fresh flag, so it can cancel its own children.
    /// `Op::EnterNursery` — outlined from the dispatch `match` deliberately.
    ///
    /// §2c1 grew this arm from three lines to a page, and `run_until`'s hot loop pays for every arm's
    /// code size whether or not the program ever reaches it: `benches/loop.chz` executes no nursery
    /// opcode at all and still measured **+3.1%** with the arm inline (1437 → 1481 ms, medians of 80
    /// runs, minima non-overlapping), the same shape `W7-57` measured at +4.5% on this same bench.
    /// `#[inline(never)]` keeps the arm one call instruction.
    #[inline(never)]
    pub(super) fn op_enter_nursery(&mut self, span: Span) {
        // TICKET-299 — capture this parallel body's defer floor so every exit but fall-through
        // can run the body's defers before the nursery reclaim (`Vm::leave_level`, `nursery_defer_floors`).
        let floor = self
            .frames
            .last()
            .map(|f| LevelFloor {
                defers: f.deferred.len(),
                markers: f.defer_markers.len(),
            })
            .unwrap_or(LevelFloor {
                defers: 0,
                markers: 0,
            });
        self.nursery_defer_floors.push(floor);
        self.nursery_spans.push(span);
        // §2c1 — EVERY nursery on the M:N engine activates an EAGER sched NOW, so a `spawn`
        // in the body injects a LIVE fiber that runs concurrently with the rest of the body.
        // That is Go's `go f()`: the task starts at the `spawn`, and the join keeps its own
        // (orthogonal) job of guaranteeing COMPLETION by the barrier (`docs/reference/concurrency/01-model.md` §4).
        //
        // A nursery never builds a private sched:
        // at EVERY worker count it registers a scope on the fiber's OWN sched
        // (`activate_fiber_owned_nursery`), its tasks start at the `spawn` on that sched's
        // existing workers, adding no thread, and the owner PARKS at its join (`Disp::JoinPark`,
        // `MnSched::park_join`), releasing its worker until the family completes (TICKET-103).
        // That is Go's `gopark` releasing the P. TICKET-131 removed the worker-count clause that
        // gave such a nursery a private sched with a BLOCKING join at T>=2: that join held the
        // outer sched's only runner while a sibling stayed queued, so two recoverers fanning in
        // to an open body hung (W13-6). The clause could only go once an escape out of a
        // fiber-owned nursery parked instead of waiting inline (TICKET-132), because the inline
        // wait popped its own ancestor. Do not restore the clause, and do not add a replacement
        // worker for a joiner that can park (TICKET-125 and TICKET-127 false-faulted `i6n2` at
        // T=4); a joiner inside a native callback cannot park and hands its slot over in
        // `Vm::joiner_shell` (TICKET-245). Cost: while the OUTER body is open, these tasks share the outer sched's
        // runners (W13-27). Every party that runs code is a fiber on a
        // worker shell (`Vm::run_root`), main included, so this is every nursery.
        let scope = self.activate_fiber_owned_nursery(span);
        self.eager_scheds.push(scope);
    }

    pub(super) fn scope_ancestors(&self) -> Vec<Arc<AtomicBool>> {
        if self.in_defer() {
            return Vec::new();
        }
        let mut a = self.cancel_outer.clone();
        if let Some(c) = &self.cancel {
            a.push(Arc::clone(c));
        }
        // …and the flags of every nursery this party has open, outermost first. §2c1: on `main` there
        // is no fiber, so `cancel`/`cancel_outer` are empty and a nested scope would observe no
        // ancestor at all. TICKET-188: a child fault in an enclosing nursery of the SAME owner cancels
        // the inner nursery's tasks, so an owner parked at an inner join is freed (CPython
        // `TaskGroup` cancels the body, which cancels the inner group). An `Executor` created outside
        // an eager job inherits nothing (`creator_cancel` in `Op::NewExecutor`); an owner in its
        // `shutdown()` is cut by its own halt read in `join_daemons`. This used to be a
        // second walk, `nursery_ancestors`, read by only the eager-nursery seams.
        a.extend(self.owned_nurseries().map(|o| Arc::clone(o.flag)));
        a
    }

    pub(super) fn push(&mut self, v: Value) {
        self.stack.push(v);
    }

    pub(super) fn pop(&mut self) -> Value {
        self.stack.pop().expect("operand stack underflow")
    }
}

/// `frames` as a proto and the call site that entered it, innermost first, skipping
/// module-toplevel frames: a live trace ([`Vm::raw_frames`]) or a parked fiber's
/// ([`SchedCore::record_deadlocked`]).
pub(super) fn raw_frames(frames: &[CallFrame]) -> Vec<(ProtoId, Span)> {
    frames
        .iter()
        .rev()
        .filter(|f| !f.is_toplevel && !is_trampoline(f.proto))
        .map(|f| (f.proto, f.call_span))
        .collect()
}

/// Is `proto` one the VM owns (the defer drain's, a native loop's step), which no trace names?
pub(super) fn is_trampoline(proto: ProtoId) -> bool {
    proto == DRAIN_PROTO || proto == call::STEP_PROTO
}
