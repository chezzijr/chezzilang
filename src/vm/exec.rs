// vm::exec — split out of vm/mod.rs. `super::*` == the `vm` module.
// VM core: construction, frames, generators, run/run_until/step dispatch.

use super::block::Cut;
use super::*;

/// A plain runtime fault: no assert, cap, timeout, deadlock or panic flag. Behind [`Vm::err`].
pub(super) fn plain_err(message: String, span: Span) -> RuntimeError {
    RuntimeError {
        message,
        span,
        is_assert: false,
        is_over_memory: false,
        is_timed_out: false,
        is_panic: false,
    }
}

/// TICKET-286 — the one `--timeout` hard halt: its text and its `timed_out` marker. The Vm rungs
/// ([`Vm::deadline_halt`], the back-edge sample, the socket resume) and the sched-side offloaded
/// sleep (`sleep_halt`) build it here.
pub(super) fn timed_out_err(timeout_ms: u64, span: Span) -> RuntimeError {
    plain_err(format!("test exceeded --timeout ({timeout_ms}ms)"), span).timed_out()
}

/// `chezzi test --max-heap`: the abort's fault, the one copy of its message. A trip builds it
/// through [`super::quiesce::QuiesceState::over_memory_trip`], which also takes its stamp; a join's
/// backlog conversion builds it here, and its publish takes the stamp.
pub(super) fn over_memory_err(cap: usize, span: Span) -> RuntimeError {
    plain_err(format!("test exceeded --max-heap ({cap} bytes)"), span).over_memory()
}

/// Behind [`Vm::depth_exceeded_err`]; the one copy of the message.
pub(super) fn depth_exceeded(span: Span) -> RuntimeError {
    plain_err(
        format!(
            "maximum structural depth ({MAX_STRUCTURAL_DEPTH}) exceeded (cyclic data structure?)"
        ),
        span,
    )
}

/// `chezzi test`: a fault list first to last by stamp, the invoke's own copy first on a tie. Only
/// over-memory copies share a stamp ([`super::quiesce::QuiesceState::seq_of`]); the row drops the
/// repeat (the runner's `RowFaults`).
fn in_order(faults: &mut [Sourced]) {
    faults.sort_by_key(|f| (f.seq, f.source != FaultSource::Own));
}

impl Vm {
    /// The stdout sink. DEFAULT (`host.stream == false`) = append to the captured `out` buffer:
    /// byte-identical to what every test helper and embedder has always seen. STREAM (`chezzi run`
    /// only) = hand the whole `print` to the stdout writer thread
    /// ([`stream`]), which turns it into ONE `write_all` on the real handle: output appears when it
    /// happens, a `print` is line-atomic across tasks, and the fiber NEVER blocks in `write(2)` (a
    /// stalled reader must not pin a core worker — the D5 invariant).
    ///
    /// If stdout has DIED (a closed reader, a full disk), the writer thread has marked it and dropped
    /// the bytes. Writing is then a NO-OP: `emit_out` never touches control flow. The halt is raised
    /// separately, at the print SITE, by [`Vm::print_halt`].
    ///
    /// It MUST NOT signal the death through `pending_exit`: that is the `std.os.exit` channel, and it
    /// OUTRANKS a fault everywhere (`run_file_with_entry` returns `Ok(())` + the code and DISCARDS the
    /// `Err`; `classify_mn_outcome` ranks `Exit` above `Fault` at the join). Routing a dead pipe
    /// through it turned a genuinely FAULTING run into a silent `exit 0`: `chezzi run x.chz | head -1`
    /// on a program that then indexes out of bounds reported SUCCESS with no trace — a red CI going
    /// green. A dead stdout is not an exit request, so it does not borrow the exit channel.
    pub(super) fn emit_out(&mut self, s: &str) {
        self.emit_out_bytes(s.as_bytes());
    }

    /// The byte-level stdout sink [`Vm::emit_out`] delegates to — same contract, no UTF-8 hop.
    /// `Writer.write_bytes` on an `io.stdout()` backing lands here so `b"\xff\xfe"` reaches the real
    /// handle unchanged (W6-9: it used to be decoded with `from_utf8_lossy` and emit two U+FFFD).
    /// The buffered sink is a `Vec<u8>` for the same reason; it decodes ONCE, at the Rust capture
    /// boundary ([`Vm::take_out`] and the `run_*` helpers) — never where a comparison is made (a
    /// lossy decode is not injective, so it would blind the CPython differential and the
    /// two-worker-count `tests/chz` gate, the surviving accidental-divergence detectors).
    pub(super) fn emit_out_bytes(&mut self, b: &[u8]) {
        if self.host.stream {
            // `write_out` counts the write itself, so `invoke_native` can ask "did THIS native emit
            // to stdout" — see [`Vm::stdout_writes`]. Only the streamed branch: off the CLI path
            // `print_halt` is inert anyway, so a buffered write has nothing to gate.
            stream::write_out(self, b);
        } else {
            self.keep_output(b, &[]);
        }
    }

    /// Append to this task's buffered streams. A daemon's are its group's ([`Vm::daemon_streams`]).
    pub(super) fn keep_output(&mut self, out: &[u8], stderr: &[u8]) {
        if let Some(group) = &self.daemon_streams {
            let mut group = group.lock().unwrap_or_else(|e| e.into_inner());
            group.kept.out.extend_from_slice(out);
            group.kept.stderr.extend_from_slice(stderr);
            self.stdout_writes += 1;
        } else {
            self.out.extend_from_slice(out);
            self.stderr.extend_from_slice(stderr);
        }
    }

    /// The fault to raise at a print site once the streamed stdout is dead — an ORDINARY recoverable
    /// `RuntimeError`, which is what composes correctly with everything the exit channel broke: it
    /// unwinds through defers, can be caught by `recover`, loses to nothing at a cross-task join, and
    /// exits NON-ZERO with a trace on stderr (still live — `| head` closes only stdout). Python raises
    /// `BrokenPipeError` here for the same reason. Without a halt at all, `chezzi run x.chz | head -1`
    /// would spin forever on a dead pipe: Rust ignores SIGPIPE, and restoring it process-wide would
    /// break `std.net`'s EPIPE-as-an-error contract. (Note the "process-wide": Go scopes SIGPIPE by
    /// FD — fd 1/2 signal, every other fd returns `EPIPE` — and so has both. See the safe-direction
    /// observation under `gaps.md` W7-5e. Not ruled out, just not what we do: an in-VM fault composes
    /// with `defer`/`recover`/task joins in ways a signal cannot, and `chezzi` is also library code.)
    ///
    /// ponytail: a defer that prints while a REAL fault is unwinding raises this fault too, so its
    /// message replaces the original's (the run still exits non-zero, with a trace — only the message
    /// names the pipe instead of the first cause). Threading an `in_unwind` flag through the unwind
    /// path would preserve it; not worth it until someone is actually confused by it.
    pub(super) fn print_halt(&self, span: Span) -> Option<RuntimeError> {
        if !self.host.stream {
            return self.daemon_output_halt(span);
        }
        stream::out_dead_reason().map(|why| RuntimeError {
            message: why,
            span,
            is_assert: false,
            is_over_memory: false,
            is_timed_out: false,
            is_panic: false,
        })
    }

    /// The `--max-heap` abort of a print into a daemon group's buffer that alone is over the cap. No
    /// join sees that buffer until the group ends, so the printer looks. Not after an abort, of the
    /// invoke or of this buffer: a `defer` that prints while the abort unwinds runs on.
    fn daemon_output_halt(&self, span: Span) -> Option<RuntimeError> {
        let cap = self.heap.mem_cap();
        let group = self.daemon_streams.as_ref().filter(|_| cap != 0)?;
        let mut g = group.lock().unwrap_or_else(|e| e.into_inner());
        let over = g.kept.out.len() + g.kept.stderr.len() > cap;
        if !over || g.tripped || self.quiesce.over_memory_tripped() {
            return None;
        }
        g.tripped = true;
        Some(self.quiesce.over_memory_trip(cap, span))
    }

    /// The stderr sink — same contract as [`Vm::emit_out`], on a SEPARATE writer + lock (so a task's
    /// `print` and `eprint` can reorder relative to each other, exactly like Python's).
    pub(super) fn emit_err(&mut self, s: &str) {
        self.emit_err_bytes(s.as_bytes());
    }

    /// The byte-level stderr sink — the twin of [`Vm::emit_out_bytes`] (W6-9).
    pub(super) fn emit_err_bytes(&mut self, b: &[u8]) {
        if self.host.stream {
            stream::write_err(b);
        } else {
            self.keep_output(&[], b);
        }
    }

    /// A root `Vm`: it makes its run's heap core. Every other `Vm` of the run is built by
    /// [`Vm::spawn_worker`], on a handle of that core.
    pub(super) fn new(program: Arc<Program>) -> Self {
        // One table per run, made before any worker can be spawned so `spawn_worker` always has
        // the same `Arc` to clone. It is created even when `CHEZZI_JIT=0`: the runtime switch then
        // skips every scan and compiled call, so the table stays empty and unused.
        #[cfg(feature = "jit")]
        let jit_shared = Some(Arc::new(jit::SharedJit::new(
            Arc::clone(&program),
            jit_heat::hot_from_env(),
        )));
        let vm = Vm::with_heap(program, Heap::new());
        #[cfg(feature = "jit")]
        let mut vm = vm;
        #[cfg(feature = "jit")]
        {
            vm.jit_shared = jit_shared;
        }
        vm
    }

    /// Whether this `Vm`'s run has exactly one runner slot. ONE owner of that answer for the JIT's
    /// budget charge: the process-wide count, plus the `ONE_WORKER_ROOT` flag that `run_root` itself
    /// uses to size the root sched.
    #[cfg(feature = "jit")]
    fn jit_one_runner() -> bool {
        if super::ONE_WORKER_ROOT.with(std::cell::Cell::get) {
            return true;
        }
        super::worker_count() == 1
    }

