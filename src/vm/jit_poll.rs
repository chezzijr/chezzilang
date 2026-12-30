//! The checks of compiled code at a loop back-edge and at a call with no frame: the inline tests, and the
//! slow path of the first (`feature = "jit"`).
//!
//! A quiet step costs a few loads and no call. It calls the helper when any rung of
//! [`Vm::jit_back_edge`] may be due, and the helper then does the whole check. The inline code writes
//! the tick and the budget only when it skips the helper, so nothing is counted twice.

use super::heap_slab::Segment;
use super::jit::{CALL_YIELD, HALT, Helpers, OK, YIELD, declare};
use super::*;
use crate::lexer::Span;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{Block, InstBuilder, MemFlagsData, Value as Word, types};
use cranelift_frontend::FunctionBuilder;
use cranelift_jit::JITModule;
use std::mem::offset_of;
use std::sync::atomic::AtomicU32;

/// One back-edge in this many reads the clock, the owned nurseries and the run-wide exit.
const SAMPLE: u16 = 1024;

static NEVER: AtomicBool = AtomicBool::new(false);
static ALWAYS: AtomicBool = AtomicBool::new(true);

/// What compiled code reads about the run. Each entry from the interpreter ([`Vm::try_run_jit`],
/// [`Vm::run_callback`]) sets it, but for the cancel
/// flag, which the entry's first back-edge finds: a function with no loop never needs it. The party's cancel
/// scope and suppression cannot change before the entry leaves, because no helper runs the interpreter.
pub(super) struct JitRun {
    /// The party's cancel flag, or a constant ([`Vm::jit_cancel_flag`]).
    cancel: *const AtomicBool,
    /// The run's stop-the-world flag.
    stop: *const AtomicBool,
    /// Whether a run-wide halt may wait ([`quiesce::QuiesceState::run_halt_hint`]), or a constant `true`
    /// under GC stress, which collects at every call.
    halt: *const AtomicBool,
    /// What a call takes off the reduction budget ([`Vm::jit_call_cost`]).
    call_cost: u32,
    /// The heap's segment table (`vm/jit_access.rs`).
    pub(super) segs: *const Segment,
    /// The first slot of the run's literal table (`Vm::literals`).
    pub(super) literals: *const AtomicU32,
}

/// SAFETY: a `Vm` that moves to another thread is not in compiled code, and the next entry sets the
/// pointers again before anything reads them.
unsafe impl Send for JitRun {}

impl Default for JitRun {
    fn default() -> Self {
        JitRun {
            cancel: &ALWAYS,
            stop: &ALWAYS,
            halt: &ALWAYS,
            call_cost: 0,
            segs: std::ptr::null(),
            literals: std::ptr::null(),
        }
    }
}

/// The ops of one loop step, `target..=ip`: what a back-edge charges to the reduction budget.
fn step_cost(target: usize, ip: usize) -> u32 {
    (ip - target + 1).clamp(1, u32::MAX as usize) as u32
}

/// Go to `slow` when `test` holds. One branch per test: each is never taken on a quiet step, so it costs
/// less than joining them.
fn slow_if(bcx: &mut FunctionBuilder<'_>, test: Word, slow: Block) {
    let next = bcx.create_block();
    bcx.ins().brif(test, slow, &[], next, &[]);
    bcx.switch_to_block(next);
}

/// Go to `slow` when the flag that the `Vm` points to at `flag_at` is set, or a collection is due.
fn flags_or_gc_due(bcx: &mut FunctionBuilder<'_>, vm: Word, flag_at: usize, slow: Block) {
    let plain = MemFlagsData::trusted();
    // Atomic loads: another thread sets both flags.
    let flag = bcx.ins().load(types::I64, plain, vm, flag_at as i32);
    let flag = bcx.ins().atomic_load(types::I8, plain, flag);
    let stop_at = offset_of!(Vm, jit_run.stop) as i32;
    let stop = bcx.ins().load(types::I64, plain, vm, stop_at);
    let stop = bcx.ins().atomic_load(types::I8, plain, stop);
    let flags = bcx.ins().bor(flag, stop);
    slow_if(bcx, flags, slow);

    // `Heap::should_collect`'s fast test. A `--max-heap` run keeps `gc_check_at` at 0: always due.
    let heap = offset_of!(Vm, heap);
    let since_at = (heap + Heap::SINCE_GC) as i32;
    let since = bcx.ins().load(types::I64, plain, vm, since_at);
    let limit_at = (heap + Heap::GC_CHECK_AT) as i32;
    let limit = bcx.ins().load(types::I64, plain, vm, limit_at);
    let over = IntCC::UnsignedGreaterThanOrEqual;
    let collect = bcx.ins().icmp(over, since, limit);
    slow_if(bcx, collect, slow);
}

