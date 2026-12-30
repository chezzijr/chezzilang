//! VM: worker VMs, daemon-group joins and the worker home (a worker shares the run's module objects).
//! Split out of `src/vm/sched.rs`. `super::*` is the parent module.

use super::*;

impl Vm {
    /// B3.2 — construct a fresh worker `Vm` that shares this VM's compiled program by `Arc`
    /// (read-only). M1.7: it holds a handle on this run's ONE heap core (`Heap::attach`), shared
    /// the way `sched_registry` is shared below, so every `Vm` of a run (a task's payload `Vm`, a
    /// runner or joiner shell, a box context) allocates into one heap that one collector sweeps.
    /// Execution-shaping flags (`gc_stress`) carry over so a worker is exercised under the same GC
    /// pressure as the parent. No OS thread yet; the caller drives the returned worker
    /// synchronously.
    ///
    /// `chezzi test --max-heap` needs nothing here: the cap and its verdict live in the shared
    /// core, so a task's growth is part of the run's `live_bytes`, and every sweep, whichever
    /// thread runs it, measures the whole run. Two mechanisms sample the cap for a task:
    ///
    ///   1. [`Vm::sample_mem_cap`], in [`Vm::start_task`], before dispatch: a full collection of
    ///      the run under a live cap. It was added for a task body running NO bytecode
    ///      (`spawn blob.len()`, W6-10s residual (a)), whose heap held a rebuilt copy of its
    ///      payload. M3.4 removed that copy (`a_spawned_payload_is_the_producers_and_costs_no_heap`);
    ///      removing the sample still needs its own measurement.
    ///   2. The byte pacing: what a task allocates is charged by `alloc` to the handle of the `Vm`
    ///      that runs it, and the handle adds its counts to the run's trigger when it drops
    ///      (`Heap`'s `Drop`). The per-worker `request_collect` that was here forced a collection at
    ///      the task's first instruction, the same point as (1); with one heap (1) samples the run
    ///      there already, so it went.
    ///
    /// WHAT NEITHER COVERS: growth AFTER the sample is paced, not bounded (`Heap::write`'s settle
    /// charges the growth of the object the writing handle armed; since M3.4 another task's
    /// handle can grow that same object, so the charge lands on whichever handle armed it). Do not
    /// restate any of the above as an unconditional guarantee.
    pub(super) fn spawn_worker(&self) -> Vm {
        // SAFETY: the gc_coord protocol (`vm/gc_coord.rs`): the worker joins this run's `GcCoord`
        // (below) and attaches before it runs code on its own thread (`Vm::worker_loop_held`).
        // Since M3.4 the worker writes objects other tasks hold (the spawner's args and captured
        // cells, the run's module globals since M3.1), so "a worker writes only what it built" no
        // longer holds. Two facts keep a write sound: every heap slot write is atomic and no
        // `&mut Obj` exists across a safepoint (M3.0), so two tasks racing on one object is a
        // user-level race, never UB; and a container buffer a write outgrows is retired, freed
        // only by the stop-the-world collector (M2), so a reader on another thread never sees a
        // freed buffer.
        let heap = unsafe { self.heap.attach() };
        let mut worker = Vm::with_heap(Arc::clone(&self.program), heap);
        worker.gc_stress = self.gc_stress;
        #[cfg(feature = "jit")]
        {
            // Compiled code is program-derived and its module is per run: every worker shares the
            // root's one module/eligibility table, so it compiles and scans each proto once.
            worker.jit_enabled = self.jit_enabled;
            worker.jit_runs = Arc::clone(&self.jit_runs);
            worker.jit_bails = Arc::clone(&self.jit_bails);
            worker.jit_shared = self.jit_shared.as_ref().map(Arc::clone);
        }
        #[cfg(test)]
        {
            worker.method_entry_calls = Arc::clone(&self.method_entry_calls);
            worker.inline_method_calls = Arc::clone(&self.inline_method_calls);
        }

        // `chezzi test --timeout` — thread the SAME absolute deadline onto the worker so a `spawn`/
        // `parallel` task's loop trips the wall-clock cap on the M:N engine too (a fresh `Vm::new`
        // starts with `deadline = None`). `None` when the cap is off, so the common path is untouched.
        worker.set_deadline(self.deadline);
        // …and the raw `timeout_ms` too — the deadline drives the TRIP, but the abort MESSAGE
        // interpolates `timeout_ms`, so a worker left at the `Vm::new` default `0` would render a
        // spawned-task timeout as "(0ms)" (reads as "off").
        worker.set_timeout(self.timeout_ms);
        // …and the deterministic step budget (the macro sandbox's fuel), SHARED rather than
        // copied: a spawned fiber or a compiled loop spends the same allowance, never a fresh one.
        worker.set_fuel_shared(self.fuel.clone());
        // Workers run on the pool too, so a nested `parallel` inside a task recurses onto threads
        // (and a worker's `recv` blocks on the condvar, not a fiber). B3.3-threads.
        // M3.1 — and the run's one module table and fn-value table, so the worker reads the
        // run's module globals, a module that initializes later included.
        worker.module_objs = Arc::clone(&self.module_objs);
        worker.fn_values = Arc::clone(&self.fn_values);
        worker.char_strs = Arc::clone(&self.char_strs);
        worker.literals = Arc::clone(&self.literals);
        worker.callback_roots = Arc::clone(&self.callback_roots);
        worker.callback_pins = Arc::clone(&self.callback_pins);
        // …and the blocked-party registry with it, for the same reason: the process-wide deadlock
        // verdict must see every party of THIS run and none of any other's (`future.md` §2d step 0).
        worker.quiesce = Arc::clone(&self.quiesce);
        // W7-56 — and the sched registry, so a wake from a worker that holds NO sched of its own
        // (this fn does not set `mn`) still reaches a fiber parked on one of the run's nurseries.
        // See `Vm::sched_registry`.
        worker.sched_registry = Arc::clone(&self.sched_registry);
        // M1.4 — and the root registry, so every fiber built from this worker is listed in the run's.
        worker.root_registry = self.root_registry.clone();
        // M1.5 — and the stop-the-world coordinator: a thread that drives this worker joins it.
        worker.gc_coord = Arc::clone(&self.gc_coord);
        // B3.3-threads: thread the parent's host state (process args + env) through so a
        // `--parallel` task reading `std.os.args` / an env var sees the same values instead of inert
        // defaults (the B3.2 silent-divergence owe). `args` is read-only (deep-cloned). `env` is
        // SHARED (its `Arc::clone` hands over the same `Mutex`-guarded map, not a copy) so a task's
        // `std.os.setenv` is visible to the parent + siblings — process-global env, matching
        // Python/Go. `stdin` is SHARED, not copied: `Stdin`'s clone
        // hands over the same source (an `Arc` queue / the process-global locked handle), so a task's
        // `read_line` reads the one stream — a line goes to exactly ONE task, and no task is ever
        // handed a false EOF (Go's `os.Stdin` / Python's `sys.stdin`; which task gets a given line is
        // nondeterministic BY DESIGN). `HostConfig` isn't `Clone`, so build it field-wise.
        worker.host = crate::native::HostConfig {
            args: self.host.args.clone(),
            env: self.host.env.clone(),
            env_changes: self.host.env_changes.clone(),
            stdin: self.host.stdin.clone(),
            // Streaming CLI: an M:N worker writes its task's output straight to the process stdout
            // as it prints (line-atomic), instead of buffering it until the nursery joins — which for
            // a server's nursery is never. In buffered (test/embedder) mode this is false and the
            // per-task buffer + task-order flush is untouched.
            stream: self.host.stream,
        };
        worker
    }