    /// A `Vm` over the heap handle `heap`.
    pub(super) fn with_heap(program: Arc<Program>, heap: Heap) -> Self {
        let field_ic = vec![IcCell::EMPTY; program.field_ic_sites as usize];
        let method_ic = vec![MethodIcSite::EMPTY; program.method_ic_sites as usize];
        // M19 Tier-2 quickening: prefix-sum the per-proto code lengths into `quicken_base`, and size
        // `quicken` to the program's total instruction count (one Q_COLD cell per site). Cheap — one
        // pass at startup, which has ~11× headroom vs CPython.
        let mut quicken_base = Vec::with_capacity(program.protos.len());
        let mut acc: u32 = 0;
        for p in &program.protos {
            quicken_base.push(acc);
            acc += p.code.len() as u32;
        }
        let quicken = vec![Q_COLD; acc as usize];
        let module_objs = Arc::new(super::module_table::ModuleTable::new(program.modules.len()));
        // The feature is the compile-time switch; `CHEZZI_JIT=0` is the one runtime override, for
        // the parity harness and a user who wants the interpreter on a feature build. Unset (or
        // any other value) keeps the JIT on.
        #[cfg(feature = "jit")]
        let jit_enabled = match std::env::var("CHEZZI_JIT") {
            Ok(v) => v != "0",
            Err(_) => true,
        };
        Vm {
            program,
            heap,
            stack: Vec::new(),
            frames: Vec::new(),
            out: Vec::new(),
            stderr: Vec::new(),
            daemon_streams: None,
            host: crate::native::HostConfig::default(),
            call_depth: 0,
            module_objs,
            str_intern: fxhash::FxHashMap::default(),
            char_strs: Arc::default(),
            fn_values: Arc::default(),
            callback_roots: Arc::default(),
            callback_pins: Arc::default(),
            field_ic,
            method_ic,
            #[cfg(feature = "jit")]
            jit_enabled,
            #[cfg(feature = "jit")]
            jit: None,
            #[cfg(feature = "jit")]
            jit_shared: None,
            #[cfg(feature = "jit")]
            jit_runs: Arc::default(),
            #[cfg(feature = "jit")]
            jit_bails: Arc::default(),
            #[cfg(feature = "jit")]
            jit_halt: None,
            #[cfg(feature = "jit")]
            jit_collected: false,
            #[cfg(feature = "jit")]
            jit_run: jit_poll::JitRun::default(),
            #[cfg(feature = "jit")]
            jit_resume_ip: 0,
            #[cfg(feature = "jit")]
            jit_yield_frames: Vec::new(),
            #[cfg(feature = "jit")]
            jit_nest: 0,
            #[cfg(feature = "jit")]
            jit_saved_args: Vec::new(),
            #[cfg(feature = "jit")]
            jit_one_runner: Self::jit_one_runner(),
            #[cfg(test)]
            method_entry_calls: Arc::default(),
            #[cfg(test)]
            inline_method_calls: Arc::default(),
            quicken,
            quicken_base,
            cur_base: 0,
            handlers: Vec::new(),
            pending_exit: None,
            exit_origin: false,
            fault_trace: None,
            fault_trace_mark: TraceMark::default(),
            task: deadlock::TaskPath::default(),
            gc_stress: gc_door::gc_stress_env(),
            eager_scheds: Vec::new(),
            fiber_scope: None,
            nursery_defer_floors: Vec::new(),
            nursery_spans: Vec::new(),
            daemons: DaemonGroup::default(),
            sched_registry: Arc::new(Mutex::new(Vec::new())), // W7-56
            root_registry: RootRegistry::default(),           // M1.4
            gc_coord: Arc::new(gc_coord::GcCoord::new()),     // M1.5
            attached: None,
            detached: None,
            suspend: None,
            join_suspend: None,
            wait_suspend: None,
            send_suspend: None,
            guard_suspend: None,
            daemon_join_suspend: None,
            park_site: None,
            timer_wait: None,
            wait_site: None,
            pending: None,
            fault_park: None,
            offload: None,
            poll_park: None,
            pending_connect: None,
            held_guards: Vec::new(),
            guard_ticket: None,
            held_gens: Vec::new(),
            poll_timed_out: false,
            poll_deadline: None,
            poll_partial: None,
            poll_written: None,
            native_reentry: 0,
            guard_token: fresh_guard_token(),
            walk_base: 0,
            eq_hook_off: false,
            stdout_writes: 0,
            reds: 0,          // D3 — set to CONTEXT_REDS per schedule-in (run_one_fiber)
            yield_now: false, // D3
            gen_spare: None,
            repr_active: Vec::new(),
            wid: 0,         // D5 owe #3 (Path C) — set in mn_worker_loop
            demoted: false, // D5 owe #3 (Path C)
            guest_of: None,
            extern_spare: None,
            run_permit: None,
            cancel: None,
            cancel_outer: Vec::new(),
            cut: None,
            cancel_unwind_faulted: false,
            quiesce: Arc::new(crate::vm::quiesce::QuiesceState::default()),
            timeout_ms: 0,
            deadline: None,
            fuel: None,
            back_edge_tick: 0,
            deferring: 0,
            drains: Vec::new(),
            unwound: false,
            mn: None,
        }
    }

    pub(super) fn err(&self, message: String, span: Span) -> RuntimeError {
        plain_err(message, span)
    }

    /// The shared recoverable fault raised by every structural walker when recursion exceeds
    /// [`MAX_STRUCTURAL_DEPTH`] (cyclic data). Single source of truth for the message so it stays in
    /// sync with the constant; callers pass their own span.
    pub(super) fn depth_exceeded_err(&self, span: Span) -> RuntimeError {
        depth_exceeded(span)
    }

    /// M1.6 — a task switch: [`Vm::swap_ctx`] plus the task's output stream. A task owns its
    /// `out` / `stderr` (Decision F), so only a task switch moves them; a box call runs in its
    /// caller's stream and swaps with `swap_ctx` alone.
    pub(super) fn swap_task(&mut self, ctx: &mut FiberCtx) {
        self.swap_ctx(ctx);
        std::mem::swap(&mut self.out, &mut ctx.out);
        std::mem::swap(&mut self.stderr, &mut ctx.stderr);
        std::mem::swap(&mut self.daemon_streams, &mut ctx.daemon_streams);
        std::mem::swap(&mut self.task, &mut ctx.task);
    }

    /// Swap the live per-execution `Vm` fields with `ctx` (B1). Used by the nursery scheduler to
    /// schedule a fiber in (its saved context becomes live) or out (the running context is parked
    /// back into the fiber), and by a box call. The fields [`FiberCtx`] holds, except the output
    /// stream ([`Vm::swap_task`]) and `start` — `pending_exit` stays global.
    pub(super) fn swap_ctx(&mut self, ctx: &mut FiberCtx) {
        // M1.7 — the handle's `write` record names an object of the context that leaves: settle
        // it now. The context can resume on another shell (or a box on another caller's thread)
        // and write that object while this handle would read it.
        self.heap.settle_pending_mut();
        std::mem::swap(&mut self.frames, &mut ctx.frames);
        std::mem::swap(&mut self.stack, &mut ctx.stack);
        std::mem::swap(&mut self.call_depth, &mut ctx.call_depth);
        std::mem::swap(&mut self.cur_base, &mut ctx.cur_base);
        std::mem::swap(&mut self.handlers, &mut ctx.handlers);
        std::mem::swap(
            &mut self.nursery_defer_floors,
            &mut ctx.nursery_defer_floors,
        );
        std::mem::swap(&mut self.nursery_spans, &mut ctx.nursery_spans);
        std::mem::swap(&mut self.eager_scheds, &mut ctx.eager_scheds);
        std::mem::swap(&mut self.fault_trace, &mut ctx.fault_trace);
        std::mem::swap(&mut self.fault_trace_mark, &mut ctx.fault_trace_mark);
        // The task's guard identity and the guards it holds: a task parked in a box closure keeps
        // them. A context gets its token on its first swap-in.
        if ctx.guard_token == 0 {
            ctx.guard_token = fresh_guard_token();
        }
        std::mem::swap(&mut self.guard_token, &mut ctx.guard_token);
        std::mem::swap(&mut self.held_guards, &mut ctx.held_guards);
        std::mem::swap(&mut self.guard_ticket, &mut ctx.guard_ticket);
        std::mem::swap(&mut self.held_gens, &mut ctx.held_gens);
        std::mem::swap(&mut self.drains, &mut ctx.drains);
        std::mem::swap(&mut self.walk_base, &mut ctx.walk_base);
        std::mem::swap(&mut self.repr_active, &mut ctx.repr_active);
        // stdin is NOT swapped: it is ONE source every task shares (Go/Python) — see `Stdin` and
        // `spawn_worker`, which hands the M:N worker the same shared handle.
        //
        // M3.1 — `module_objs` is not swapped: every context holds the run's one module table.
        // D2b — a context that owns its side state swaps it here: each field below belongs to ONE
        // fiber (or one box context), so a shell that runs many in turn must not leave it behind
        // for the next. A context that does not own side state aliases the shell's.
        if ctx.owns_side {
            std::mem::swap(&mut self.daemons, &mut ctx.daemons);
            // M19 Phase 3 — the fiber's intern cache travels with its fiber.
            std::mem::swap(&mut self.str_intern, &mut ctx.str_intern);
            // D6b — a mid-flight `connect` parked on writability swaps WITH its fiber (it owns the
            // connecting fd that the netpoller is watching; it must not be left on the shell where the
            // next fiber would inherit or drop it).
            std::mem::swap(&mut self.pending_connect, &mut ctx.pending_connect);
            // D6c — a socket timeout marker set by the poll thread (on the detached fiber's ctx) swaps
            // in here so the resumed socket op sees it at entry. M:N-only, like `pending_connect`.
            std::mem::swap(&mut self.poll_timed_out, ctx.poll_timed_out.get_mut());
            // B1 — the in-flight `read`'s latched deadline belongs to the parked fiber's op (which
            // re-executes on wake), so it swaps with the fiber exactly like `poll_timed_out`.
            std::mem::swap(&mut self.poll_deadline, &mut ctx.poll_deadline);
            // N3(a) — the taken-partial flag is set BEFORE the park and consulted at the re-entry, so
            // it must travel with the fiber exactly like `poll_deadline`.
            std::mem::swap(&mut self.poll_partial, &mut ctx.poll_partial);
            std::mem::swap(&mut self.poll_written, &mut ctx.poll_written);
        }
    }