/// The checks of a call whose body is lowered in its caller: go to `slow` when one may be due, and else
/// charge the call. The slow path then does them all (`host_inline_call`).
pub(super) fn call_poll(bcx: &mut FunctionBuilder<'_>, vm: Word, slow: Block) {
    let plain = MemFlagsData::trusted();
    flags_or_gc_due(bcx, vm, offset_of!(Vm, jit_run.halt), slow);

    let depth_at = offset_of!(Vm, call_depth) as i32;
    let depth = bcx.ins().load(types::I64, plain, vm, depth_at);
    let full = IntCC::UnsignedGreaterThanOrEqual;
    let full = bcx.ins().icmp_imm_u(full, depth, MAX_CALL_DEPTH as i64);
    slow_if(bcx, full, slow);

    let reds_at = offset_of!(Vm, reds) as i32;
    let reds = bcx.ins().load(types::I32, plain, vm, reds_at);
    let cost_at = offset_of!(Vm, jit_run.call_cost) as i32;
    let cost = bcx.ins().load(types::I32, plain, vm, cost_at);
    let spent = bcx.ins().icmp(IntCC::UnsignedLessThan, reds, cost);
    slow_if(bcx, spent, slow);
    let left = bcx.ins().isub(reds, cost);
    bcx.ins().store(plain, left, vm, reds_at);
}

/// Emit the interpreter's loop back-edge checkpoint (`jump_checked`'s rungs plus the GC
/// safepoint) and leave the builder in the block execution continues in. A non-`OK` status returns
/// straight out of the compiled function: `HALT`/`YIELD` carry their meaning through `Vm::jit_halt`
/// / `Vm::jit_resume_ip`, and a nested frame's exhausted budget returns `CALL_YIELD` (the chain
/// materializes and resumes compiled; see `jit_back_edge`).
pub(super) fn back_edge_poll(
    module: &mut JITModule,
    bcx: &mut FunctionBuilder<'_>,
    helpers: &Helpers,
    vm: cranelift_codegen::ir::Value,
    span: Span,
    target: usize,
    ip: usize,
) {
    let plain = MemFlagsData::trusted();
    let slow = bcx.create_block();
    let cont = bcx.create_block();
    bcx.set_cold_block(slow);
    flags_or_gc_due(bcx, vm, offset_of!(Vm, jit_run.cancel), slow);

    let reds_at = offset_of!(Vm, reds) as i32;
    let reds = bcx.ins().load(types::I32, plain, vm, reds_at);
    let cost = i64::from(step_cost(target, ip));
    let spent = bcx.ins().icmp_imm_u(IntCC::UnsignedLessThan, reds, cost);
    slow_if(bcx, spent, slow);

    let tick_at = offset_of!(Vm, back_edge_tick) as i32;
    let tick = bcx.ins().load(types::I16, plain, vm, tick_at);
    let tick = bcx.ins().iadd_imm_s(tick, 1);
    let low = bcx.ins().band_imm_s(tick, i64::from(SAMPLE - 1));
    let sampled = bcx.ins().icmp_imm_s(IntCC::Equal, low, 0);
    slow_if(bcx, sampled, slow);

    bcx.ins().store(plain, tick, vm, tick_at);
    let left = bcx.ins().iadd_imm_s(reds, -cost);
    bcx.ins().store(plain, left, vm, reds_at);
    bcx.ins().jump(cont, &[]);

    bcx.switch_to_block(slow);
    let poll = declare(module, bcx, helpers.poll);
    let line = bcx.ins().iconst(types::I64, span.line as i64);
    let col = bcx.ins().iconst(types::I64, span.col as i64);
    let file = bcx.ins().iconst(types::I64, span.file as i64);
    let target = bcx.ins().iconst(types::I64, target as i64);
    let ip = bcx.ins().iconst(types::I64, ip as i64);
    let call = bcx.ins().call(poll, &[vm, line, col, file, target, ip]);
    let status = bcx.inst_results(call)[0];
    let non_ok = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
    let out = bcx.create_block();
    bcx.ins().brif(non_ok, out, &[], cont, &[]);
    bcx.switch_to_block(out);
    bcx.ins().return_(&[status]);
    bcx.switch_to_block(cont);
}