    /// B3.2 — run a spawned task in a worker (`spawn_worker`) synchronously on the calling thread:
    /// [`Vm::prepare_worker`] then [`ReadyWorker::run`]. Only the worker unit tests use it; the
    /// engine calls the two halves separately (across the pool boundary).
    #[cfg(test)]
    pub(super) fn run_task_isolated(
        &mut self,
        task: PendingCall,
    ) -> Result<super::sched_core::IsolatedRun, RuntimeError> {
        self.prepare_worker(task)?.run()
    }

    /// B3.3-threads — the spawner-thread half of a task start: build the worker over the run's
    /// module objects and the run's one heap, and hand it the task's callee and args by handle
    /// (M3.4: a task shares the parent's values, as `go f(x)` does in Go), yielding a
    /// [`ReadyWorker`] that can be moved to a pool thread and `run()`. A non-callable callee is the
    /// one fault.
    pub(super) fn prepare_worker(
        &mut self,
        task: PendingCall,
    ) -> Result<ReadyWorker, RuntimeError> {
        let PendingCall::Call { callee, args, span } = task;
        if self.callable(callee).is_none() {
            return Err(self.err(
                format!("spawn: '{}' is not callable", self.type_name(callee)),
                span,
            ));
        }
        // The callee and args are in no root set from here to `into_fiber` (`vm/gc_door.rs`).
        let payload = super::gc_door::PayloadInFlight::new();
        let mut worker = self.spawn_worker();
        worker.task = self.task.child();
        worker.daemons = Arc::clone(&self.daemons);
        worker.daemon_streams = self.daemon_streams.clone();
        worker.test = self.test.clone();
        Ok(ReadyWorker {
            worker,
            call: ReadyCall::Invoke { callee, args },
            span,
            payload,
        })
    }