    /// B1 / D3 — the running fiber paused mid-flight and its frames stay live to replay on resume:
    /// either a blocking `recv` parked it (`suspend`) or it exhausted its D3 reduction budget
    /// (`yield_now`). Both unwind every nested `run_until` / call site the SAME way — propagate up
    /// WITHOUT popping a result or pushing a sentinel — so every "callee paused" gate tests this, not
    /// `suspend` alone. (`yield_now` is only ever set under the M:N engine — the safepoint gates it on
    /// `mn.is_some()` — so a run with no M:N scheduler, where it is always false, is unchanged by
    /// construction.)
    pub(super) fn paused(&self) -> bool {
        self.suspend.is_some()
            || self.join_suspend.is_some()
            || self.wait_suspend.is_some()
            || self.send_suspend.is_some()
            || self.guard_suspend.is_some()
            || self.daemon_join_suspend.is_some()
            || self.yield_now
            || self.offload.is_some()
            || self.poll_park.is_some()
    }

    /// Run `f` with the native-reentry guard raised (B1). A blocking `recv` reached while the guard
    /// is up cannot park (its caller's loop/recursion state lives on the Rust stack, not in a
    /// [`Fiber`]), so it demotes instead of suspending (`BlockCtx::Reentered`).
    ///
    /// `guarded` is the back-edge of a native LOOP: one call per element (the Rust-stack `defer`
    /// drain), so it runs [`Vm::guarded_checkpoint`] before [`Vm::reentered`]. A native that calls
    /// user code once uses `reentered` (TICKET-194).
    pub(super) fn guarded<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        self.guarded_checkpoint()?;
        self.reentered(f)
    }

    /// TICKET-194 — THE re-entry bracket: raises `native_reentry` around `f`, with no cancellation
    /// checkpoint. A native that calls user code ONCE (a probe hook, an `Inline` native callee,
    /// an FFI callback) enters it here: that call does not wait, so it is not a
    /// cancellation point (owner decision: only a wait or a loop back-edge is one). The callee's own back-edges
    /// and waits still cut it. A run-wide halt still lands at the hook's frame push
    /// ([`Vm::call_halt`], TICKET-224).
    pub(super) fn reentered<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        self.native_reentry += 1;
        // The guard counter MUST return to its entry value on every exit path, including an unwind:
        // it gates park-vs-demote for all blocking concurrency ops, and a re-entered FFI callback's
        // Rust panic is caught one frame up (`callback_trampoline`'s `catch_unwind`) and re-raised as
        // a recoverable error — so a plain `-= 1` after `f(self)` would be skipped on panic and leak
        // the counter at +1 for the VM's lifetime. A `Drop`-based guard can't be used here (it would
        // alias `self` across `f(self)`), so catch the unwind, decrement, then resume it unchanged.
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| f(self)));
        self.native_reentry -= 1;
        match r {
            Ok(v) => v,
            // A panic out of a bracketed wait left the permit released, and an FFI trampoline above
            // may resume Chezzi code; a no-op when ungated or already holding.
            #[rustfmt::skip]
            Err(payload) => { self.width_acquire(); std::panic::resume_unwind(payload) }
        }
    }

    /// [`Vm::reentered`], plus: run `f` with [`Vm::walk_base`] set to `base`, the structural depth the
    /// ENCLOSING native walk had already consumed. Every FAULTING `MAX_STRUCTURAL_DEPTH` guard tests
    /// `walk_base + depth` (the two DEGRADING ones — the map/set key-store pair — deliberately do
    /// not; see [`MAX_STRUCTURAL_DEPTH`]), so a chain of nested `eq`/`str` hooks shares ONE 10 000 allowance instead
    /// of each re-entry restarting at 0 — without this, hook-nesting depth × per-hook walk depth is
    /// unbounded and the process dies by host stack overflow (uncatchable, rc=134).
    ///
    /// The `catch_unwind` is load-bearing, not decoration: `reentered` catches the unwind, decrements
    /// `native_reentry`, and **resumes the unwind from inside itself**, so any `self.walk_base =
    /// saved` written AFTER the `reentered(...)` call would be skipped on a panic. Panics really do
    /// traverse this seam — `callback_trampoline`'s `catch_unwind` converts an FFI-callback panic
    /// into a recoverable error, and `run_one_fiber`'s turns a worker panic into `Disp::Finish` and
    /// keeps the shell `Vm` alive for the next fiber. A leaked `walk_base` on a shell would make
    /// every later fiber's `==`/`str` fault spuriously.
    ///
    /// Three exit paths, one assignment: `Ok` restores, `Err` restores (it rides inside `r`, not the
    /// unwind), a panic restores before the re-raise.
    pub(super) fn guarded_walk<T>(
        &mut self,
        base: usize,
        f: impl FnOnce(&mut Self) -> Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        let saved = std::mem::replace(&mut self.walk_base, base);
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.reentered(f)));
        self.walk_base = saved;
        match r {
            Ok(v) => v,
            Err(payload) => std::panic::resume_unwind(payload),
        }
    }

    /// The throttled `--timeout` clock read for [`Vm::guarded_checkpoint`]'s deadline rung, kept
    /// OUT OF LINE — the one perf-sensitive thing about this whole rung.
    ///
    /// `#[cold] #[inline(never)]` is load-bearing and was arrived at by measurement, not taste.
    /// Written inline in `guarded_checkpoint` the rung cost **+4.5 % on `benches/chz/loop.chz`
    /// (1.451 s → 1.517 s), a bench that never calls `guarded` at all** — pure code-layout
    /// perturbation, reproducible across 20-run A/Bs and isolated by deleting only these lines.
    /// Moving the rungs out of the generic `guarded` body did NOT help (1.520 s); pushing this block
    /// out of line did: 1.446 s, level with the 1.450 s of the same build without the rung.
    /// If this is ever inlined back, re-run `hyperfine` on `loop` before believing it is free.
    ///
    /// TICKET-155 — the 1-in-1024 sample is now SHARED with the owner rung (`MnSched::scope_fault`
    /// takes the sched lock, so that rung cannot run per element either). The caller ticks whenever
    /// `--timeout` is set OR a nursery is open on this fiber, so the `deadline.is_some()` test lives
    /// here now. Returns whether this call landed on the sample.
    #[cold]
    #[inline(never)]
    fn hof_sampled_tick(&mut self) -> Result<bool, RuntimeError> {
        self.back_edge_tick = self.back_edge_tick.wrapping_add(1);
        if !self.back_edge_tick.is_multiple_of(1024) {
            return Ok(false);
        }
        if self.deadline.is_some()
            && let Some(fr) = self.frames.last()
        {
            let span = fr.call_span;
            self.deadline_halt(span)?;
        }
        Ok(true)
    }

    /// The three halt rungs [`Vm::guarded`] runs before re-entering user code — `--timeout`, then
    /// cancel, then a run-wide `os.exit`, the same order `jump_checked` uses.
    ///
    /// Non-generic and out of line: `guarded` is generic over its callback, so its body is
    /// monomorphized at every call site and these rungs would be duplicated into all of them.
    #[inline(never)]
    pub(super) fn guarded_checkpoint(&mut self) -> Result<(), RuntimeError> {
        // CANCELLATION CHECKPOINT — a native LOOP that re-enters user code per element drives it
        // from a RUST loop (`list.map`/`filter`/`fold`, `sort`'s comparator, an `Executor` handler:
        // `for e in .. { self.guarded(|vm| vm.invoke_value(f, ..))? }`, call.rs). A single-call
        // re-entry (an operator or protocol hook, a generator resume, `update`) uses `reentered`
        // and is not a checkpoint (TICKET-194). That Rust
        // loop emits no `Op::Jump`, so `jump_checked`'s back-edge never fires inside it and a
        // straight-line callback body has no back-edge of its own — a cancelled task would burn every
        // remaining element (with its prints / `Shared` writes / fs writes) to completion. The
        // per-element re-entry IS this loop's back-edge, so it is where the cancel is delivered; the
        // `?` on `guarded` aborts the native loop, exactly as the old every-instruction check did via
        // the callback's nested `run_until`. A synchronous (hard-halt) DEFERRED call also runs through
        // `guarded` (`run_one_deferred`) — `halt_requested` is `None` while `in_defer()`, so the defer body
        // itself is never killed here (that bug swallowed the LIFO-first defer of any task that
        // returned normally / faulted on its own under a tripped scope flag).
        // `chezzi test --timeout` — FIRST, because a wall-clock cap outranks both cancel and exit
        // (W7-18/W7-17), which is the rung order `jump_checked` uses. Without it this checkpoint was
        // asymmetric with that one: `--timeout=500` killed a plain loop at 505 ms but let the same work
        // written as `xs.map(..).fold(..)` run to 1985 ms and report **PASS**. A cap that green-lights a
        // test which blew through it by 4× is worse than a cap that is merely late — it teaches
        // distrust of every green run.
        //
        // **Not** suppressed while `in_defer()`, unlike the cancel and exit rungs below — matching
        // `jump_checked`'s deadline rung exactly. A cap a `defer` can outrun is the same hole one rung
        // down, and `--timeout` is the backstop those two suppressions are allowed to lean on.
        //
        // This fn runs per ELEMENT of every `map`/`filter`/`fold`/`sort_by`, so the tick + clock read
        // live in the out-of-line [`Vm::hof_sampled_tick`] (see it — the placement is measured, not
        // stylistic) and are throttled 1/1024 on the shared `back_edge_tick`. The `deadline.is_some()`
        // gate is checked BEFORE the call, so a run with the cap off — the common case, and every
        // `chezzi run` — neither ticks nor reads the clock, same as `jump_checked`. `deadline_halt`
        // produces the `.timed_out()`-marked error the runner reports as `TIMED-OUT`, rather than
        // re-deriving the message here.
        //
        // TICKET-155: the tick also runs while a nursery is open on this fiber (`eager_scheds` is
        // non-empty), for the width yield at the bottom. (The owner-fault rung that first rode this
        // sample is now the `take_halt` below, TICKET-188.) A program with no `parallel` and no cap
        // still neither ticks nor takes a lock.
        let sampled = if self.deadline.is_some() || self.owns_nursery() {
            self.hof_sampled_tick()?
        } else {
            false
        };
        // TICKET-188 — a cancel, or a child fault of a nursery this party owns: one predicate. The
        // owned half rides the 1-in-1024 sample (see `halt_read`); the cancel half runs every time.
        if let Some(fr) = self.frames.last() {
            let span = fr.call_span;
            if let Some(e) = self.take_halt_at(span, sampled) {
                return Err(e);
            }
        }
        // gaps.md W7-57 — the run-wide `os.exit` rung, BELOW cancel exactly as in `jump_checked`. The
        // per-element re-entry is this Rust loop's only back-edge, so without it a party with no
        // applicable cancel flag — a top-level `main`, an eager `Executor` job — runs the whole HOF to
        // completion after the exit. Measured on the release binary: `range(0, 10_000_000).map(f)
        // .fold(0, g)` on `main` beside a job exiting at 50 ms ran the full 2154 ms AND printed its
        // completion line, versus Go's immediate `os.Exit`.
        //
        // (`--timeout` had the identical gap at this checkpoint and is closed by the rung ABOVE — the
        // two were found together and are fixed together; see it for why it is first and unthrottled by
        // `in_defer()`.)
        //
        // [`Vm::exit_halt`], not `run_exit_err`: it sends a fiber that holds a cancel flag down the
        // `Cancelled` path. An exit is delivered inside a `defer` body too (TICKET-213); a job
        // fault is not.
        if self.quiesce.run_halt_hint()
            && let Some(fr) = self.frames.last()
        {
            let span = fr.call_span;
            if let Some(e) = self.exit_halt(span) {
                return Err(e);
            }
        }
        Ok(())
    }

    // ----- experimental generators (VM-only) -----

    /// Allocate a not-yet-started generator object over a generator proto + its call args. Calling a
    /// `yield`-ing function lands here instead of running the body (see `do_call`/`invoke_value`).
    pub(super) fn alloc_generator(
        &mut self,
        proto: ProtoId,
        home: GcRef,
        closure: Option<GcRef>,
        args: Vec<Value>,
    ) -> Value {
        let core = GeneratorCore {
            proto,
            home,
            closure,
            parked: Arc::new(rvec::AtomicBox::new(Parked {
                state: GenState::Pending(args),
                ctx: GenCtx::default(),
            })),
        };
        Value::obj(self.heap.alloc(Obj::Generator(Box::new(core))))
    }

    /// M2.4 — take generator `h`'s parked box for a resume (see [`GeneratorCore::parked`]). A
    /// null pointer means a run holds it: a re-entrant resume from inside its own body, or a
    /// resume on another thread. Python: `ValueError: generator already executing`.
    pub(super) fn gen_take(&mut self, h: GcRef, span: Span) -> Result<Box<Parked>, RuntimeError> {
        let heap = self.heap.write(h);
        let Obj::Generator(g) = heap.get(h) else {
            return Err(self.err("`.next()` on a non-generator value".to_string(), span));
        };
        g.parked
            .take()
            .ok_or_else(|| self.err("generator already running".to_string(), span))
    }

    /// Put the parked box `b` back into generator `h` (a suspend, an end, or a fault).
    pub(super) fn gen_put(&mut self, h: GcRef, b: Box<Parked>) {
        let heap = self.heap.write(h);
        if let Obj::Generator(g) = heap.get(h) {
            g.parked.put(b);
        }
    }

    /// Resume generator `h` on this frame stack: push `h`, then its body frame over its slots with
    /// [`RetAction::Gen`] (`then` is what the resume's `Option` result feeds). The frame's `yield`
    /// ([`Vm::gen_yield`]) or return hands `Some(v)` / `None` to `then`; a `Done` generator hands
    /// `None` at once. The generator's box stays out (null) while the body runs, so a second resume,
    /// from its own body or another task, faults `generator already running`
    /// ([`Vm::gen_take`]). Python: `ValueError: generator already executing`.
    pub(super) fn gen_resume(
        &mut self,
        h: GcRef,
        then: GenThen,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let mut parked = self.gen_take(h, span)?;
        let state = std::mem::replace(&mut parked.state, GenState::Done);
        if matches!(state, GenState::Done) {
            self.gen_put(h, parked);
            let none = self.alloc_enum("Option", "None", &[]);
            self.push(none);
            return self.gen_then(then, span);
        }
        // From here the slot is empty (the generator is running) and the task holds it: a context
        // dropped, or a resume that panics, with the body frame in it puts the generator back
        // `Done`.
        let Obj::Generator(g) = self.heap.get(h) else {
            unreachable!("gen_take checked a generator")
        };
        self.held_gens
            .push(core::GenHold::new(Arc::clone(&g.parked)));
        // The resume is a call: it counts toward the call depth. A fault here leaves the generator
        // `Done` (its state was taken above).
        if let Err(e) = self.frame_depth_guard(true, span) {
            self.gen_release(h, parked);
            return Err(e);
        }
        self.push(Value::obj(h));
        let base = self.stack.len();
        let ret = RetAction::Gen(then);
        match state {
            GenState::Pending(args) => {
                let Obj::Generator(g) = self.heap.get(h) else {
                    unreachable!("gen_take checked a generator")
                };
                let (proto, home, closure) = (g.proto, g.home, g.closure);
                self.stack.extend(args);
                self.finish_frame(proto, home, closure, base, true, false, span, ret);
            }
            GenState::Suspended => {
                let ctx = &mut parked.ctx;
                let mut frame = ctx
                    .frame
                    .take()
                    .expect("a suspended generator holds its frame");
                // The resumed body reports THIS resume as its call site (W14-35c; CPython names
                // the faulting `next(g)` line), and opens no nursery (`spawn` / `parallel` are
                // checker-banned in a generator), so its floor is the driver's.
                frame.base = base;
                frame.call_span = span;
                frame.nursery_len = self.eager_scheds.len();
                frame.ret = ret;
                let (frame_len, depth) = (self.frames.len(), self.call_depth - 1);
                self.stack.append(&mut ctx.stack);
                self.handlers.extend(ctx.handlers.drain(..).map(|mut hd| {
                    hd.stack_len += base;
                    hd.frame_len += frame_len;
                    hd.call_depth += depth;
                    hd.nursery_len = frame.nursery_len;
                    hd
                }));
                self.frames.push(frame);
                self.cur_base = base;
            }
            GenState::Done => unreachable!("a done generator returned above"),
        }
        // The box, now empty, is kept for the next `yield` to fill: the null pointer it leaves
        // marks the generator running until its `yield` or end puts one back.
        self.gen_spare = Some(parked);
        Ok(())
    }

    /// `Op::Yield` in a generator body frame (the top frame, `RetAction::Gen`): copy the frame, its
    /// slots and its `recover` handlers back into the generator, pop them and the handle below
    /// them, and hand `Some(v)` to the resume's `then`.
    pub(super) fn gen_yield(&mut self) -> Result<(), RuntimeError> {
        let v = self.pop();
        let mut frame = self.frames.pop().expect("a yield runs in its body frame");
        let RetAction::Gen(then) = frame.ret else {
            unreachable!("a generator body frame is pushed only by gen_resume")
        };
        // The `then` continues at the resume site (a `from_iter` drain faults there), as a return
        // does (`do_return` passes the frame's `call_span`), not at this `yield`.
        let call = frame.call_span;
        self.call_depth -= 1;
        let mut b = self
            .gen_spare
            .take()
            .unwrap_or_else(|| Box::new(Parked::done()));
        b.ctx.stack.extend(self.stack.drain(frame.base..));
        let h = self
            .pop()
            .as_obj()
            .expect("the generator handle sits below its frame");
        let frame_len = self.frames.len();
        let at = self
            .handlers
            .iter()
            .position(|hd| hd.frame_len > frame_len)
            .unwrap_or(self.handlers.len());
        let depth = self.call_depth;
        b.ctx
            .handlers
            .extend(self.handlers.drain(at..).map(|mut hd| {
                hd.stack_len -= frame.base;
                hd.frame_len -= frame_len;
                hd.call_depth -= depth;
                hd
            }));
        frame.base = 0;
        frame.ret = RetAction::Push;
        b.ctx.frame = Some(frame);
        b.state = GenState::Suspended;
        self.cur_base = self.frames.last().map(|f| f.base).unwrap_or(0);
        let some = self.alloc_enum("Option", "Some", &[v]);
        self.gen_release(h, b);
        self.push(some);
        self.gen_then(then, call)
    }

    /// A generator body frame returned (its value, unused, on the stack top, the handle below it):
    /// the generator is `Done`, and the resume's `then` gets `None`.
    pub(super) fn gen_return(&mut self, then: GenThen, span: Span) -> Result<(), RuntimeError> {
        self.pop();
        self.gen_drop(self.stack.len());
        let none = self.alloc_enum("Option", "None", &[]);
        self.push(none);
        self.gen_then(then, span)
    }

    /// A generator body frame based at `base` left without a yield (a return, a fault, a cancel):
    /// drop its slots, pop its handle (at `base - 1`) and put the generator back `Done`.
    pub(super) fn gen_drop(&mut self, base: usize) {
        self.stack.truncate(base);
        let h = self
            .pop()
            .as_obj()
            .expect("the generator handle sits below its frame");
        self.gen_release(h, Box::new(Parked::done()));
    }

    /// A generator body frame left (a `yield` or an exit): put `b` back into generator `h` and
    /// disarm the frame's hold (pushed by [`Vm::gen_resume`]; body frames nest, so it is the top).
    fn gen_release(&mut self, h: GcRef, b: Box<Parked>) {
        self.gen_put(h, b);
        self.held_gens
            .pop()
            .expect("a generator body frame holds its slot")
            .disarm();
    }

    /// Hand the resume's `Option` result, on the stack top, to `then`.
    fn gen_then(&mut self, then: GenThen, span: Span) -> Result<(), RuntimeError> {
        match then {
            GenThen::Push => Ok(()),
            GenThen::ForStep => self.for_step(span),
            GenThen::Drain(which) => {
                let out = self.pop();
                self.drain_resume(which, Some(out), span)
            }
        }
    }

    /// If `v` is an unhandled error (`Err(..)`/`None`) reaching the top level, build the runtime
    /// error that exits the program.
    pub(super) fn top_level_error(&self, v: Value, span: Span) -> Option<RuntimeError> {
        let h = v.as_obj()?;
        let Obj::Enum {
            variant_id,
            payload,
        } = self.heap.get(h)
        else {
            return None;
        };
        // Builtin `Result`/`Option` only — a user enum that shadows `Err`/`None` gets a DISTINCT id
        // (natives hold the fixed `VID_ERR`/`VID_NONE_VARIANT`), so the int compare is exactly the
        // "is this the builtin unhandled-error variant" gate (more precise than the old name compare).
        let unhandled = *variant_id == crate::base::op::VID_ERR
            || *variant_id == crate::base::op::VID_NONE_VARIANT;
        if !unhandled {
            return None;
        }
        let detail = match payload.get(0) {
            Some(p) => self.display(p),
            None => self.display(v),
        };
        Some(self.err(format!("unhandled error: {detail}"), span))
    }

    // ----- top-level drivers -----

    /// Run every module's top level in dependency order, as the run's root fiber.
    pub(super) fn run(&mut self) -> Result<(), RuntimeError> {
        self.run_start();
        let steps = (0..self.program.modules.len())
            .map(RootStep::Module)
            .collect();
        self.run_root(steps, Vec::new(), JobRung::Report)
            .map(|_| ())
    }

    /// The start of a run on this thread: its runner permit, its heap attach, main's count.
    pub(super) fn run_start(&mut self) {
        // TICKET-230 — the run's main thread is one of the N runners. The guard keeps a second
        // `run()` on this `Vm` from dropping the first permit and running with none.
        #[cfg(test)]
        width::set_probe(Some(Arc::clone(&self.quiesce.width_probe)));
        if self.run_permit.is_none() {
            self.run_permit = Some(self.wait_door(&[], |_| width::RunPermit::take()));
        }
        // M1.5 — this thread runs the program: it joins the run's heap until the `Vm` drops.
        self.gc_attach();
        // Main is the run's first task; it ends in `Vm::finish_run`.
        self.quiesce.awake.task_started(1);
    }

    /// THE driver of a run's root fiber (plan 2026-11-16 Task 1): `steps` run as fiber 1, scope 0,
    /// of a fresh [`MnSched`], as Go's `main` is goroutine 1, so every wait in them parks or is
    /// judged like any task's. This thread is worker 0 of that sched, and `worker_count() - 1`
    /// pool shells help. `args` sit on the fiber's stack for an [`RootStep::Invoke`]. Returns
    /// the value the last step kept (`nil` if none), or the fiber's fault, exit or deadlock,
    /// reduced as a join reduces a slot; a fault carries the fiber's own trace. `rung` says how the
    /// reduce reads the run-wide job fault ([`JobRung`]).
    pub(super) fn run_root(
        &mut self,
        steps: Vec<RootStep>,
        args: Vec<Value>,
        rung: JobRung,
    ) -> Result<Value, RuntimeError> {
        // The kept value lands in this cell, rooted on this `Vm`'s stack across the run.
        let cell = self.heap.alloc(Obj::Cell(RCell::new(Value::nil())));
        self.push(Value::obj(cell));
        let cancel = Arc::new(AtomicBool::new(false));
        let nworkers = match super::ONE_WORKER_ROOT.with(std::cell::Cell::get) {
            true => 1,
            false => worker_count(),
        };
        let mut inner = MnSched::new(
            1,
            nworkers,
            Arc::clone(&cancel),
            self.nursery_deadlock_err(Span::RUNTIME),
            self.heap.mem_cap(),
        );
        inner.sched_registry = Arc::clone(&self.sched_registry);
        inner.join_run(&self.quiesce);
        let sched = Arc::new(inner);
        sched.mark_all_runners_claimed();
        self.register_sched(&sched);
        {
            let mut c = sched.lock();
            c.scopes[0].ancestors = self.scope_ancestors();
            c.root = true;
        }
        // This sched's workers run the run's Executor jobs too, while it lives.
        let prev_host = self.quiesce.set_host(Arc::downgrade(&sched));
        if self.quiesce.test_fault_due() {
            super::mnsched_verdict::cancel(
                &self.sched_registry,
                super::mnsched_verdict::CancelTarget::Flag(Some(&cancel)),
            );
        }
        let mut stack = Vec::with_capacity(1 + args.len());
        stack.push(Value::obj(cell));
        stack.extend(args);
        let ctx = FiberCtx {
            stack,
            owns_side: true,
            module_objs: Arc::clone(&self.module_objs),
            daemons: Arc::clone(&self.daemons),
            task: self.task.child(),
            root: Some(Box::new(RootPlan {
                steps: steps.into(),
            })),
            ..FiberCtx::default()
        };
        let ctx = self.root_registry.register(ctx);
        // One runner thread per other worker (Go: one M per P). Every thread is born before the
        // seed: no fiber runs while this thread still spawns (main's code could cap the address
        // space under a thread not yet born). A thread the OS refuses gives its wid back and is
        // not retried: the run goes on with one worker fewer.
        for wid in 1..nworkers {
            let shell = self.spawn_shell(&sched, &cancel);
            if super::sched::spawn_worker_thread(shell, &sched, "chezzi-mn", wid, SENTINEL_SCOPE)
                .is_err()
            {
                sched.unclaim_runner(wid);
            }
        }
        sched.seed(vec![Fiber::root(ctx)]);
        #[cfg(test)]
        self.window_hook(super::worker_loop::ROOT_HANDOFF_WINDOW_ENV);
        // Main is one task of the run's count: this thread hands its count to fiber 1, which
        // hands it back at its end ([`MnSched::finish_with`]). The seed counted the fiber awake.
        // The other workers may run fiber 1 and its tasks to their waits before this -1: then it
        // is the write that takes the count to 0, so it runs the verdict.
        if self.quiesce.awake.task_ended() {
            sched.on_deadlock();
        }
        let mut shell = self.spawn_shell(&sched, &cancel);
        // This thread is worker 0 under the gate like any worker: its loop takes the permit for
        // each fiber and gives it back at a wait. Kept across the scope wait, it would hold the
        // only permit at T=1 from the worker that resumes the root.
        self.width_release();
        self.wait_door(&[], |_| {
            // Scope 0 (`main`) can end before its children (an `os.exit`): this thread works
            // until the sched ends, not until scope 0 ends, so a lone worker runs them too.
            shell.mn_worker_loop(&sched, 0, SENTINEL_SCOPE);
            // The root's whole family: a demoted child the verdict cuts in place lists itself
            // before the root's own slot is reduced.
            sched.wait_for_completion();
        });
        self.quiesce.set_host(prev_host);
        // `Vm::run_one_worker`: `main` ran on this thread's one shell, whose caches a test reads.
        #[cfg(test)]
        if super::ONE_WORKER_ROOT.with(std::cell::Cell::get) {
            self.method_ic = std::mem::take(&mut shell.method_ic);
        }
        drop(shell);
        #[cfg(test)]
        super::RUN_PICKS.with(|p| p.set(p.get() + sched.picks.load(Ordering::Relaxed)));
        let (r, trace) = self.reduce_slots_as(sched.drain_scopes(&[0]), rung);
        if r.is_err() && self.deadlocked() {
            // The verdict ended every task where it waited: what each buffered follows main's
            // output, in slot order (a parked join reduced none of them).
            let _ = self.reduce_slots(sched.take_rest_slots());
        }
        let cell = self.pop();
        if let Err(e) = r {
            // The root's fault is its own: its trace is the report's, with no cut on this `Vm`.
            if let Some(trace) = trace {
                self.write_fault_trace(trace, usize::MAX);
            }
            return Err(e);
        }
        let h = cell.as_obj().expect("the root's result cell");
        let Obj::Cell(slot) = self.heap.get(h) else {
            unreachable!("the root's result cell is a cell");
        };
        Ok(slot.get())
    }

    /// The root fiber's steps after `res`, its last run: each next step starts once the one
    /// before it returned with no frame left and nothing paused. A step that parks leaves the
    /// rest for the resume.
    pub(super) fn root_steps(
        &mut self,
        plan: &mut RootPlan,
        mut res: Result<(), RuntimeError>,
    ) -> Result<(), RuntimeError> {
        while res.is_ok() && !self.paused() && self.frames.is_empty() {
            let Some(step) = plan.steps.pop_front() else {
                break;
            };
            res = self.root_step(step, plan);
        }
        res
    }

    fn root_step(&mut self, step: RootStep, plan: &mut RootPlan) -> Result<(), RuntimeError> {
        let mark = self.stack.len();
        match step {
            RootStep::Module(idx) => {
                let (proto, home) = self.init_module(idx)?;
                plan.steps.push_front(RootStep::Ret {
                    mark,
                    then: RootRet::Drop,
                });
                self.push_frame(proto, home, None, Vec::new(), false, true, Span::RUNTIME)?;
                self.run_until(0)
            }
            RootStep::Entry(name) => {
                let (callee, span) = self.entry_callee(&name)?;
                if self.push_callback_frame(callee, &[], RetAction::Push, span)? {
                    plan.steps.push_front(RootStep::Ret {
                        mark,
                        then: RootRet::Entry(span),
                    });
                    return self.run_until(0);
                }
                let ret = self.invoke_value(callee, Vec::new(), span)?;
                match self.top_level_error(ret, span) {
                    Some(e) => Err(e),
                    None => Ok(()),
                }
            }
            RootStep::Invoke(proto) => {
                debug_assert!(mark >= 1, "the result cell sits below an invoke's args");
                let home = self.entry_home();
                plan.steps.push_front(RootStep::Ret {
                    mark: 1,
                    then: RootRet::Keep,
                });
                self.push_frame_in_place(proto, home, None, 1, Span::RUNTIME)?;
                self.run_until(0)
            }
            RootStep::JoinDaemons(core) => match self.join_daemons(&core, core.created_at) {
                // The join parked: it re-runs on the resume, as the drain's does.
                Err(_) if self.daemon_join_suspend.is_some() => {
                    plan.steps.push_front(RootStep::JoinDaemons(core));
                    Ok(())
                }
                r => r,
            },
            RootStep::Ret { mark, then } => {
                let v = if self.stack.len() > mark {
                    self.stack[mark]
                } else {
                    Value::nil()
                };
                let r = match then {
                    RootRet::Drop => Ok(()),
                    RootRet::Entry(span) => match self.top_level_error(v, span) {
                        Some(e) => Err(e),
                        None => Ok(()),
                    },
                    RootRet::Keep => {
                        let cell = self.stack[0].as_obj().expect("the root's result cell");
                        if let Obj::Cell(slot) = self.heap.write(cell).get(cell) {
                            slot.set(v);
                        }
                        Ok(())
                    }
                };
                self.stack.truncate(mark);
                r
            }
        }
    }

    /// The entry module's runtime object (its globals/home), valid after `run()` has initialized the
    /// modules. The entry is the last module in dependency order. The `chezzi test` runner uses it as
    /// the home for free `test fn`s and suite construction thunks.
    pub(super) fn entry_home(&self) -> GcRef {
        self.module_objs
            .get(self.program.modules.len().saturating_sub(1))
            .expect("modules initialized before invoking tests")
    }

    /// `chezzi test` — invoke one zero-arg test proto (a free `test fn` or a suite construction
    /// thunk) on this already-initialized VM, returning its result. The VM stays reusable after a
    /// fault, so the runner keeps going after a failing test. `Err` carries the fault's `span` (the
    /// `assert`'s line) for `file:line` reporting.
    pub fn invoke_test(&mut self, proto: ProtoId) -> Result<(), Vec<Sourced>> {
        debug_assert!(
            self.program.protos[proto].is_test,
            "invoke_test called on a non-test proto"
        );
        self.open_test_daemons();
        self.run_invoke(proto, Vec::new())?;
        Ok(())
    }

    /// One `chezzi test` invoke: `proto` on `args`, as a root fiber of its own ([`Vm::run_root`]),
    /// so a fault, a cut or a deadlock in one test ends only that fiber. Ranked
    /// ([`Vm::rank_sourced`]) before any reap, so a daemon or job fault that landed while it ran is
    /// this invoke's. The root's reduce leaves the job fault in its cell: a root a job fault cut
    /// ends `Ok`, so its `Err` is only ever its own fault.
    fn run_invoke(&mut self, proto: ProtoId, args: Vec<Value>) -> Result<Value, Vec<Sourced>> {
        self.reset_for_invoke();
        let ran = self.run_root(vec![RootStep::Invoke(proto)], args, JobRung::Leave);
        self.rank_sourced(ran)
    }

    /// The per-invocation reset EVERY `chezzi test` entry point shares — [`Vm::invoke_test`],
    /// [`Vm::invoke_suite_method`] (test methods AND all four lifecycle hooks) and
    /// [`Vm::build_suite_instance`]. One `Vm` serves the whole test FILE, so whatever one invocation
    /// latches must be dropped before the next: the heap `over_cap` latch, the wall-clock deadline,
    /// and the run-wide `os.exit` cell.
    ///
    /// **The `os.exit` reset lives here, not at one call site.** W7-47's defect #1 put
    /// `clear_exit` in `invoke_test` alone, so an `os.exit` inside a SUITE method latched for the rest
    /// of the file: every later method and every `after_each`/`after_all` hook died with `exit`,
    /// falsifying `test_runner`'s "after_each always runs, even on failure, like `defer`". W7-57's
    /// back-edge rung escalated it from "later tests that BLOCK" to anything containing a loop or a
    /// native HOF (measured: `B::b_loops`, a bare `while`, went `PASS` → `ERROR … exit`).
    fn reset_for_invoke(&mut self) {
        self.reset_over_memory();
        self.quiesce.clear_exit();
        self.arm_deadline();
        self.fault_trace = None;
        self.fault_trace_mark = TraceMark::default();
        self.quiesce.clear_invoke_stamps();
        // TICKET-195 — a delivered cut belongs to the invoke it unwound; a cancel stays (DEC-010).
        if matches!(self.cut, Some(Cut::Delivered { .. } | Cut::RunFault)) {
            self.cut = None;
        }
    }

    /// W13-21 — the declaration span of the entry callee, if it has one. `Some` for a callee backed
    /// by a real `FnDecl` (`Obj::Func`/`Obj::Closure`, both carry a `ProtoId`); `None` for anything
    /// else (`Obj::Native`, `Obj::Cffi`, or the callee not being found at all), which keeps the old
    /// `Span::RUNTIME` fallback — a closure or native has no declaration to borrow a coordinate from.
    fn entry_decl_span(&self, callee: Value) -> Option<Span> {
        let h = callee.as_obj()?;
        match self.heap.get(h) {
            Obj::Func { proto, .. } | Obj::Closure { proto, .. } => {
                Some(self.program.protos[*proto].decl_span)
            }
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
            | Obj::Struct { .. }
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Channel(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Socket(_)
            | Obj::Udp(_)
            | Obj::Listener(_)
            | Obj::Writer(_)
            | Obj::Reader(_)
            | Obj::Child(_)
            | Obj::Generator(_) => None,
        }
    }

    /// Bare `chezzi run` with a `module:function` manifest entrypoint — invoke a named top-level
    /// function of the entry module after `run()` has initialized all modules. Looks the name up in
    /// the entry module's namespace (so a re-exported import works too) and calls it with no args.
    /// A missing name (or a non-callable binding) is a clear runtime error rather than a silent no-op.
    pub fn invoke_entrypoint(&mut self, fn_name: &str) -> Result<(), RuntimeError> {
        self.run_root(
            vec![RootStep::Entry(fn_name.into())],
            Vec::new(),
            JobRung::Report,
        )
        .map(|_| ())
    }

    /// [`Vm::invoke_entrypoint`]'s callee and the span of its call: the named binding of the entry
    /// module, which must be callable.
    fn entry_callee(&mut self, fn_name: &str) -> Result<(Value, Span), RuntimeError> {
        let span = Span::RUNTIME;
        let home = self.entry_home();
        // Read the binding by name from the entry module's slot table (mirrors `module_define`).
        let idx = self.slot_index(home, fn_name).ok_or_else(|| {
            self.err(
                format!(
                    "entrypoint function `{fn_name}` not found in module `{}`",
                    self.module_name(home)
                ),
                span,
            )
        })?;
        let callee = self.read_slot(home, idx, span)?;
        // Guard with a clear message before `invoke_value`'s generic "not callable" fault.
        let callable = self.callable(callee).is_some();
        if !callable {
            return Err(self.err(
                format!(
                    "entrypoint `{fn_name}` in module `{}` is not a function (it is a {})",
                    self.module_name(home),
                    self.type_name(callee)
                ),
                span,
            ));
        }
        // W13-21 — the entry call's real coordinate, when the callee has a declaration to give one.
        // No file-id guard on the read: `invoke_entrypoint`'s one caller (`run_file_inner`) always
        // compiles a module GRAPH, and every module in a graph carries a distinct non-zero
        // `Span::file` (`resolver::tests::every_module_gets_a_distinct_nonzero_span_file_id`), so
        // `entry_decl_span` returns either a true lexed coordinate or `None` — never a coordinate
        // with an unresolvable file id. `render_span` already omits the path for a file id it can't
        // resolve, so this invents nothing (DEC-048).
        // Symmetric with the unhandled-top-level-Err rule: if the entry fn returns `Err(..)`/`None`,
        // surface it as "unhandled error: <detail>" (rc=1) rather than silently discarding it
        // ([`RootRet::Entry`]). This lets a manifest entrypoint legitimately be `-> T!` and use `?`.
        Ok((callee, self.entry_decl_span(callee).unwrap_or(span)))
    }

    /// `chezzi test` — invoke a suite method/lifecycle hook proto with `self` bound to `recv` (a
    /// suite instance). Returns the method's value (ignored by the runner) or its fault.
    pub fn invoke_suite_method(
        &mut self,
        proto: ProtoId,
        recv: Value,
    ) -> Result<Value, Vec<Sourced>> {
        // `before_all` and `after_all` frame the suite, outside every test: their daemons are the
        // file's. Every other hook and method belongs to the test the next reap ends.
        let frames_suite = self.program.suites.iter().any(|s| {
            ["before_all", "after_all"]
                .iter()
                .any(|h| s.hooks.get(*h) == Some(&proto))
        });
        if !frames_suite {
            self.open_test_daemons();
        }
        if self
            .program
            .suites
            .iter()
            .any(|s| s.hooks.get("after_each") == Some(&proto))
        {
            self.mark_test_ending();
        }
        self.run_invoke(proto, vec![recv])
    }

    /// A test's `spawn`s outside `parallel` start on a daemon group of its own, from its first
    /// invoke to its reap ([`Vm::end_test_daemons`]). The file's group waits here, so a daemon from
    /// the module's top level or `before_all` keeps serving every test.
    fn open_test_daemons(&mut self) {
        let mut groups = self
            .quiesce
            .file_daemons
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let g = groups.get_or_insert_with(|| super::quiesce::TestGroups {
            file: Arc::clone(&self.daemons),
            test: None,
        });
        if g.test.is_none() {
            self.daemons = DaemonGroup::default();
            g.test = Some(super::quiesce::OpenTest {
                group: Arc::clone(&self.daemons),
                ended: Vec::new(),
                ending: false,
            });
        }
    }

    /// THE end of a test's daemons: they are cancelled, so their `defer`s run and free what the
    /// next test needs, then joined. An exit runs no `defer`, so it joins nothing. The group stays
    /// the running test's through its join, so a fault landing there is still this test's.
    fn end_test_daemons(&mut self) -> Result<(), RuntimeError> {
        let (file, groups) = {
            let groups = self
                .quiesce
                .file_daemons
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let Some(test) = groups.as_ref().and_then(|g| g.test.as_ref()) else {
                return Ok(());
            };
            let mut all = test.ended.clone();
            all.push(Arc::clone(&test.group));
            (Arc::clone(&groups.as_ref().unwrap().file), all)
        };
        self.daemons = file;
        let mut err = None;
        for group in &groups {
            let r = self.join_test_daemons(group);
            if err.is_none() {
                err = r.err();
            }
        }
        if let Some(g) = self
            .quiesce
            .file_daemons
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            g.test = None;
        }
        err.map_or(Ok(()), Err)
    }

    /// [`Vm::end_test_daemons`]'s cancel and join of `group`.
    fn join_test_daemons(&mut self, group: &DaemonGroup) -> Result<(), RuntimeError> {
        let Some(core) = group.get().map(Arc::clone) else {
            return Ok(());
        };
        let Some(sched) = core.sched() else {
            return Ok(());
        };
        if self.quiesce.pending().is_some() {
            self.take_daemon_streams(&sched);
            return Ok(());
        }
        super::mnsched_verdict::cancel(
            &self.sched_registry,
            super::mnsched_verdict::CancelTarget::Scope(&sched, 0),
        );
        // A job fault stays in its cell for the reap's ranker, so this `Err` is the daemons' own.
        self.run_root(
            vec![RootStep::JoinDaemons(core)],
            Vec::new(),
            JobRung::Leave,
        )
        .map(|_| ())
    }

    /// The open test's cleanup began (`after_each` or the reap): a fault of its daemons no longer
    /// cuts the running invoke ([`super::quiesce::OpenTest::ending`]), and a new `spawn` joins a
    /// fresh group, because a body daemon's fault already tripped the body group's cancel and a
    /// cleanup's daemons must still start (owner, 2026-12-02).
    fn mark_test_ending(&mut self) {
        let mut groups = self
            .quiesce
            .file_daemons
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(test) = groups.as_mut().and_then(|g| g.test.as_mut()) else {
            return;
        };
        if test.ending {
            return;
        }
        test.ending = true;
        let cleanup = DaemonGroup::default();
        test.ended
            .push(std::mem::replace(&mut test.group, Arc::clone(&cleanup)));
        self.daemons = cleanup;
    }

    /// Whether a file-level daemon's fault ended this test file: the runner starts no further test.
    pub fn file_ended(&self) -> bool {
        self.quiesce.file_ended()
    }

    /// `chezzi test` — construct a suite instance via its synthetic zero-arg `$new_<Suite>` thunk.
    pub fn build_suite_instance(&mut self, new_thunk: ProtoId) -> Result<Value, Vec<Sourced>> {
        self.run_invoke(new_thunk, Vec::new())
    }

    /// `chezzi test` — initialize all modules (run top-levels once) so globals/functions exist before
    /// tests are invoked: [`Vm::run`]'s steps, reduced and ranked as a test's invoke is, so a file
    /// daemon's fault during the top level is named by its source.
    pub fn init_for_tests(&mut self) -> Result<(), Vec<Sourced>> {
        self.run_start();
        let steps = (0..self.program.modules.len())
            .map(RootStep::Module)
            .collect();
        let ran = self.run_root(steps, Vec::new(), JobRung::Leave);
        self.rank_sourced(ran).map(|_| ())
    }

    /// `chezzi test` — construct a fresh VM over a compiled program (the runner owns the lifecycle).
    /// The program reads the real process env, as under `chezzi run`; args stay empty and stdin is
    /// at EOF, so a test never blocks on the terminal.
    pub fn for_program(program: Arc<Program>) -> Self {
        let mut vm = Vm::new(program);
        vm.host.env = crate::native::HostConfig::process_env();
        vm
    }

    /// `chezzi test --max-heap=<N>` — set the per-test live-heap cap in bytes (`0` = OFF, the
    /// default). A test whose live heap exceeds `N` is hard-aborted (bypassing `recover`) and
    /// bucketed `OverMemory`. Deterministic-in-VM (not OS RSS). M1.7: the cap is run-wide: every
    /// task allocates into the run's one heap, and any sweep measures it, so tasks whose live bytes
    /// only sum over the cap trip it too (`max_heap_caps_the_run_not_each_task`).
    pub fn set_max_heap(&mut self, cap: usize) {
        self.heap.set_mem_cap(cap);
    }

    /// `chezzi test --timeout=<MS>` — set the per-test wall-clock cap in ms (`0` = OFF, the default).
    /// A test running longer than `MS` is hard-aborted (bypassing `recover`) and bucketed `TimedOut`.
    /// A wall-clock trip is non-deterministic, which is why it is OFF unless a test asks for it.
    /// Observed at the loop back-edge (+ spawned fibers), and —
    /// for the ops a back-edge cannot reach — in the demoted waits' halt reads (`block_halts`) and at
    /// `chan_recv_step` / `op_wait_poll`'s PARK, which is the only path to a parked fiber (W7-17).
    pub fn set_timeout(&mut self, ms: u64) {
        self.timeout_ms = ms;
    }

    /// Thread an already-armed absolute deadline onto this VM (an M:N worker inherits the parent's).
    pub(super) fn set_deadline(&mut self, dl: Option<std::time::Instant>) {
        self.deadline = dl;
    }

    /// Arm a deterministic step budget: the run hard-aborts once it has dispatched `steps` VM ops
    /// (interpreter ops, and compiled back-edges charged by their op count). Unlike `--timeout`
    /// this is exact and reproducible, so the macro expander can bound a macro's execution without
    /// a clock. Shared with every worker the run spawns ([`Vm::spawn_worker`] clones the `Arc`).
    pub fn set_fuel(&mut self, steps: u64) {
        self.fuel = Some(Arc::new(AtomicU64::new(steps)));
    }

    /// Thread the run's shared fuel budget onto a worker VM (an M:N worker inherits the parent's).
    pub(super) fn set_fuel_shared(&mut self, fuel: Option<Arc<AtomicU64>>) {
        self.fuel = fuel;
    }

    /// Charge `n` ops against the fuel. `true` = still within budget (or unarmed), `false` = the
    /// budget is spent and the caller must raise [`Vm::fuel_err`]. Unarmed runs pay one branch;
    /// an armed run one relaxed CAS.
    #[inline]
    pub(super) fn charge_fuel(&self, n: u64) -> bool {
        let Some(fuel) = &self.fuel else {
            return true;
        };
        fuel.try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
            left.checked_sub(n)
        })
        .is_ok()
    }

    /// The fuel cap's hard halt. It carries the `timed_out` resource-cap marker (see
    /// [`RuntimeError::is_timed_out`]) so `recover` cannot swallow it and a macro cannot outrun
    /// its budget by catching the abort.
    #[cold]
    #[inline(never)]
    pub(super) fn fuel_err(&self, span: Span) -> RuntimeError {
        plain_err(
            "exceeded the step budget (fuel limit reached)".to_string(),
            span,
        )
        .timed_out()
    }

    /// Arm the per-test wall-clock deadline for the test about to run: `now + timeout_ms`, or `None`
    /// when the cap is OFF (so the back-edge check reads no clock). Called at every invoke entry point
    /// beside [`Vm::reset_over_memory`].
    fn arm_deadline(&mut self) {
        self.deadline = if self.timeout_ms == 0 {
            None
        } else {
            Some(std::time::Instant::now() + std::time::Duration::from_millis(self.timeout_ms))
        };
        self.back_edge_tick = 0;
    }

    /// Clear the heap `over_cap` latch so a tripped test never taints the next on this reused VM.
    /// Called at the top of every test/hook/construction invoke entry point.
    fn reset_over_memory(&mut self) {
        self.heap.clear_over_cap();
    }

    /// `chezzi test` — take + clear whatever a test printed to stdout, resetting the buffer so the
    /// next test starts clean. The documented LOSSY embedder accessor: kept for any consumer that
    /// wants a `String` and accepts the `from_utf8_lossy` round-trip (e.g. a substring match against
    /// captured output). The byte-exact sibling is [`Vm::take_out_bytes`] — `chezzi test
    /// --show-output` uses that one so a test's raw stdout reaches fd 1 unchanged (W6-9r item 4).
    ///
    /// The buffered sink is bytes (W6-9); this is one of the CAPTURE boundaries where Rust needs a
    /// `String`, so it decodes lossily here. `chezzi run` (the path a program's stdout actually
    /// reaches an fd) never passes through it and stays byte-exact. Not for a byte-level comparison —
    /// that takes `run::run_file_bytes` (see `vm::RunOutputRaw`).
    pub fn take_out(&mut self) -> String {
        String::from_utf8_lossy(&self.take_out_bytes()).into_owned()
    }

    /// The byte-exact sibling of [`Vm::take_out`] — take + clear whatever a test printed to stdout,
    /// with no UTF-8 hop. `chezzi test --show-output` uses this so non-UTF-8 captured stdout
    /// (`b"\xff\xfe"`) reaches fd 1 unchanged, matching `chezzi run` (W6-9) and `go test`.
    /// The file's daemons live on between tests, so what they printed so far is part of it.
    pub fn take_out_bytes(&mut self) -> Vec<u8> {
        self.flush_daemon_output();
        std::mem::take(&mut self.out)
    }

    /// The stderr twin of [`Vm::take_out_bytes`] — take + clear whatever a test printed via
    /// `io.eprint`. `chezzi test --show-output` writes this straight to fd 2, the way `go test`
    /// passes a test's stderr straight through.
    pub fn take_err_bytes(&mut self) -> Vec<u8> {
        self.flush_daemon_output();
        std::mem::take(&mut self.stderr)
    }

    /// `chezzi test` calls this right after a failed invoke and before the next one — take + clear
    /// the deepest-wins fault trace latch, so a passing test never inherits the previous test's
    /// frames and a shallower later fault still captures.
    pub fn take_fault_trace(&mut self) -> Vec<TraceFrame> {
        self.fault_trace_mark = TraceMark::default();
        self.fault_trace.take().unwrap_or_default()
    }

    /// `chezzi test` — drain anything the program left running (e.g. an Executor a test forgot to
    /// shut down), as the ordinary run's end does ([`Vm::finish_run`]). An `Err` is a job fault
    /// that landed after the last test: the caller reports it (TICKET-208, C2).
    pub fn reap_after_tests(&mut self) -> Result<(), Sourced> {
        // The last test's verdict was reported with that test, and the file's daemons outlived it.
        self.quiesce.clear_verdict();
        self.finish_run(Ok(())).map_err(|err| Sourced {
            trace: self.take_fault_trace(),
            source: FaultSource::FileDaemon,
            seq: self.quiesce.seq_of(&err),
            err,
        })
    }

    /// `chezzi test`'s ranking of one invoke or reap: every fault it met, each with its source,
    /// first to last by stamp ([`super::quiesce::QuiesceState::next_fault_seq`]). `r` is the
    /// invoke's own result. The root fiber stamps its own fault at its first uncaught capture, or a
    /// delivered child fault at its delivery ([`Vm::adopt_child_fault`]); an own fault it did not
    /// stamp (a verdict, a hard halt, a `defer`'s fault while a cut unwinds it) is stamped now,
    /// after every fault already in a cell.
    /// An exit reports only itself, as in [`Vm::rank_end`]. A job fault first drops the verdict's
    /// listing, as there.
    fn rank_sourced<T>(&mut self, r: Result<T, RuntimeError>) -> Result<T, Vec<Sourced>> {
        let quiesce = Arc::clone(&self.quiesce);
        self.wait_door(&[], |_| quiesce.await_run_halt());
        let mut faults = self.quiesce.take_faults();
        let own_seq = self.quiesce.take_own_seq();
        let exit = self.pending_exit.is_some();
        let v = match r {
            Ok(v) if exit => return Ok(v),
            Ok(v) => Some(v),
            Err(err) => {
                let seq = match own_seq {
                    Some(seq) if !err.is_over_memory => seq,
                    Some(_) | None => self.quiesce.seq_of(&err),
                };
                let own = Sourced {
                    err,
                    trace: self.take_fault_trace(),
                    source: FaultSource::Own,
                    seq,
                };
                if exit {
                    return Err(vec![own]);
                }
                faults.push(own);
                None
            }
        };
        in_order(&mut faults);
        match (v, faults.is_empty()) {
            (Some(v), true) => Ok(v),
            (Some(_), false) | (None, _) => {
                if faults.first().is_some_and(|f| f.source != FaultSource::Own) {
                    self.take_listing();
                }
                Err(faults)
            }
        }
    }

    /// The per-test end: join only the daemons THIS test opened. The callers run it once per
    /// invoke; a pool of `Executor`s no longer exists to reap.
    pub fn reap_test_daemons(&mut self) -> Result<(), Vec<Sourced>> {
        self.mark_test_ending();
        let verdict = self.quiesce.verdict();
        let timed_out = self
            .deadline
            .is_some_and(|d| std::time::Instant::now() >= d);
        let ended = self
            .end_test_daemons()
            .map_err(|err| self.sourced_now(err, FaultSource::TestDaemon));
        let copy = |vm: &Self, err: &RuntimeError| {
            (verdict.is_some() && vm.quiesce.verdict() == verdict)
                || (timed_out && err.is_timed_out)
        };
        let mut faults = Vec::new();
        if let Err(f) = ended
            && !copy(self, &f.err)
        {
            faults.push(f);
        }
        let mut ranked = self.rank_sourced(Ok(())).err().unwrap_or_default();
        ranked.extend(faults);
        in_order(&mut ranked);
        match ranked.is_empty() {
            true => Ok(()),
            false => Err(ranked),
        }
    }

    /// `err`, met now, from `source`, with the trace latched for it.
    fn sourced_now(&mut self, err: RuntimeError, source: FaultSource) -> Sourced {
        Sourced {
            seq: self.quiesce.seq_of(&err),
            err,
            trace: self.take_fault_trace(),
            source,
        }
    }

    /// Build module `idx`'s runtime object and bind its imports; returns its top level and the
    /// object, for [`RootStep::Module`] to run.
    pub(super) fn init_module(&mut self, idx: usize) -> Result<(ProtoId, GcRef), RuntimeError> {
        let m = self.program.modules[idx].clone();
        // M19 Phase 2b: pre-size the namespace to the compiler's slot count and build its name→slot
        // index from `global_slots`, so `DefineGlobalSlot(i)` / bind-import writes land in the slot
        // the compiler chose. Native modules carry no slots (members injected by name below).
        let index: std::collections::HashMap<Box<str>, u32> = m
            .global_slots
            .iter()
            .enumerate()
            .map(|(i, n)| (n.as_str().into(), i as u32))
            .collect();
        // TICKET-183: a let-created slot starts uninitialized (its line rides in the marker), so a
        // read before the let runs faults; a hoisted slot starts nil until its binding runs.
        let slots = (0..m.global_slots.len())
            .map(|i| match m.let_lines.get(i).copied().unwrap_or(0) {
                0 => Value::nil(),
                line => Value::uninit(line),
            })
            .collect();
        let mod_obj = self.heap.alloc(Obj::Module(Box::new(ModuleData::new(
            m.label.clone().into_boxed_str(),
            slots,
            index,
        ))));
        self.module_objs.set(idx, mod_obj);

        // A native std module: populate its globals with Rust `NativeFn`s + float constants. It then
        // FALLS THROUGH to `run_proto` below so a HYBRID native module's BODIED Chezzi fns (e.g.
        // `math.divmod`) get their globals bound by running the module toplevel — the compiler emits
        // `MakeFunc`/`DefineGlobalSlot` for them into their own reserved slots, distinct from the
        // name-keyed native members appended here. A pure-native module has no bodied decls, so its
        // compiled toplevel is empty and `run_proto` is a no-op. A hybrid native file may also `import`,
        // so the import loop below binds those deps (empty/no-op for a pure-native module).
        if let Some(name) = m.native {
            for (mname, func, kind) in crate::native::native_members(name) {
                let nat = self.fn_value(FnKey::Native((*mname).into(), *func as usize), || {
                    Obj::Native {
                        name: (*mname).into(),
                        func: *func,
                        kind: *kind,
                        defaults: crate::base::builtin_method::native_fn_defaults(name, mname),
                    }
                });
                self.module_define(mod_obj, mname, nat);
            }
        }

        // Bind imports (dependencies already ran, so their namespaces are populated).
        for imp in &m.imports {
            self.bind_import(mod_obj, imp)?;
        }

        // The caller runs the module body once. No module auto-runs `main` — it's an ordinary
        // function the program calls itself (scripting-language model). An unhandled `Err`/`None`
        // reaching the top level via a top-level `?` exits during that run; a bare dropped value
        // does not.
        Ok((m.toplevel, mod_obj))
    }

    pub(super) fn bind_import(
        &mut self,
        into: GcRef,
        imp: &crate::base::module_id::ResolvedImport,
    ) -> Result<(), RuntimeError> {
        use crate::ast::Import;
        let target_idx = self
            .program
            .module_index(&imp.target)
            .expect("resolver guarantees the import target is in the graph");
        let target_obj = self.module_obj(target_idx);
        match &imp.import {
            Import::Module { path, alias, .. } => {
                let name = alias
                    .clone()
                    .unwrap_or_else(|| path.last().cloned().unwrap_or_default());
                self.module_define(into, &name, Value::obj(target_obj));
            }
            // The resolver never resolves a variant import, so none reaches here.
            Import::Variants { .. } => {}
            Import::From { names, .. } => {
                for (member, alias) in names {
                    // Bind a member exactly when the importer holds a slot for it: its compiled slot
                    // list (`resolver::graph_global_binds`) holds a `from` member iff the home module
                    // holds one. A `from`-imported type carries no runtime value, so it has no slot
                    // here and is skipped, even when the importer's own `fn` of that name holds a
                    // slot (it shadows a prelude type). A member the home does not declare is a
                    // check error, never a run-time one.
                    if let Some(idx) = self.slot_index(target_obj, member) {
                        let value = self.read_slot(target_obj, idx, imp.span)?;
                        self.module_define(into, alias.as_ref().unwrap_or(member), value);
                    }
                }
            }
        }
        Ok(())
    }

    // ----- arithmetic / comparison -----
}

