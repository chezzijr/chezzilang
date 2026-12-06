//! VM: the optional Cranelift JIT (feature `jit`) — DEC-301 Task 4 spike, Task 6 coverage.
//!
//! One proto shape, grown from `fib` in benchmark order: an all-integer function whose reachable
//! ops are locals (read, write, `+=`), `ConstInt`/`Nil`, `Add`/`Sub`/`Mul`/`Div`/`Mod`, the four
//! ordered compares, `Eq` on ints, `AsBool`, `Jump`/`JumpIfFalse` (a backward jump is a loop
//! back-edge and polls), `GetGlobalSlot`, `Call` (self or another eligible proto),
//! `CallPrint`/`Pop`, and `Return`. It is the smallest honest slice of the ABI in
//! [`docs/design/jit-abi.md`](../../../docs/design/jit-abi.md):
//!
//! - the frame's locals are the interpreter's `stack[base+i]` slots — compiled code never invents a
//!   private local file;
//! - every operand crossing an op boundary is on the same operand stack the GC walks;
//! - a call is charged to `call_depth` and polls for a collection at the same point the interpreter's
//!   `Op::Call` does; a loop back-edge runs the interpreter's own checkpoint (deadline, cancel,
//!   run-wide halt, GC collection, reduction budget) and leaves a pending fault for
//!   [`Vm::on_step_fault`];
//! - the compiled function returns through [`Vm::return_finish`], so `defer`s, `RetAction` and the
//!   operand-stack truncation stay the interpreter's one implementation.
//!
//! **Eligibility is a refusal, not a shipping arm** (ABI §4.6): a proto with any unsupported
//! reachable op, an out-of-range jump target, a backward `JumpIfFalse`, or a generator is never
//! compiled and simply runs interpreted. A compiled function that meets a non-inline int, an
//! arithmetic overflow, a non-int comparison, a zero divisor, a callee that is not an eligible proto,
//! or an out-of-range result **deopts**: the operand stack is left at that op's entry and
//! [`Vm::try_run_jit`] resumes the interpreter at that same instruction, with the locals the
//! compiled code already wrote. A deopt never restarts the proto, so no side effect replays; a
//! reduction yield re-enters the compiled loop at its header. The interpreter therefore stays the
//! engine of record for every input the spike does not cover.
//!
//! The `jit` feature is off the default build. With it on, eligible protos compile and run; a test
//! that needs the interpreter clears `Vm::jit_enabled`. Why each helper exists and what it owns is
//! in [`docs/design/jit-abi.md`] §10.

use super::*;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{AbiParam, Block, InstBuilder, UserFuncName, types};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};
use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::Arc;

/// A compiled function closed successfully.
const OK: u64 = 0;
/// A loop back-edge checkpoint captured a fault in `Vm::jit_halt`; the interpreter's fault funnel
/// (`Vm::on_step_fault`) must see it before any other step runs.
const HALT: u64 = 1;
/// The reduction budget ran out at the outermost compiled back-edge; resume the interpreter at
/// `Vm::jit_resume_ip` so the dispatcher can yield this fiber at its safepoint.
const YIELD: u64 = 2;
/// A deopt status carries the instruction to resume the interpreter at: `BAIL_BASE | ip`. At a
/// bail the operand stack is back at that op's entry state, so the interpreter runs exactly that
/// instruction — no restart, no replayed side effect. The compiled prologue bails at ip 0.
const BAIL_BASE: u64 = 1 << 32;
/// `host_pop_bool`: the popped value is `false` (true is [`OK`]).
const POPPED_FALSE: u64 = 1;
/// `host_pop_bool`: the popped value is not a bool (0/1 are the values).
const POPPED_NOT_BOOL: u64 = 2;

/// The C-ABI signature every compiled proto uses: `(vm, base, argc)` plus the proto's start
/// selector (`0` for the prologue, `ip + 1` for a loop header) and the frame's home module (the
/// `GetGlobalSlot` namespace) -> status.
const PARAMS: usize = 5;

/// A helper symbol the JIT imports. Its name is the JITBuilder key, so it is also what Cranelift
/// prints in a disassembly.
struct Helpers {
    push_int: FuncId,
    push_bits: FuncId,
    push_bool: FuncId,
    push_nil: FuncId,
    check_args: FuncId,
    load_local_bits: FuncId,
    store_local: FuncId,
    inc_local: FuncId,
    pop_bits: FuncId,
    pop_any: FuncId,
    as_bool: FuncId,
    pop_bool: FuncId,
    get_global: FuncId,
    call: FuncId,
    call_print: FuncId,
    poll: FuncId,
    ret: FuncId,
}

/// Per-proto compile state. `Compiled` holds the finalised entry point; the code it points at is
/// immutable and owned by the module, so the raw pointer is valid until this `Jit` drops.
#[derive(Clone, Copy)]
enum FuncState {
    Unknown,
    Ineligible,
    Compiled { ptr: *const u8, effects: Effects },
}

/// What a proto's compiled body can do that a caller must know before it invokes it directly.
#[derive(Clone, Copy, Default)]
struct Effects {
    /// A reachable op writes a parameter slot (slot < arity). A direct call then copies its argument
    /// words to `Vm::jit_saved_args` so a deopt can hand the interpreter the original arguments.
    writes_param: bool,
    /// A reachable op prints. Such a proto is never direct-called: a deopt would replay its output.
    prints: bool,
}

/// The feature-gated Cranelift JIT. One per `Vm` (a worker shell compiles lazily against its own
/// program handle; compiled code is immutable and program-derived, so every shell may keep its own).
pub(super) struct Jit {
    module: JITModule,
    helpers: Helpers,
    func_ctx: FunctionBuilderContext,
    funcs: Vec<FuncState>,
}

/// SAFETY: the only non-`Send` field is a `*const u8` to executable memory owned by `JITModule`,
/// which moves with this value. Compiled code reads only `Arc<Program>` data and the owning `Vm`'s
/// stack; a `Jit` is never shared across threads (each worker owns its `Vm`).
unsafe impl Send for Jit {}