    /// TICKET-208 — THE daemon join, behind `ex.shutdown()`, the exit drain and the
    /// per-test reap: wait until the daemon group's sched has no unfinished task but the joiner's own
    /// (`slack`: a pool job that joins its own pool cannot wait for itself), then reduce the
    /// submission-ordered slots with [`Vm::reduce_task_slots`].
    ///
    /// The joiner is not an ancestor of the jobs, so its wait reads its halts itself, through
    /// [`Vm::block_halts`] and nowhere else. It never declares a deadlock: the joined sched's idle
    /// runner is the one judge, and a fiber joiner is a parked entry that judge can read
    /// ([`ParkedEntry::DaemonJoin`]), a demoted one a registered waiter.
    ///
    /// How it leaves:
    /// - done: the scope is taken out of the core and its slots are reduced (`slack == 0` only);
    /// - `--timeout` ([`Vm::join_deadline_cut`]): the run stopped wanting the jobs, so they are
    ///   cancelled, and the join waits until they end, with no deadline, so their `defer`s run
    ///   before the test does. Then their output is flushed and the scope is taken so nothing joins
    ///   it again. A job that joins its own Executor (`slack > 0`) cancels and leaves at once;
    /// - this party's own `os.exit`: the finished jobs' output is flushed;
    /// - any other cut (a cancel, a delivered child fault): nothing is touched. The jobs keep
    ///   running and the scope stays for a later `shutdown()` or the exit drain.
    pub(super) fn join_daemons(
        &mut self,
        core: &Arc<DaemonCore>,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let Some(sched) = core.sched() else {
            return Ok(());
        };
        sched.close_body(0);
        sched.latch_terminate_if_done();
        let slack = usize::from(self.owns_nested_sched(&sched));
        let leave = if self.block_mode(WaitSpec::Join) == BlockMode::Park {
            // A fiber parks until the join is over, then the rewound `shutdown` re-runs this
            // (`daemon_join_suspend`, [`Vm::park_sentinel`]): every step above is idempotent.
            // Past the deadline every re-run settles again, until the join is over.
            let settle = self.join_deadline_cut(&sched, slack, span);
            if sched.lock().join_over(slack) {
                settle
            } else if let Some(e) = self.join_pass_halt(settle.is_some(), slack, span) {
                Some(e)
            } else {
                self.park_site = Some((super::deadlock::Wait::DaemonJoin.phrase(), span));
                self.daemon_join_suspend = Some((sched, slack, settle.is_some()));
                return Err(Self::park_sentinel(span));
            }
        } else {
            // The join sleeps on the joined sched's condvar: its jobs' ends notify it, and a
            // cancel or the verdict cut kicks it (`Wake`); the run's deadline ends it, and a
            // settle after it waits with no deadline.
            let wake = super::block::Wake::new(super::block::WakeOn::Sched(Arc::clone(&sched)));
            let mut reg = self.wait_begin_woken(
                WaitSpec::Join,
                Some(Blocked::named(super::deadlock::Wait::DaemonJoin, span)),
                Some(Arc::clone(&wake)),
                "an Executor join",
                span,
            )?;
            let mut settle = None;
            let leave = loop {
                // Read before the halts, so a kick after it ends the sleep below.
                let seen = wake.seen();
                if settle.is_none() {
                    settle = self.join_deadline_cut(&sched, slack, span);
                }
                if sched.lock().join_over(slack) {
                    break settle;
                }
                if let Some(e) = self.join_pass_halt(settle.is_some(), slack, span) {
                    break Some(e);
                }
                if let Some(m) = self.mn.clone()
                    && self.in_place_cut(&m.lock())
                {
                    break Some(self.cut_fault(&m, span));
                }
                let until = if settle.is_some() {
                    None
                } else {
                    self.live_deadline()
                };
                self.wait_door(&[], |_| sched.join_tick(slack, until, &wake, seen));
            };
            if let Some(m) = self.mn.clone() {
                reg.release(&m, &mut m.lock());
            }
            self.wait_end(reg, &[]);
            leave
        };
        let take_scope =
            |core: &DaemonCore| core.scope.lock().unwrap_or_else(|e| e.into_inner()).take();
        let Some(e) = leave else {
            if slack > 0 {
                return Ok(());
            }
            // `None`: another join reduced it already.
            let Some(scope) = take_scope(core) else {
                return Ok(());
            };
            // A daemon's ordinary fault, and the `defer` fault of a cancelled one, were published at
            // its end (`MnSched::publish_halt_fault`), so the slot reduces as a cancelled job. A hard halt (`--max-heap`, `--timeout`), a `skip`, a deadlock and an exit still
            // raise: a hard abort is never a Task outcome.
            let cancelled = core.cancel.load(Ordering::Relaxed);
            let slots: Vec<_> = scope
                .sched
                .take_slots()
                .into_iter()
                .map(|s| match s {
                    Some(
                        TaskOutcome::Fault {
                            err, out, stderr, ..
                        }
                        | TaskOutcome::CancelledFault {
                            err, out, stderr, ..
                        },
                    ) if !escapes_recover(&err) && !self.deadlocked() => {
                        Some(TaskOutcome::Cancelled { out, stderr })
                    }
                    // Cancel outranks a deadlock verdict (DEC-135): a job the verdict ended after
                    // `cancel()` cancelled it is a cancelled job. It is parked in its own
                    // nursery join there, behind a child whose `defer` blocks, so no cut reaches it.
                    Some(TaskOutcome::Deadlocked { out, stderr, .. }) if cancelled => {
                        Some(TaskOutcome::Cancelled { out, stderr })
                    }
                    // Every other slot keeps its outcome: an unfilled slot, a value, a hard-halt or
                    // deadlock fault, a cancel, an exit, a deadlock with no cancel.
                    s @ (None
                    | Some(
                        TaskOutcome::Done(_)
                        | TaskOutcome::Fault { .. }
                        | TaskOutcome::CancelledFault { .. }
                        | TaskOutcome::Cancelled { .. }
                        | TaskOutcome::Exit { .. }
                        | TaskOutcome::Deadlocked { .. },
                    )) => s,
                })
                .collect();
            return self.reduce_task_slots(slots);
        };
        let flush = self.join_leave_flushes(&e);
        if e.is_timed_out {
            // Scope 0's flag is `core.cancel`; the cancel also drains the scopes under it on
            // every sched (a job's own Executor).
            super::mnsched_verdict::cancel(
                &self.sched_registry,
                super::mnsched_verdict::CancelTarget::Scope(&sched, 0),
            );
        }
        if flush {
            self.take_daemon_streams(&sched);
        }
        if e.is_timed_out && slack == 0 {
            drop(take_scope(core));
        }
        Err(e)
    }