impl Vm {
    /// The state at a compiled entry: the first back-edge asks the helper.
    #[inline]
    pub(super) fn jit_run_state(&self) -> JitRun {
        JitRun {
            cancel: &ALWAYS,
            stop: self.gc_coord.stop_flag(),
            halt: if self.gc_stress {
                &ALWAYS
            } else {
                self.quiesce.run_halt_flag()
            },
            call_cost: self.jit_call_cost(),
            segs: self.heap.segs(),
            literals: self.literals.first(),
        }
    }

    /// What a call takes off the reduction budget: 1 at one runner, where only the budget lets a sibling
    /// run (`run_compiled`), else 0. A `Vm` with no scheduler never refills the budget.
    #[inline]
    pub(super) fn jit_call_cost(&self) -> u32 {
        u32::from(self.jit_one_runner && self.mn.is_some())
    }

    /// The flag each back-edge tests: the party's one live flag, a constant `false` when nothing can
    /// cancel it, and a constant `true` (each step asks the helper) for a check the inline code does not
    /// have: two or more flags, a step budget, GC stress.
    fn jit_cancel_flag(&self) -> *const AtomicBool {
        let mut flags = self.cancel_flags();
        if self.gc_stress || self.fuel.is_some() {
            &ALWAYS
        } else if self.cancel_suppressed() {
            &NEVER
        } else {
            match (flags.next(), flags.next()) {
                (None, _) => &NEVER,
                (Some(one), None) => Arc::as_ptr(one),
                (Some(_), Some(_)) => &ALWAYS,
            }
        }
    }

    /// The interpreter's loop back-edge checkpoint for compiled code. Mirrors
    /// [`Vm::jump_checked`]'s backward-jump rungs (sampled deadline, cancel/owned-fault halt,
    /// run-wide exit), then the per-op GC safepoint the dispatch loop runs, then the reduction
    /// budget. A fault is returned via `Vm::jit_halt`; an exhausted budget at the outermost
    /// compiled frame via `Vm::jit_resume_ip` (a nested frame yields its whole call chain there,
    /// materializing at the loop header — see the budget rung below).
    pub(super) fn jit_back_edge(&mut self, span: Span, target: usize, ip: usize) -> u64 {
        self.back_edge_tick = self.back_edge_tick.wrapping_add(1);
        let sampled = self.back_edge_tick.is_multiple_of(SAMPLE);
        if sampled && let Err(e) = self.deadline_halt(span) {
            self.jit_halt = Some(e);
            return HALT;
        }
        if let Some(e) = self.take_halt_at(span, sampled) {
            self.jit_halt = Some(e);
            return HALT;
        }
        if sampled && let Some(e) = self.exit_halt(span) {
            self.jit_halt = Some(e);
            return HALT;
        }
        self.gc_poll();
        self.jit_gc_check();
        if let Some(e) = self.jit_over_cap(span) {
            self.jit_halt = Some(e);
            return HALT;
        }
        if self.mn.is_some() {
            // The interpreter charges one reduction unit per dispatched op; a compiled loop body
            // dispatches none, so charge its op count here (`target..=ip`, the header through the
            // back-edge). The charge lands at the back-edge, so a body longer than one budget
            // overruns it by at most its own length.
            let cost = step_cost(target, ip);
            // The deterministic step budget (macro sandbox) charges the same op count, for the
            // same reason: compiled ops never reach the interpreter's per-op charge.
            if !self.charge_fuel(u64::from(cost)) {
                self.jit_halt = Some(self.fuel_err(span));
                return HALT;
            }
            if self.reds < cost {
                // Saturate: the dispatcher's own `reds == 0` check is what yields the fiber.
                self.reds = 0;
                if self.jit_nest == 0 {
                    self.jit_resume_ip = target;
                    return YIELD;
                }
                // A nested frame has no interpreter frame to park, so yield the chain, exactly like a
                // call-charge exhaustion: `run_compiled` materializes this frame parked at the
                // loop header (`target`, where the `Jump` would have landed — operands are synced
                // before the poll), the yield propagates to `try_run_jit`, and the deepest pending
                // frame resumes compiled at its header on the next slice.
                self.jit_resume_ip = target;
                return CALL_YIELD;
            }
            self.reds -= cost;
        }
        self.jit_run.cancel = self.jit_cancel_flag();
        OK
    }
}