/// One step of a run's root fiber ([`Vm::run_root`]).
#[derive(Debug)]
pub(super) enum RootStep {
    /// initialize module `idx` and run its top level
    Module(usize),
    /// call the entry module's named fn (a `module:function` manifest entrypoint)
    Entry(Box<str>),
    /// `chezzi test`: call this zero-arg or suite proto on the args above the result cell
    Invoke(ProtoId),
    /// a test's end: join its daemon group, already cancelled ([`Vm::end_test_daemons`])
    JoinDaemons(Arc<DaemonCore>),
    /// the frame the step before pushed returned: its value sits at stack index `mark`
    Ret { mark: usize, then: RootRet },
}

/// What [`RootStep::Ret`] does with the returned value.
#[derive(Debug, Clone, Copy)]
pub(super) enum RootRet {
    /// a module top level's: dropped
    Drop,
    /// the entrypoint's: an unhandled `Err`/`None` is the run's fault
    Entry(Span),
    /// an invoke's: kept in the root's result cell
    Keep,
}

/// The steps a root fiber has left. It travels in the fiber's context ([`FiberCtx::root`]).
#[derive(Debug, Default)]
pub(super) struct RootPlan {
    pub(super) steps: std::collections::VecDeque<RootStep>,
}

/// A new task identity for the guard registry (`Vm::guard_token`), from a process-wide counter;
/// never 0 (`BoxLock::writer`'s "no writer").
pub(super) fn fresh_guard_token() -> u64 {
    static GUARD_TOKENS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    GUARD_TOKENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

#[cfg(test)]
mod cell_ops_tests {
    use super::*;
    use crate::vm::tests::empty_program;

    fn new_vm() -> Vm {
        Vm::new(Arc::new(empty_program()))
    }

    /// `NewCell` boxes the popped value on the heap; `CellLoad` reads the inner value back out.
    #[test]
    fn newcell_cellload_roundtrips() {
        let mut vm = new_vm();
        let span = Span::default();
        vm.push(Value::int(7));
        vm.step(&Op::NewCell, span).unwrap();
        vm.step(&Op::CellLoad, span).unwrap();
        assert_eq!(vm.pop(), Value::int(7));
    }

    /// HARD contract: operands are pushed value-THEN-handle (stack `[val, handle]`), so `CellStore`
    /// pops the handle FIRST, then the value, and writes the value into the cell in place.
    #[test]
    fn cellstore_pops_handle_first() {
        let mut vm = new_vm();
        let span = Span::default();
        vm.push(Value::int(7));
        vm.step(&Op::NewCell, span).unwrap();
        let h = vm.pop();
        // Push value THEN handle: [Int(9), handle].
        vm.push(Value::int(9));
        vm.push(h);
        vm.step(&Op::CellStore, span).unwrap();
        // Reload through the same handle → observes the stored value.
        vm.push(h);
        vm.step(&Op::CellLoad, span).unwrap();
        assert_eq!(vm.pop(), Value::int(9));
    }
}