    /// Past the `--timeout` deadline, a join owed nothing (`slack == 0`) settles its jobs: it
    /// cancels scope 0 and returns the timeout the join leaves with once its jobs end, so their
    /// `defer`s run before the test does (`docs/reference/concurrency/04-cancel.md`). The cancel is
    /// idempotent: a re-run of a parked join trips a tripped flag and drains nothing new. `None`:
    /// the deadline has not passed, or the joiner is a job of the joined Executor.
    fn join_deadline_cut(
        &self,
        sched: &Arc<MnSched>,
        slack: usize,
        span: Span,
    ) -> Option<RuntimeError> {
        if slack > 0 {
            return None;
        }
        let e = self.deadline_halt(span).err()?;
        super::mnsched_verdict::cancel(
            &self.sched_registry,
            super::mnsched_verdict::CancelTarget::Scope(sched, 0),
        );
        Some(e)
    }

    /// The halt one pass of an Executor join leaves on. A settling join reads only the run halts
    /// ([`Vm::run_exit_err`]: an exit, a job fault, the deadlock verdict), since nothing waits for
    /// a job once the run is over; its own cancel and the deadline that started the settle do not
    /// end it. A join owed nothing that reads the timeout here saw the deadline pass after
    /// [`Vm::join_deadline_cut`] read it: no halt, and its next pass settles.
    fn join_pass_halt(&mut self, settling: bool, slack: usize, span: Span) -> Option<RuntimeError> {
        if settling {
            return self.run_exit_err(span);
        }
        match self.block_halts(span) {
            Err(e) if slack == 0 && e.is_timed_out => None,
            r => r.err(),
        }
    }

    /// Whether a daemon join that leaves on `e` still flushes the joined sched's finished output:
    /// the run is ending (an exit, a settle past the deadline, or a run-wide fault), so no later
    /// join reads those slots.
    pub(super) fn join_leave_flushes(&self, e: &RuntimeError) -> bool {
        e.is_timed_out
            || self.pending_exit.is_some()
            || matches!(self.cut, Some(crate::vm::block::Cut::RunFault))
    }

    /// Flush what the daemons printed so far, for a join that leaves early. Waits for every
    /// exiting fiber's slot ([`MnSched::take_finished_streams`]) so an `os.exit`'s output in flight
    /// reaches the sink, and adopts the exit counts it took.
    pub(super) fn take_daemon_streams(&mut self, sched: &MnSched) {
        let (out, stderr, exits) = self.wait_door(&[], |_| sched.take_finished_streams());
        self.keep_output(&out, &stderr);
        self.adopt_exit_output(exits);
    }
}