impl Jit {
    #[allow(clippy::expect_used)] // a host Cranelift cannot target is a build/host error, not a run
    pub(super) fn new(program: &Program) -> Jit {
        let mut flags = settings::builder();
        // The x64 backend does not support co-located libcalls, and the spike calls Rust helpers
        // through the module's symbol table instead of PIC stubs.
        flags.set("use_colocated_libcalls", "false").expect("flag");
        flags.set("is_pic", "false").expect("flag");
        let isa = cranelift_native::builder()
            .unwrap_or_else(|msg| panic!("host machine is not supported by Cranelift: {msg}"))
            .finish(settings::Flags::new(flags))
            .expect("host ISA flags");
        let mut builder = JITBuilder::with_isa(isa, default_libcall_names());
        builder.symbol(
            "chezzi_jit_push_int",
            host_push_int as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_push_bits",
            host_push_bits as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_push_bool",
            host_push_bool as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_push_nil",
            host_push_nil as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_check_args",
            host_check_args as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_load_local_bits",
            host_load_local_bits as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_store_local",
            host_store_local as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_inc_local",
            host_inc_local as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_pop_bits",
            host_pop_bits as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_pop_any", host_pop_any as *const () as *const u8);
        builder.symbol("chezzi_jit_as_bool", host_as_bool as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_pop_bool",
            host_pop_bool as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_get_global",
            host_get_global as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_call", host_call as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_call_print",
            host_call_print as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_poll", host_poll as *const () as *const u8);
        builder.symbol("chezzi_jit_return", host_return as *const () as *const u8);
        let mut module = JITModule::new(builder);
        let helpers = Helpers {
            push_int: declare_helper(&mut module, "chezzi_jit_push_int", 2),
            push_bits: declare_helper(&mut module, "chezzi_jit_push_bits", 2),
            push_bool: declare_helper(&mut module, "chezzi_jit_push_bool", 2),
            push_nil: declare_helper(&mut module, "chezzi_jit_push_nil", 1),
            check_args: declare_helper(&mut module, "chezzi_jit_check_args", 3),
            load_local_bits: declare_helper(&mut module, "chezzi_jit_load_local_bits", 3),
            store_local: declare_helper(&mut module, "chezzi_jit_store_local", 4),
            inc_local: declare_helper(&mut module, "chezzi_jit_inc_local", 4),
            pop_bits: declare_helper(&mut module, "chezzi_jit_pop_bits", 2),
            pop_any: declare_helper(&mut module, "chezzi_jit_pop_any", 2),
            as_bool: declare_helper(&mut module, "chezzi_jit_as_bool", 1),
            pop_bool: declare_helper(&mut module, "chezzi_jit_pop_bool", 1),
            get_global: declare_helper(&mut module, "chezzi_jit_get_global", 3),
            call: declare_helper(&mut module, "chezzi_jit_call", 3),
            call_print: declare_helper(&mut module, "chezzi_jit_call_print", 5),
            poll: declare_helper(&mut module, "chezzi_jit_poll", 6),
            ret: declare_helper(&mut module, "chezzi_jit_return", 2),
        };
        Jit {
            module,
            helpers,
            func_ctx: FunctionBuilderContext::new(),
            funcs: vec![FuncState::Unknown; program.protos.len()],
        }
    }

    /// The finalised entry point for `pid`, compiling it once if this is its first call. `None`
    /// means the proto is (or became) ineligible; the interpreter runs it.
    fn entry(&mut self, program: &Program, pid: ProtoId) -> Option<*const u8> {
        match self.funcs[pid] {
            FuncState::Compiled { ptr, .. } => Some(ptr),
            FuncState::Ineligible => None,
            FuncState::Unknown => match self.compile(program, pid) {
                Ok((id, effects)) => {
                    if self.module.finalize_definitions().is_err() {
                        self.funcs[pid] = FuncState::Ineligible;
                        return None;
                    }
                    let ptr = self.module.get_finalized_function(id);
                    self.funcs[pid] = FuncState::Compiled { ptr, effects };
                    Some(ptr)
                }
                Err(_) => {
                    self.funcs[pid] = FuncState::Ineligible;
                    None
                }
            },
        }
    }

    /// The side effects of the compiled body `entry` returned for `pid`.
    fn effects(&self, pid: ProtoId) -> Effects {
        match self.funcs[pid] {
            FuncState::Compiled { effects, .. } => effects,
            FuncState::Unknown | FuncState::Ineligible => Effects::default(),
        }
    }

    fn compile(&mut self, program: &Program, pid: ProtoId) -> Result<(FuncId, Effects), ()> {
        let proto = &program.protos[pid];
        let reachable = reachable_ips(proto).ok_or(())?;
        if !reachable.iter().all(|&ip| op_supported(&proto.code[ip])) {
            return Err(());
        }
        // Filled in by the lowering arms that own each fact (see `Effects`).
        let mut effects = Effects::default();
        let mut sig = self.module.make_signature();
        for _ in 0..PARAMS {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let name = format!("chezzi_jit_proto_{pid}");
        let id = self
            .module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|_| ())?;

        let mut ctx = self.module.make_context();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(0, id.as_u32());

        {
            let mut bcx = FunctionBuilder::new(&mut ctx.func, &mut self.func_ctx);
            let entry = bcx.create_block();
            let bail = bcx.create_block();
            // Every bail names the instruction the interpreter resumes at.
            bcx.append_block_param(bail, types::I64);
            bcx.append_block_params_for_function_params(entry);
            bcx.switch_to_block(entry);
            let params = bcx.block_params(entry).to_vec();
            let (vm, base, argc, start, home) =
                (params[0], params[1], params[2], params[3], params[4]);
            let n_slots = proto.n_slots as i64;
            let floor = bcx.ins().iadd_imm_s(base, n_slots);

            let blocks: HashMap<usize, Block> = reachable
                .iter()
                .map(|&ip| (ip, bcx.create_block()))
                .collect();

            // Task 6 — a reduction `YIELD` resumes a compiled loop at its header, so the
            // function takes a start selector: `0` is the normal prologue, `ip + 1` a backward-jump
            // target. At a loop header every live value is already in a slot or on the operand
            // stack (ABI §8.3), so no prologue check is needed. Only `Jump` can target backwards
            // (`reachable_ips` refuses a backward `JumpIfFalse`).
            let mut headers: Vec<usize> = Vec::new();
            for &ip in &reachable {
                if let Op::Jump(t) = &proto.code[ip]
                    && *t <= ip
                    && !headers.contains(t)
                {
                    headers.push(*t);
                }
            }
            headers.sort_unstable();

            let prologue = bcx.create_block();
            let dispatch = bcx.create_block();
            let is_prologue = bcx.ins().icmp_imm_s(IntCC::Equal, start, 0);
            bcx.ins().brif(is_prologue, prologue, &[], dispatch, &[]);
            bcx.switch_to_block(dispatch);
            for &header in &headers {
                let hit = bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, start, (header + 1) as i64);
                let next = bcx.create_block();
                bcx.ins().brif(hit, blocks[&header], &[], next, &[]);
                bcx.switch_to_block(next);
            }
            // Not a header: hand the encoded ip back and let the interpreter run it.
            let unknown = bcx.ins().iadd_imm_s(start, (BAIL_BASE - 1) as i64);
            bcx.ins().return_(&[unknown]);

            bcx.switch_to_block(prologue);
            // The frame's arrival count must be the proto's exact arity: a short entry has
            // `JumpIfProvided` prologue ops, which are not in the supported set.
            let arity_ok = bcx.ins().icmp_imm_s(IntCC::Equal, argc, proto.arity as i64);
            let check = bcx.create_block();
            let prologue_bail = bcx.ins().iconst(types::I64, BAIL_BASE as i64);
            bcx.ins()
                .brif(arity_ok, check, &[], bail, &[barg(prologue_bail)]);
            bcx.switch_to_block(check);

            // Every parameter must be an inline int; the helpers below only lower that tag.
            let check_args = declare(&mut self.module, &mut bcx, self.helpers.check_args);
            let call = bcx.ins().call(check_args, &[vm, base, argc]);
            let status = bcx.inst_results(call)[0];
            let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);

            let first = blocks[&0];
            let again = bcx.create_block();
            bcx.ins()
                .brif(bad, bail, &[barg(prologue_bail)], again, &[]);
            bcx.switch_to_block(again);
            bcx.ins().jump(first, &[]);

            let mut ips: Vec<usize> = reachable.iter().copied().collect();
            ips.sort_unstable();
            for ip in ips {
                let block = blocks[&ip];
                bcx.switch_to_block(block);
                let next = match &proto.code[ip] {
                    Op::ConstInt(n) => {
                        let push = declare(&mut self.module, &mut bcx, self.helpers.push_int);
                        let imm = bcx.ins().iconst(types::I64, *n);
                        let call = bcx.ins().call(push, &[vm, imm]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::GetLocal(slot) => {
                        let load =
                            declare(&mut self.module, &mut bcx, self.helpers.load_local_bits);
                        let push = declare(&mut self.module, &mut bcx, self.helpers.push_bits);
                        let slot = bcx.ins().iconst(types::I64, *slot as i64);
                        let call = bcx.ins().call(load, &[vm, base, slot]);
                        let bits = bcx.inst_results(call)[0];
                        bcx.ins().call(push, &[vm, bits]);
                        let bad = none(&mut bcx);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::BinLocalConst { slot, val, kind } => {
                        let load =
                            declare(&mut self.module, &mut bcx, self.helpers.load_local_bits);
                        let slot = bcx.ins().iconst(types::I64, *slot as i64);
                        let call = bcx.ins().call(load, &[vm, base, slot]);
                        let bits = bcx.inst_results(call)[0];
                        let (int, bad) = int_of(&mut bcx, bits);
                        let rhs = bcx.ins().iconst(types::I64, *val);
                        lower_bin(
                            &mut self.module,
                            &mut bcx,
                            &self.helpers,
                            vm,
                            int,
                            rhs,
                            bad,
                            int,
                            rhs,
                            false,
                            *kind,
                            bail,
                            &blocks,
                            ip,
                        )
                    }
                    Op::BinLocalLocal { a, b, kind } => {
                        let load =
                            declare(&mut self.module, &mut bcx, self.helpers.load_local_bits);
                        let a = bcx.ins().iconst(types::I64, *a as i64);
                        let b = bcx.ins().iconst(types::I64, *b as i64);
                        let la = bcx.ins().call(load, &[vm, base, a]);
                        let lb = bcx.ins().call(load, &[vm, base, b]);
                        let la = bcx.inst_results(la)[0];
                        let lb = bcx.inst_results(lb)[0];
                        let (x, bx) = int_of(&mut bcx, la);
                        let (y, by) = int_of(&mut bcx, lb);
                        let bad = bcx.ins().bor(bx, by);
                        lower_bin(
                            &mut self.module,
                            &mut bcx,
                            &self.helpers,
                            vm,
                            x,
                            y,
                            bad,
                            x,
                            y,
                            false,
                            *kind,
                            bail,
                            &blocks,
                            ip,
                        )
                    }
                    Op::Add
                    | Op::Sub
                    | Op::Mul
                    | Op::Div
                    | Op::Mod
                    | Op::Lt
                    | Op::LtEq
                    | Op::Gt
                    | Op::GtEq => {
                        let pop = declare(&mut self.module, &mut bcx, self.helpers.pop_bits);
                        let rb = bcx.ins().call(pop, &[vm, floor]);
                        let lb = bcx.ins().call(pop, &[vm, floor]);
                        let rb = bcx.inst_results(rb)[0];
                        let lb = bcx.inst_results(lb)[0];
                        let (r, br) = int_of(&mut bcx, rb);
                        let (l, bl) = int_of(&mut bcx, lb);
                        let kind = if matches!(proto.code[ip], Op::Add) {
                            op::BinKind::Add
                        } else if matches!(proto.code[ip], Op::Sub) {
                            op::BinKind::Sub
                        } else if matches!(proto.code[ip], Op::Mul) {
                            op::BinKind::Mul
                        } else if matches!(proto.code[ip], Op::Div) {
                            op::BinKind::Div
                        } else if matches!(proto.code[ip], Op::Mod) {
                            op::BinKind::Mod
                        } else if matches!(proto.code[ip], Op::Lt) {
                            op::BinKind::Lt
                        } else if matches!(proto.code[ip], Op::LtEq) {
                            op::BinKind::LtEq
                        } else if matches!(proto.code[ip], Op::Gt) {
                            op::BinKind::Gt
                        } else if matches!(proto.code[ip], Op::GtEq) {
                            op::BinKind::GtEq
                        } else {
                            unreachable!("the arm's pattern admits only the stack binops")
                        };
                        let bad = bcx.ins().bor(bl, br);
                        lower_bin(
                            &mut self.module,
                            &mut bcx,
                            &self.helpers,
                            vm,
                            l,
                            r,
                            bad,
                            lb,
                            rb,
                            true,
                            kind,
                            bail,
                            &blocks,
                            ip,
                        )
                    }
                    Op::Eq => {
                        let pop = declare(&mut self.module, &mut bcx, self.helpers.pop_bits);
                        let rb = bcx.ins().call(pop, &[vm, floor]);
                        let lb = bcx.ins().call(pop, &[vm, floor]);
                        let rb = bcx.inst_results(rb)[0];
                        let lb = bcx.inst_results(lb)[0];
                        let (r, br) = int_of(&mut bcx, rb);
                        let (l, bl) = int_of(&mut bcx, lb);
                        let bad = bcx.ins().bor(bl, br);
                        let code = bcx.ins().iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
                        let deopt = bcx.create_block();
                        let ok = bcx.create_block();
                        bcx.ins().brif(bad, deopt, &[], ok, &[]);
                        bcx.switch_to_block(ok);
                        let eq = bcx.ins().icmp(IntCC::Equal, l, r);
                        let eq = bcx.ins().uextend(types::I64, eq);
                        let push = declare(&mut self.module, &mut bcx, self.helpers.push_bool);
                        let status = bcx.ins().call(push, &[vm, eq]);
                        let status = bcx.inst_results(status)[0];
                        let failed = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        let Some(next) = blocks.get(&(ip + 1)).copied() else {
                            return Err(());
                        };
                        bcx.ins().brif(failed, deopt, &[], next, &[]);
                        // A deopt restores the two popped operands in order, so the interpreter
                        // re-runs `Eq` with its exact entry stack.
                        bcx.switch_to_block(deopt);
                        let push = declare(&mut self.module, &mut bcx, self.helpers.push_bits);
                        bcx.ins().call(push, &[vm, lb]);
                        bcx.ins().call(push, &[vm, rb]);
                        bcx.ins().jump(bail, &[barg(code)]);
                        None
                    }
                    Op::SetLocal(slot) => {
                        effects.writes_param |= *slot < proto.arity;
                        let store = declare(&mut self.module, &mut bcx, self.helpers.store_local);
                        let slot = bcx.ins().iconst(types::I64, *slot as i64);
                        let call = bcx.ins().call(store, &[vm, base, slot, floor]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::IncLocal { slot, delta } => {
                        effects.writes_param |= *slot < proto.arity;
                        let inc = declare(&mut self.module, &mut bcx, self.helpers.inc_local);
                        let slot = bcx.ins().iconst(types::I64, *slot as i64);
                        let delta = bcx.ins().iconst(types::I64, *delta);
                        let call = bcx.ins().call(inc, &[vm, base, slot, delta]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::Pop => {
                        let pop = declare(&mut self.module, &mut bcx, self.helpers.pop_any);
                        let call = bcx.ins().call(pop, &[vm, floor]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::True | Op::False => {
                        let push = declare(&mut self.module, &mut bcx, self.helpers.push_bool);
                        let b = bcx
                            .ins()
                            .iconst(types::I64, matches!(&proto.code[ip], Op::True) as i64);
                        bcx.ins().call(push, &[vm, b]);
                        let bad = none(&mut bcx);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::Nil => {
                        let push = declare(&mut self.module, &mut bcx, self.helpers.push_nil);
                        bcx.ins().call(push, &[vm]);
                        let bad = none(&mut bcx);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::CallPrint(argc) => {
                        effects.prints = true;
                        let print = declare(&mut self.module, &mut bcx, self.helpers.call_print);
                        let span = proto.lines[ip];
                        let argc = bcx.ins().iconst(types::I64, *argc as i64);
                        let line = bcx.ins().iconst(types::I64, span.line as i64);
                        let col = bcx.ins().iconst(types::I64, span.col as i64);
                        let file = bcx.ins().iconst(types::I64, span.file as i64);
                        let call = bcx.ins().call(print, &[vm, argc, line, col, file]);
                        let status = bcx.inst_results(call)[0];
                        // A fault from a print hook is a captured halt; a refused argument is a
                        // deopt at this op (the print wrote nothing).
                        let ok = bcx.ins().icmp_imm_s(IntCC::Equal, status, OK as i64);
                        let halt = bcx.ins().icmp_imm_s(IntCC::Equal, status, HALT as i64);
                        let Some(next) = blocks.get(&(ip + 1)).copied() else {
                            return Err(());
                        };
                        let halt_block = bcx.create_block();
                        let bail_code =
                            bcx.ins().iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
                        bcx.ins().brif(ok, next, &[], halt_block, &[]);
                        bcx.switch_to_block(halt_block);
                        let out = bcx.create_block();
                        bcx.ins().brif(halt, out, &[], bail, &[barg(bail_code)]);
                        bcx.switch_to_block(out);
                        bcx.ins().return_(&[status]);
                        None
                    }
                    Op::AsBool => {
                        let as_bool = declare(&mut self.module, &mut bcx, self.helpers.as_bool);
                        let call = bcx.ins().call(as_bool, &[vm]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::Jump(t) => {
                        if *t <= ip {
                            back_edge_poll(
                                &mut self.module,
                                &mut bcx,
                                &self.helpers,
                                vm,
                                proto.lines[ip],
                                *t,
                                ip,
                            );
                        }
                        Some(blocks[t])
                    }
                    Op::JumpIfFalse(t) => {
                        let pop = declare(&mut self.module, &mut bcx, self.helpers.pop_bool);
                        let call = bcx.ins().call(pop, &[vm]);
                        let status = bcx.inst_results(call)[0];
                        let not_bool =
                            bcx.ins()
                                .icmp_imm_s(IntCC::Equal, status, POPPED_NOT_BOOL as i64);
                        let check = bcx.create_block();
                        let bail_code =
                            bcx.ins().iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
                        bcx.ins()
                            .brif(not_bool, bail, &[barg(bail_code)], check, &[]);
                        bcx.switch_to_block(check);
                        let is_false =
                            bcx.ins()
                                .icmp_imm_s(IntCC::Equal, status, POPPED_FALSE as i64);
                        let target = blocks[t];
                        let fallthrough = blocks[&(ip + 1)];
                        bcx.ins().brif(is_false, target, &[], fallthrough, &[]);
                        None
                    }
                    Op::GetGlobalSlot(slot) => {
                        let get = declare(&mut self.module, &mut bcx, self.helpers.get_global);
                        let slot = bcx.ins().iconst(types::I64, *slot as i64);
                        let call = bcx.ins().call(get, &[vm, home, slot]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::Call(argc) => {
                        let call_h = declare(&mut self.module, &mut bcx, self.helpers.call);
                        let argc = bcx.ins().iconst(types::I64, *argc as i64);
                        let call = bcx.ins().call(call_h, &[vm, argc, floor]);
                        let status = bcx.inst_results(call)[0];
                        // A halt propagates as-is (the callee's frame is gone; the fault funnel
                        // owns the stack). A refused call deopts at this `Call` op, whose
                        // `[callee, args]` host_call left in place. `YIELD` cannot happen below
                        // the outermost compiled frame.
                        let ok = bcx.ins().icmp_imm_s(IntCC::Equal, status, OK as i64);
                        let halt = bcx.ins().icmp_imm_s(IntCC::Equal, status, HALT as i64);
                        let Some(next) = blocks.get(&(ip + 1)).copied() else {
                            return Err(());
                        };
                        let defer = bcx.create_block();
                        let bail_code =
                            bcx.ins().iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
                        bcx.ins().brif(ok, next, &[], defer, &[]);
                        bcx.switch_to_block(defer);
                        let out = bcx.create_block();
                        bcx.ins().brif(halt, out, &[], bail, &[barg(bail_code)]);
                        bcx.switch_to_block(out);
                        bcx.ins().return_(&[status]);
                        None
                    }
                    Op::Return => {
                        let ret = declare(&mut self.module, &mut bcx, self.helpers.ret);
                        bcx.ins().call(ret, &[vm, floor]);
                        let ok = bcx.ins().iconst(types::I64, OK as i64);
                        bcx.ins().return_(&[ok]);
                        None
                    }
                    // `op_supported` admitted it, so this is unreachable; making it a bail keeps
                    // the match exhaustive without a wildcard arm.
                    Op::ConstFloat(_)
                    | Op::ConstStr(_)
                    | Op::ConstBytes(_)
                    | Op::Assert { .. }
                    | Op::LoadBuiltin(_)
                    | Op::DefineGlobalSlot(_)
                    | Op::SetGlobalSlot(_)
                    | Op::GetCaptured(_)
                    | Op::Neg
                    | Op::Not
                    | Op::NotEq
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::Contains
                    | Op::AsInt
                    | Op::JumpIfFalseKeep(_)
                    | Op::JumpIfTrueKeep(_)
                    | Op::PushHandler(_)
                    | Op::PopHandler
                    | Op::CallMethod { .. }
                    | Op::CallHook { .. }
                    | Op::CallStatic { .. }
                    | Op::CallStaticDyn { .. }
                    | Op::CallBuiltin(..)
                    | Op::CallNativeStatic(..)
                    | Op::CallPrintSep { .. }
                    | Op::Yield
                    | Op::DeferCall(_)
                    | Op::DeferMethod(..)
                    | Op::EnterDeferScope
                    | Op::LeaveDeferScope
                    | Op::DrainHandlerDefers
                    | Op::Drain(_)
                    | Op::Try
                    | Op::JsonDecode(_)
                    | Op::JsonToValue
                    | Op::ErrorOrigin
                    | Op::NewList(_)
                    | Op::NewTuple(_)
                    | Op::NewMap(_)
                    | Op::NewSet(_)
                    | Op::NewStruct(..)
                    | Op::NewCell
                    | Op::CellLoad
                    | Op::CellStore
                    | Op::NewEnum { .. }
                    | Op::MakeFunc(_)
                    | Op::MakeFuncIn(_)
                    | Op::MakeMethodFunc { .. }
                    | Op::JumpIfProvided(..)
                    | Op::MakeCffi(_)
                    | Op::MakeClosure(..)
                    | Op::GetField { .. }
                    | Op::GetIndex
                    | Op::SliceRange
                    | Op::SetField { .. }
                    | Op::SetIndex
                    | Op::Dup
                    | Op::Dup2
                    | Op::ToStr
                    | Op::ToStrFmt(_)
                    | Op::BuildStr(_)
                    | Op::ListClone
                    | Op::ArrLen
                    | Op::HasNextHook
                    | Op::IsGenerator
                    | Op::IsCursor
                    | Op::IterableToCursor
                    | Op::IsChannel
                    | Op::ChanRecvOrClosed
                    | Op::EnsureEnum(_)
                    | Op::MatchArm { .. }
                    | Op::MatchNoArm(_)
                    | Op::EnterNursery
                    | Op::JoinNursery
                    | Op::ReclaimNursery
                    | Op::SpawnCall(..)
                    | Op::SpawnRecv(..)
                    | Op::SpawnBlock(..)
                    | Op::WaitPoll(_)
                    | Op::NewChannel(_)
                    | Op::NewShared
                    | Op::NewRwShared
                    | Op::NewAtomic
                    | Op::NewAtomicInt => {
                        // `op_supported` rejects these before codegen; a deopt at this op is the
                        // safe answer if that ever drifts.
                        let code = bcx.ins().iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
                        bcx.ins().jump(bail, &[barg(code)]);
                        None
                    }
                };
                if let Some(next) = next {
                    bcx.ins().jump(next, &[]);
                }
            }

            bcx.switch_to_block(bail);
            let code = bcx.block_params(bail)[0];
            bcx.ins().return_(&[code]);
            bcx.seal_all_blocks();
            bcx.finalize(self.module.target_config());
        }

        self.module.define_function(id, &mut ctx).map_err(|_| ())?;
        self.module.clear_context(&mut ctx);
        Ok((id, effects))
    }
}

/// A block argument from a plain value (the bail block's only parameter).
fn barg(v: cranelift_codegen::ir::Value) -> cranelift_codegen::ir::BlockArg {
    cranelift_codegen::ir::BlockArg::Value(v)
}

/// Declare a helper's `FuncRef` in the function currently being built.
fn declare(
    module: &mut JITModule,
    bcx: &mut FunctionBuilder<'_>,
    id: FuncId,
) -> cranelift_codegen::ir::FuncRef {
    module.declare_func_in_func(id, bcx.func)
}

/// Declare an extern helper: `arity` I64 parameters and one I64 status.
fn declare_helper(module: &mut JITModule, name: &str, arity: usize) -> FuncId {
    let mut sig = module.make_signature();
    for _ in 0..arity {
        sig.params.push(AbiParam::new(types::I64));
    }
    sig.returns.push(AbiParam::new(types::I64));
    module
        .declare_function(name, Linkage::Import, &sig)
        .expect("declare JIT helper")
}

/// The fallthrough target (or a jump target) after an op that continues: the block for `ip + 1`.
/// A failed op deopts to `ip` itself (the operand stack is back at its entry state).
fn next_of(
    blocks: &HashMap<usize, Block>,
    ip: usize,
    bcx: &mut FunctionBuilder<'_>,
    bail: Block,
    bad: cranelift_codegen::ir::Value,
) -> Option<Block> {
    let next = *blocks.get(&(ip + 1))?;
    let code = bcx.ins().iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
    bcx.ins().brif(bad, bail, &[barg(code)], next, &[]);
    None
}

/// A `false` failure flag, for an op that cannot fail.
fn none(bcx: &mut FunctionBuilder<'_>) -> cranelift_codegen::ir::Value {
    bcx.ins().iconst(types::I8, 0)
}

/// The `IntCC` for an ordered compare, or `None` for arithmetic.
fn ordered_cc(kind: crate::base::op::BinKind) -> Option<IntCC> {
    use crate::base::op::BinKind;
    match kind {
        BinKind::Lt => Some(IntCC::SignedLessThan),
        BinKind::LtEq => Some(IntCC::SignedLessThanOrEqual),
        BinKind::Gt => Some(IntCC::SignedGreaterThan),
        BinKind::GtEq => Some(IntCC::SignedGreaterThanOrEqual),
        BinKind::Add | BinKind::Sub | BinKind::Mul | BinKind::Div | BinKind::Mod => None,
    }
}

/// Lower one binary op over two decoded ints (fused or stack form). Ordering pushes a bool;
/// `Add`/`Sub`/`Mul` push the checked result; `Div`/`Mod` bail on a zero divisor *before* the
/// trapping machine instruction runs. `popped` says the two operands came off the operand stack: a
/// deopt then pushes their raw words back, so the interpreter resumes at this very op with its exact
/// entry stack and no side effect replays.
#[allow(clippy::too_many_arguments)]
fn lower_bin(
    module: &mut JITModule,
    bcx: &mut FunctionBuilder<'_>,
    helpers: &Helpers,
    vm: cranelift_codegen::ir::Value,
    l: cranelift_codegen::ir::Value,
    r: cranelift_codegen::ir::Value,
    bad0: cranelift_codegen::ir::Value,
    lbits: cranelift_codegen::ir::Value,
    rbits: cranelift_codegen::ir::Value,
    popped: bool,
    kind: crate::base::op::BinKind,
    bail: Block,
    blocks: &HashMap<usize, Block>,
    ip: usize,
) -> Option<Block> {
    use crate::base::op::BinKind;
    let code = bcx.ins().iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
    let deopt = bcx.create_block();
    let next = *blocks.get(&(ip + 1))?;

    if let Some(cc) = ordered_cc(kind) {
        let ok = bcx.create_block();
        bcx.ins().brif(bad0, deopt, &[], ok, &[]);
        bcx.switch_to_block(ok);
        let push = declare(module, bcx, helpers.push_bool);
        let cmp = bcx.ins().icmp(cc, l, r);
        let cmp = bcx.ins().uextend(types::I64, cmp);
        let call = bcx.ins().call(push, &[vm, cmp]);
        let status = bcx.inst_results(call)[0];
        let failed = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
        bcx.ins().brif(failed, deopt, &[], next, &[]);
    } else {
        match kind {
            BinKind::Div | BinKind::Mod => {
                // `int_of` admits only inline ints (|v| ≤ 2^62), so `i64::MIN / -1` cannot occur and
                // a zero divisor is the only input that traps the machine instruction. The guard
                // must branch, not `select`: the latter still evaluates the `sdiv`. The quotient can
                // still leave the inline range (`INT_MIN_INLINE / -1`), so `push_int` re-tests it.
                let zero = bcx.ins().icmp_imm_s(IntCC::Equal, r, 0);
                let bad = bcx.ins().bor(bad0, zero);
                // The machine instruction traps on a zero divisor, so the guard must branch before
                // it runs — a `select` would still evaluate the `sdiv`.
                let ok = bcx.create_block();
                bcx.ins().brif(bad, deopt, &[], ok, &[]);
                bcx.switch_to_block(ok);
                let value = if matches!(kind, BinKind::Div) {
                    bcx.ins().sdiv(l, r)
                } else {
                    bcx.ins().srem(l, r)
                };
                // `push_int` re-tests the inline range: a quotient can leave it
                // (`INT_MIN_INLINE / -1`), and a deopt there re-runs this op interpreted.
                let push = declare(module, bcx, helpers.push_int);
                let call = bcx.ins().call(push, &[vm, value]);
                let status = bcx.inst_results(call)[0];
                let failed = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                bcx.ins().brif(failed, deopt, &[], next, &[]);
            }
            BinKind::Add | BinKind::Sub | BinKind::Mul => {
                let (value, overflow) = int_bin(bcx, l, r, kind);
                let bad = bcx.ins().bor(bad0, overflow);
                let ok = bcx.create_block();
                bcx.ins().brif(bad, deopt, &[], ok, &[]);
                bcx.switch_to_block(ok);
                let push = declare(module, bcx, helpers.push_int);
                let call = bcx.ins().call(push, &[vm, value]);
                let status = bcx.inst_results(call)[0];
                let failed = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                bcx.ins().brif(failed, deopt, &[], next, &[]);
            }
            BinKind::Lt | BinKind::LtEq | BinKind::Gt | BinKind::GtEq => {
                unreachable!("ordered compares return above")
            }
        }
    }

    bcx.switch_to_block(deopt);
    if popped {
        let push = declare(module, bcx, helpers.push_bits);
        bcx.ins().call(push, &[vm, lbits]);
        bcx.ins().call(push, &[vm, rbits]);
    }
    bcx.ins().jump(bail, &[barg(code)]);
    None
}

/// Emit the interpreter's loop back-edge checkpoint (`jump_checked`'s rungs plus the GC
/// safepoint) and leave the builder in the block execution continues in. A non-`OK` status returns
/// straight out of the compiled function: `HALT`/`YIELD` carry their meaning through `Vm::jit_halt`
/// / `Vm::jit_resume_ip`, and a nested frame's exhausted budget is a deopt at `ip`.
fn back_edge_poll(
    module: &mut JITModule,
    bcx: &mut FunctionBuilder<'_>,
    helpers: &Helpers,
    vm: cranelift_codegen::ir::Value,
    span: crate::lexer::Span,
    target: usize,
    ip: usize,
) {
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
    let cont = bcx.create_block();
    bcx.ins().brif(non_ok, out, &[], cont, &[]);
    bcx.switch_to_block(out);
    bcx.ins().return_(&[status]);
    bcx.switch_to_block(cont);
}

/// Decode an inline-int `Value` word to i64, plus a "not an inline int" flag.
fn int_of(
    bcx: &mut FunctionBuilder<'_>,
    bits: cranelift_codegen::ir::Value,
) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
    let tag = bcx.ins().band_imm_s(bits, 1);
    let not_int = bcx.ins().icmp_imm_s(IntCC::NotEqual, tag, 1);
    let n = bcx.ins().sshr_imm_s(bits, 1);
    (n, not_int)
}

/// One int arithmetic op in the VM's exact domain: a checked `i64` operation followed by the
/// inline `±2^62` range test. Overflow or an unboxable result sets the failure flag (the
/// interpreter takes over and produces the same value or fault).
fn int_bin(
    bcx: &mut FunctionBuilder<'_>,
    l: cranelift_codegen::ir::Value,
    r: cranelift_codegen::ir::Value,
    kind: crate::base::op::BinKind,
) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
    use crate::base::op::BinKind;
    let (value, overflow) = match kind {
        BinKind::Add => bcx.ins().sadd_overflow(l, r),
        BinKind::Sub => bcx.ins().ssub_overflow(l, r),
        BinKind::Mul => bcx.ins().smul_overflow(l, r),
        // `int_bin` is only called for arithmetic; ordering is emitted by its caller.
        BinKind::Div | BinKind::Mod | BinKind::Lt | BinKind::LtEq | BinKind::Gt | BinKind::GtEq => {
            (l, none(bcx))
        }
    };
    let below = bcx
        .ins()
        .icmp_imm_s(IntCC::SignedLessThan, value, Value::INT_MIN_INLINE);
    let above = bcx
        .ins()
        .icmp_imm_s(IntCC::SignedGreaterThan, value, Value::INT_MAX_INLINE);
    let out = bcx.ins().bor(below, above);
    let bad = bcx.ins().bor(overflow, out);
    (value, bad)
}

/// The reachable instruction indices from 0, or `None` when the shape is not eligible: an
/// out-of-range jump target, a backward `JumpIfFalse`, an unreachable fall-off, or an empty body. A
/// backward `Jump` is a loop back-edge; its edge is lowered to a safepoint (`back_edge_poll`). The
/// compiler patches every `JumpIfFalse` forward (loops branch with a backward `Jump`), so a backward
/// one is a shape no lowering needs to survive — its `YIELD` resume would land on the false target
/// with the condition already popped.
fn reachable_ips(proto: &crate::base::op::Proto) -> Option<HashSet<usize>> {
    if proto.is_generator || proto.code.is_empty() {
        return None;
    }
    let code = &proto.code;
    let mut seen = HashSet::new();
    let mut work = vec![0usize];
    while let Some(ip) = work.pop() {
        if ip >= code.len() {
            return None;
        }
        if !seen.insert(ip) {
            continue;
        }
        if matches!(&code[ip], Op::Return) {
            continue;
        }
        if let Op::Jump(t) = &code[ip] {
            if *t >= code.len() {
                return None;
            }
            work.push(*t);
        } else if let Op::JumpIfFalse(t) = &code[ip] {
            if *t >= code.len() || *t <= ip {
                return None;
            }
            work.push(*t);
            work.push(ip + 1);
        } else {
            work.push(ip + 1);
        }
    }
    Some(seen)
}

/// The one op set the spike lowers. Everything else (mutation of globals, hooks, containers,
/// floats, builtins) is a deterministic refusal.
fn op_supported(op: &Op) -> bool {
    use crate::base::op::BinKind;
    matches!(
        op,
        Op::ConstInt(_)
            | Op::True
            | Op::False
            | Op::Nil
            | Op::Pop
            | Op::GetLocal(_)
            | Op::SetLocal(_)
            | Op::IncLocal { .. }
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Lt
            | Op::LtEq
            | Op::Gt
            | Op::GtEq
            | Op::Eq
            | Op::AsBool
            | Op::Jump(_)
            | Op::JumpIfFalse(_)
            | Op::GetGlobalSlot(_)
            | Op::Call(_)
            | Op::CallPrint(_)
            | Op::Return
    ) || matches!(
        op,
        Op::BinLocalConst { kind, .. } | Op::BinLocalLocal { kind, .. }
            if matches!(
                kind,
                BinKind::Add
                    | BinKind::Sub
                    | BinKind::Mul
                    | BinKind::Div
                    | BinKind::Mod
                    | BinKind::Lt
                    | BinKind::LtEq
                    | BinKind::Gt
                    | BinKind::GtEq
            )
    )
}

// ===== helpers called from compiled code =====
//
// Each receives the running `Vm` as a raw pointer. The compiled function was entered from
// `Vm::try_run_jit`, which passes its own `self`; the helpers touch only the operand stack, the
// current frame, `call_depth` and the GC door. `host_call` polls before a nested call, exactly as a
// dispatched `Op::Call` does; `host_poll` runs the interpreter's back-edge checkpoint. A helper that
// can fail restores the operand stack to the op's entry before it returns a deopt status.

extern "C" fn host_push_int(vm: *mut Vm, n: i64) -> u64 {
    let vm = unsafe { &mut *vm };
    if !(Value::INT_MIN_INLINE..=Value::INT_MAX_INLINE).contains(&n) {
        return BAIL_BASE;
    }
    vm.stack.push(Value::int(n));
    OK
}

extern "C" fn host_push_bits(vm: *mut Vm, bits: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    vm.stack.push(Value::from_bits(bits));
    OK
}

extern "C" fn host_push_bool(vm: *mut Vm, b: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    vm.stack.push(Value::bool(b != 0));
    OK
}

extern "C" fn host_check_args(vm: *mut Vm, base: u64, argc: u64) -> u64 {
    let vm = unsafe { &*vm };
    let (base, argc) = (base as usize, argc as usize);
    let Some(end) = base.checked_add(argc) else {
        return BAIL_BASE;
    };
    if end > vm.stack.len() || !vm.stack[base..end].iter().all(|v| v.is_int()) {
        return BAIL_BASE;
    }
    OK
}

extern "C" fn host_load_local_bits(vm: *mut Vm, base: u64, slot: u64) -> u64 {
    let vm = unsafe { &*vm };
    let at = (base as usize).checked_add(slot as usize);
    at.and_then(|at| vm.stack.get(at))
        .map_or(0, |v| v.to_bits())
}

extern "C" fn host_pop_bits(vm: *mut Vm, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    if vm.stack.len() <= floor as usize {
        return 0; // an `Obj` tag, so the caller's int guard rejects it
    }
    vm.stack.pop().map_or(0, |v| v.to_bits())
}

extern "C" fn host_as_bool(vm: *mut Vm) -> u64 {
    let vm = unsafe { &*vm };
    match vm.stack.last().and_then(|v| v.as_bool()) {
        Some(_) => OK,
        None => BAIL_BASE,
    }
}

extern "C" fn host_pop_bool(vm: *mut Vm) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(v) = vm.stack.pop() else {
        return POPPED_NOT_BOOL;
    };
    match v.as_bool() {
        Some(true) => OK,
        Some(false) => POPPED_FALSE,
        None => {
            // Put the non-bool back: a deopt resumes at the operator with its entry stack.
            vm.stack.push(v);
            POPPED_NOT_BOOL
        }
    }
}

extern "C" fn host_push_nil(vm: *mut Vm) -> u64 {
    let vm = unsafe { &mut *vm };
    vm.stack.push(Value::nil());
    OK
}

extern "C" fn host_store_local(vm: *mut Vm, base: u64, slot: u64, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(at) = (base as usize).checked_add(slot as usize) else {
        return BAIL_BASE;
    };
    if vm.stack.len() <= floor as usize || at >= vm.stack.len() {
        return BAIL_BASE;
    }
    let v = vm.stack.pop().unwrap();
    vm.stack[at] = v;
    OK
}

/// `IncLocal{slot,delta}` for an inline-int local: the interpreter's checked add and inline
/// range test. A non-int local, an i64 overflow, or a wide result bails — the interpreter re-runs
/// the op, boxes the wide result or raises the same fault.
extern "C" fn host_inc_local(vm: *mut Vm, base: u64, slot: u64, delta: i64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(at) = (base as usize).checked_add(slot as usize) else {
        return BAIL_BASE;
    };
    let Some(cur) = vm.stack.get(at).copied() else {
        return BAIL_BASE;
    };
    let Some(x) = cur.as_int_inline() else {
        return BAIL_BASE;
    };
    let Some(Ok(v)) = crate::ast::consteval::int_binop(crate::ast::BinaryOp::Add, x, delta) else {
        return BAIL_BASE;
    };
    if !(Value::INT_MIN_INLINE..=Value::INT_MAX_INLINE).contains(&v) {
        return BAIL_BASE;
    }
    vm.stack[at] = Value::int(v);
    OK
}

extern "C" fn host_pop_any(vm: *mut Vm, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    if vm.stack.len() <= floor as usize {
        return BAIL_BASE;
    }
    vm.stack.pop();
    OK
}

/// `CallPrint`: only arguments with a hook-free render (inline int, bool, nil) reach the interpreter's
/// print routine; anything else bails *before* writing. `flat = false` so a render can never park
/// this compiled Rust frame. A dead stdout returns the halt the interpreter would raise.
extern "C" fn host_call_print(vm: *mut Vm, argc: u64, line: u64, col: u64, file: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let argc = argc as usize;
    if vm.stack.len() < argc {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    if !vm.stack[at..]
        .iter()
        .all(|v| v.as_int_inline().is_some() || v.as_bool().is_some() || v.is_nil())
    {
        return BAIL_BASE;
    }
    let span = crate::lexer::Span {
        line: line as u32,
        col: col as u32,
        file: file as u32,
    };
    let program = Arc::clone(&vm.program);
    let [sep, end] = &program.print_defaults;
    match vm.do_print_sep(argc, false, sep, end, false, span) {
        Ok(()) => OK,
        Err(e) => {
            vm.jit_halt = Some(e);
            HALT
        }
    }
}

/// The loop back-edge checkpoint. Runs the interpreter's own rungs and leaves a fault in
/// `Vm::jit_halt` (or a resume point in `Vm::jit_resume_ip`) for [`Vm::try_run_jit`]. `ip` is the
/// backward jump itself: a nested compiled frame deopts there when its budget is spent.
extern "C" fn host_poll(vm: *mut Vm, line: u64, col: u64, file: u64, target: u64, ip: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let span = crate::lexer::Span {
        line: line as u32,
        col: col as u32,
        file: file as u32,
    };
    vm.jit_back_edge(span, target as usize, ip as usize)
}

extern "C" fn host_get_global(vm: *mut Vm, home: u64, slot: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let span = vm.frames.last().map_or(Span::RUNTIME, |f| f.call_span);
    match vm.read_slot(GcRef(home as u32), slot as u32, span) {
        Ok(v) => {
            vm.stack.push(v);
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// `Call` — run the callee directly when it is an eligible, print-free proto. The callee is the
/// value under the arguments, so only the argument count and the caller's operand floor are needed.
extern "C" fn host_call(vm: *mut Vm, argc: u64, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let (argc, floor) = (argc as usize, floor as usize);
    if vm.stack.len() < floor + argc + 1 {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    let callee_idx = at - 1;
    let callee = vm.stack[callee_idx];
    let callee = match callee.as_obj() {
        Some(h) => match vm.heap.get(h) {
            Obj::Func { proto, home } => Some((*proto, *home)),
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
            | Obj::Closure { .. }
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
            | Obj::Listener(_)
            | Obj::Writer(_)
            | Obj::Reader(_)
            | Obj::Generator(_) => None,
        },
        None => None,
    };
    let Some((callee_pid, home)) = callee else {
        return BAIL_BASE;
    };
    if vm.program.protos[callee_pid].arity != argc {
        return BAIL_BASE;
    }
    if !vm.stack[at..at + argc].iter().all(|v| v.is_int()) {
        return BAIL_BASE;
    }
    // The callee may not have been compiled yet: `entry` compiles it lazily against this VM's
    // module. A refusal (ineligible) bails the caller; the interpreter then enters the callee's
    // frame at `ip == 0` and compiles it on a later attempt.
    let Some(ptr) = vm
        .jit
        .as_mut()
        .and_then(|j| j.entry(&vm.program, callee_pid))
    else {
        return BAIL_BASE;
    };
    let effects = vm
        .jit
        .as_ref()
        .map_or_else(Effects::default, |j| j.effects(callee_pid));
    // A callee that prints is never run in this virtual frame: if it deopted, the interpreter would
    // replay that output when it re-runs the call. Refusing here makes the interpreter perform the
    // call, so the callee gets its own frame and resumes at its failing op. `fib`/`is_prime` print
    // nothing, and a safe callee that calls a printing one deopts before that call runs.
    if effects.prints {
        return BAIL_BASE;
    }
    // Charge and bound the call through the interpreter's own entry guard: it bumps
    // `call_depth`, reads the run-wide halt (`os.exit`, `--max-heap`, a deadlock verdict) and
    // raises the one depth error. A refused entry bails to the interpreter, which re-runs the
    // proto and raises the same fault at the same point.
    let span = vm.frames.last().map_or(Span::RUNTIME, |f| f.call_span);
    if vm.frame_depth_guard(true, span).is_err() {
        return BAIL_BASE;
    }
    vm.gc_poll();
    vm.jit_gc_check();
    let n_slots = vm.program.protos[callee_pid].n_slots;
    while vm.stack.len() < at + n_slots {
        vm.stack.push(Value::nil());
    }
    // The callee's slots are the argument words themselves, so a callee that writes a parameter
    // would leave the mutated value where the interpreter re-reads the arguments on a deopt. Copy
    // the words (inline ints, so no GC root) aside and put them back at `at..at + argc`.
    let saved = if effects.writes_param {
        let mark = vm.jit_saved_args.len();
        for i in 0..argc {
            let bits = vm.stack[at + i].to_bits();
            vm.jit_saved_args.push(bits);
        }
        Some(mark)
    } else {
        None
    };
    // SAFETY: `ptr` is a finalised function of `vm.jit`'s module with this exact signature.
    let f: extern "C" fn(*mut Vm, u64, u64, u64, u64) -> u64 = unsafe { mem::transmute(ptr) };
    vm.jit_nest += 1;
    let status = f(vm as *mut Vm, at as u64, argc as u64, 0, home.0 as u64);
    vm.jit_nest -= 1;
    vm.call_depth -= 1;
    if let Some(mark) = saved {
        if status >= BAIL_BASE {
            for i in 0..argc {
                vm.stack[at + i] = Value::from_bits(vm.jit_saved_args[mark + i]);
            }
        }
        vm.jit_saved_args.truncate(mark);
    }
    if status == OK
        && let Some(result) = vm.stack.pop()
    {
        vm.stack.truncate(callee_idx);
        vm.stack.push(result);
    } else if status >= BAIL_BASE {
        // The callee deopted at its own op. Its slots and operand stack are discarded; the
        // caller deopts at the `Call` op and the interpreter redoes the call.
        vm.stack.truncate(at + argc);
    }
    status
}

extern "C" fn host_return(vm: *mut Vm, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    if let Some(value) = vm.stack.pop() {
        vm.stack.truncate(floor as usize);
        vm.stack.push(value);
    }
    vm.jit_gc_check();
    OK
}

impl Vm {
    /// The interpreter dispatch loop's per-op collection check (`gc_stress || should_collect()`),
    /// for a compiled call or return safepoint. `gc_poll` (the stop handshake) is the caller's.
    /// `--max-heap`'s over-cap check stays at the back-edge poll (ABI §8.3 item 8).
    fn jit_gc_check(&mut self) -> bool {
        if self.gc_stress || self.heap.should_collect() {
            self.gc_collect();
            return true;
        }
        false
    }

    /// The interpreter's loop back-edge checkpoint for compiled code. Mirrors
    /// [`Vm::jump_checked`]'s backward-jump rungs (sampled deadline, cancel/owned-fault halt,
    /// run-wide exit), then the per-op GC safepoint the dispatch loop runs, then the reduction
    /// budget. A fault is returned via `Vm::jit_halt`; an exhausted budget at the outermost
    /// compiled frame via `Vm::jit_resume_ip` (a nested frame deopts so the interpreter re-enters
    /// the call as a frame whose own back-edge can yield).
    fn jit_back_edge(&mut self, span: Span, target: usize, ip: usize) -> u64 {
        self.back_edge_tick = self.back_edge_tick.wrapping_add(1);
        let sampled = self.back_edge_tick.is_multiple_of(1024);
        if sampled
            && let Some(dl) = self.deadline
            && std::time::Instant::now() >= dl
        {
            self.jit_halt = Some(exec::timed_out_err(self.timeout_ms, span));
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
        if self.jit_gc_check() && self.heap.over_cap() {
            self.jit_halt = Some(self.quiesce.over_memory_trip(self.heap.mem_cap(), span));
            return HALT;
        }
        if self.mn.is_some() {
            // The interpreter charges one reduction unit per dispatched op; a compiled loop body
            // dispatches none, so charge its op count here (`target..=ip`, the header through the
            // back-edge). The charge lands at the back-edge, so a body longer than one budget
            // overruns it by at most its own length.
            let cost = (ip - target + 1).clamp(1, u32::MAX as usize) as u32;
            if self.reds < cost {
                // Saturate: the dispatcher's own `reds == 0` check is what yields the fiber.
                self.reds = 0;
                if self.jit_nest == 0 {
                    self.jit_resume_ip = target;
                    return YIELD;
                }
                // A nested frame has no interpreter resume point of its own: deopt at the back-edge
                // jump, and the interpreter re-enters the call as an outer frame that can yield.
                return BAIL_BASE | ip as u64;
            }
            self.reds -= cost;
        }
        OK
    }

    /// Run `pid`'s compiled proto for the current frame, from `entry_ip` (`0`, or a loop header a
    /// `YIELD` resumed at). `Ok(true)` means the dispatcher should continue (a return, a handled
    /// fault, or a yield that needs the loop top); `Ok(false)` means the frame's `ip` now names an
    /// instruction to run interpreted (a deopt).
    pub(super) fn try_run_jit(
        &mut self,
        pid: ProtoId,
        base_level: usize,
        entry_ip: usize,
    ) -> Result<bool, RuntimeError> {
        if !self.jit_enabled {
            return Ok(false);
        }
        // `DRAIN_PROTO`/`STEP_PROTO` are above every `Program::protos` index, and a drain frame
        // starts at `ip == 0` like a real proto. They are the interpreter's own trampolines, not
        // compiled candidates.
        if pid >= self.program.protos.len() {
            return Ok(false);
        }
        if self.jit.is_none() {
            self.jit = Some(Jit::new(&self.program));
        }
        let Some(ptr) = self.jit.as_mut().and_then(|j| j.entry(&self.program, pid)) else {
            return Ok(false);
        };
        let fi = self.frames.len() - 1;
        let base = self.frames[fi].base;
        let argc = self.frames[fi].argc;
        if self.stack.len() < base + self.program.protos[pid].n_slots {
            return Ok(false);
        }
        // The start selector: `0` is the prologue, `ip + 1` a loop header (never ip 0 itself).
        let start = if entry_ip == 0 {
            0
        } else {
            (entry_ip + 1) as u64
        };
        // SAFETY: `ptr` is a finalised function of this VM's JIT module with this signature. The
        // compiled body reads/writes this `Vm`'s operand stack and frame slots only, and polls at
        // every call and loop back-edge (see the helpers above).
        let f: extern "C" fn(*mut Vm, u64, u64, u64, u64) -> u64 = unsafe { mem::transmute(ptr) };
        let home = self.frames[fi].home;
        let status = f(
            self as *mut Vm,
            base as u64,
            argc as u64,
            start,
            home.0 as u64,
        );
        if status == OK {
            self.jit_runs
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            match self.return_finish(None) {
                Ok(()) => Ok(true),
                Err(e) => match self.on_step_fault(base_level, e) {
                    Ok(()) => Ok(true),
                    Err(e) => Err(e),
                },
            }
        } else if status == HALT {
            let e = self
                .jit_halt
                .take()
                .expect("HALT status carries a captured fault");
            match self.on_step_fault(base_level, e) {
                Ok(()) => Ok(true),
                Err(e) => Err(e),
            }
        } else if status == YIELD {
            // Stop this iteration: the dispatcher's reduction check yields the fiber, and the
            // marker re-enters the compiled loop at its header when the fiber next runs.
            let ip = self.jit_resume_ip;
            self.frames[fi].ip = ip;
            self.jit_reenter = Some((fi, ip));
            Ok(true)
        } else {
            // A deopt: the compiled code already put the operand stack back at this op's entry,
            // so the interpreter runs exactly this instruction. Slots keep their values.
            let ip = if status >= BAIL_BASE {
                (status - BAIL_BASE) as usize
            } else {
                entry_ip
            };
            self.frames[fi].ip = ip;
            Ok(false)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(src: &str, jit: bool) -> (Vec<u8>, usize) {
        let program = crate::compiler::compile_source(src).expect("compiles");
        let mut vm = Vm::new(Arc::new(program));
        // The `jit` feature turns the engine on; this test needs the interpreter too, so it flips
        // the one bit directly (a child module of `vm` may read its private field).
        vm.jit_enabled = jit;
        let result = vm.run();
        assert!(result.is_ok(), "run failed: {:?}", result.err());
        let runs = vm.jit_runs.load(std::sync::atomic::Ordering::Relaxed);
        (vm.out, runs)
    }

    #[test]
    fn fib_is_byte_identical_to_the_interpreter() {
        let src = "\
fn fib(n: int) -> int:
    if n < 2:
        return n
    return fib(n - 1) + fib(n - 2)

print(fib(20))
";
        let (interpreted, _) = run(src, false);
        let (compiled, runs) = run(src, true);
        assert!(runs > 0, "the JIT did not run fib");
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "6765\n");
    }

    /// Every lowered op family is reachable from a compiled proto. The named helper must be
    /// eligible (a refused op would make it ineligible), the program must match the interpreter
    /// byte for byte, and compiled code must actually run.
    #[test]
    fn every_lowered_op_family_compiles_and_matches() {
        for (family, src) in [
            (
                "add/sub/mul",
                "fn op(a: int, b: int) -> int:\n    return a + b * 2 - 1\nprint(op(3, 4))\n",
            ),
            (
                "div",
                "fn op(a: int, b: int) -> int:\n    return a / b\nprint(op(-7, 2))\n",
            ),
            (
                "mod",
                "fn op(a: int, b: int) -> int:\n    return a % b\nprint(op(-7, 2))\n",
            ),
            (
                "lt",
                "fn op(a: int, b: int) -> bool:\n    return a < b\nprint(op(3, 5))\n",
            ),
            (
                "lte",
                "fn op(a: int, b: int) -> bool:\n    return a <= b\nprint(op(5, 5))\n",
            ),
            (
                "gt",
                "fn op(a: int, b: int) -> bool:\n    return a > b\nprint(op(5, 3))\n",
            ),
            (
                "gte",
                "fn op(a: int, b: int) -> bool:\n    return a >= b\nprint(op(5, 5))\n",
            ),
            (
                "eq",
                "fn op(a: int, b: int) -> bool:\n    return a == b\nprint(op(4, 4))\n",
            ),
            (
                "as_bool/inc_local/back-edge",
                "fn op(n: int) -> int:\n    i := 0\n    while i < n:\n        i += 1\n    return i\nprint(op(7))\n",
            ),
            (
                "set_local/true/false/jump_if_false",
                "fn op(a: int) -> bool:\n    x := a > 0\n    if x:\n        return true\n    return false\nprint(op(1))\nprint(op(-1))\n",
            ),
            ("call_print/pop", "fn op(a: int):\n    print(a)\nop(9)\n"),
            (
                "cross-proto call",
                "fn inc(a: int) -> int:\n    return a + 1\nfn op() -> int:\n    return inc(41)\nprint(op())\n",
            ),
        ] {
            let program = crate::compiler::compile_source(src).expect("compiles");
            let pid = program
                .protos
                .iter()
                .position(|p| p.name == "op")
                .unwrap_or_else(|| panic!("{family}: no proto named op"));
            let mut jit = Jit::new(&program);
            assert!(
                jit.entry(&program, pid).is_some(),
                "{family}: op is not compiled"
            );
            let (interpreted, _) = run(src, false);
            let (compiled, runs) = run(src, true);
            assert!(runs > 0, "{family}: compiled code never ran");
            assert_eq!(compiled, interpreted, "{family}: output differs");
        }
    }

    /// C1 — a callee that writes a parameter leaves the mutated word in its slot. A deopt must
    /// restore the argument the interpreter re-reads when it re-runs the `Call`.
    #[test]
    fn a_callee_that_mutates_a_parameter_is_restored_on_a_deopt() {
        let src = "\
fn bump(a: int) -> int:
    a += 100
    return 4611686018427387904 + a

fn caller() -> int:
    return bump(5)

print(caller())
";
        let (interpreted, _) = run(src, false);
        let (compiled, runs) = run(src, true);
        assert!(runs > 0, "the call chain never entered compiled code");
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "4611686018427388009\n"
        );
    }

    /// C3 — a callee that prints before deopting is not direct-called: the interpreter performs the
    /// call in the callee's own frame, so the output appears once.
    #[test]
    fn a_printing_callee_is_not_direct_called_after_it_deopts() {
        let src = "\
fn g(a: int) -> int:
    print(1)
    return 4611686018427387904 + a

fn h() -> int:
    return g(5)

print(h())
";
        let (interpreted, _) = run(src, false);
        let (compiled, runs) = run(src, true);
        assert!(runs > 0, "the call chain never entered compiled code");
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "1\n4611686018427387909\n"
        );
    }

    #[test]
    fn a_non_int_argument_bails_to_the_interpreter() {
        let src = "\
fn add_one(x) -> int:
    return x + 1

print(add_one(1.5))
";
        let (interpreted, _) = run(src, false);
        let (compiled, runs) = run(src, true);
        // The empty `<toplevel>` (`Nil; Return`) is the only compiled entry: `add_one` itself
        // never enters compiled code with a float argument.
        assert_eq!(
            runs, 1,
            "a non-int entry must bail, not enter compiled code"
        );
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "2.5\n");
    }

    /// A `defer` drain runs on the VM's own trampoline frame (`DRAIN_PROTO`, which is above every
    /// `Program::protos` index) and starts at `ip == 0`. The JIT must refuse that id, not index
    /// `funcs` with it.
    #[test]
    fn the_defer_drain_trampoline_is_refused() {
        let src = "\
fn f():
    defer print(\"d\")
    print(\"b\")

f()
";
        let (interpreted, _) = run(src, false);
        let (compiled, _) = run(src, true);
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "b\nd\n");
    }

    /// Task 6's acceptance: `benches/chz/loop.chz` and `primes.chz` compile (loop's `main`, the
    /// whole `primes` inner loop). Compile-only; the parity gate runs the two benches on both
    /// engines, and the debug build makes 20M interpreted iterations a slow unit test.
    #[test]
    fn the_hot_benches_compile() {
        for (file, names) in [
            ("loop.chz", &["main"][..]),
            ("primes.chz", &["is_prime", "main"][..]),
        ] {
            let path = format!("{}/../../benches/chz/{file}", env!("CARGO_MANIFEST_DIR"));
            let src = std::fs::read_to_string(&path).expect("bench source");
            let program = crate::compiler::compile_source(&src).expect("bench compiles");
            let mut jit = Jit::new(&program);
            for name in names {
                let pid = program
                    .protos
                    .iter()
                    .position(|p| p.name == *name)
                    .unwrap_or_else(|| panic!("{file}: no proto named {name}"));
                assert!(
                    jit.entry(&program, pid).is_some(),
                    "{file}: {name} is not compiled"
                );
            }
        }
    }

    #[test]
    fn a_mutable_local_loop_runs_compiled_and_matches() {
        let src = "\
fn f(n: int) -> int:
    total := 0
    i := 0
    while i < n:
        total += i
        i += 1
    return total

print(f(1000))
";
        let (interpreted, _) = run(src, false);
        let (compiled, runs) = run(src, true);
        assert!(runs > 0, "the loop did not reach the JIT");
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "499500\n");
    }

    /// A deopt after the loop mutated `total` resumes at the failing op with the slots as the
    /// compiled loop left them. `10 + 2^62` is a valid int the interpreter boxes; the JIT's inline
    /// result is out of range, so it deopts at that op. A restart from ip 0 would add the loop
    /// total a second time (`2^62 + 20`).
    #[test]
    fn a_bail_after_a_mutated_local_deopts_without_replaying() {
        let src = "\
fn f() -> int:
    total := 0
    i := 0
    while i < 5:
        total += i
        i += 1
    total += 4611686018427387904
    return total

print(f())
";
        let (interpreted, _) = run(src, false);
        let (compiled, _) = run(src, true);
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "4611686018427387914\n"
        );
    }

    /// A deopt must not replay a side effect a compiled loop already produced. The loop prints,
    /// then a wide `ConstInt` deopts; the interpreter resumes at that very instruction.
    #[test]
    fn a_deopt_does_not_replay_earlier_output() {
        let src = "\
fn f() -> int:
    i := 0
    while i < 3:
        print(i)
        i += 1
    return 4611686018427387904

f()
print(\"done\")
";
        let (interpreted, _) = run(src, false);
        let (compiled, _) = run(src, true);
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "0\n1\n2\ndone\n");
    }

    /// A loop longer than the reduction budget is compiled, yielded, and re-entered at its header
    /// (`YIELD` → `jit_reenter`), then returns through compiled code.
    #[test]
    fn a_loop_past_the_reduction_budget_still_returns_compiled() {
        let src = "\
fn f(n: int) -> int:
    total := 0
    i := 0
    while i < n:
        total += i
        i += 1
    return total

print(f(10000))
";
        let (interpreted, _) = run(src, false);
        let (compiled, runs) = run(src, true);
        assert!(runs > 0, "the loop did not return through compiled code");
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "49995000\n");
    }
}
