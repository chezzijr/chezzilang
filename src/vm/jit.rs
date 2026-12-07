//! VM: the optional Cranelift JIT (feature `jit`) — DEC-301 Task 4 spike, Task 6 coverage, and
//! direct slot access (the second-gate plan's Task 1).
//!
//! One proto shape, grown from `fib` in benchmark order: a function whose reachable ops are locals
//! (read, write, `+=`), `ConstInt`/`Nil`, `Add`/`Sub`/`Mul`/`Div`/`Mod`, the four
//! ordered compares, `Eq` on ints, `AsBool`, `Jump`/`JumpIfFalse` (a backward jump is a loop
//! back-edge and polls), `GetGlobalSlot`, `NewStruct`/`GetField`/`SetField`,
//! `Call` (self or another eligible proto), `CallPrint`/`Pop`, and `Return`. The three struct ops
//! are helper arms that take their operand words directly and call the interpreter's own
//! field/constructor cores (see [`host_get_field`]); a failure deopts. Arguments, locals and
//! returns carry any `Value` word; the
//! arithmetic lowering tests the inline-int tag and deopts on anything else. It is the smallest
//! honest slice of the ABI in
//! [`docs/design/jit-abi.md`](../../../docs/design/jit-abi.md):
//!
//! - the frame's locals are the interpreter's `stack[base+i]` slots — compiled code loads and
//!   stores them directly through a `&mut stack[base]` it re-derives after any push that can grow
//!   the buffer, and never invents a private local file;
//! - every operand crossing an op boundary is on the same operand stack the GC walks: a
//!   straight-line run keeps operands in Cranelift SSA and spills them in order at its safepoint
//!   or before a deopt (ABI §8.3);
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
//! arithmetic overflow, a non-int comparison, a zero divisor, a callee that is not an eligible proto
//! or that prints or writes a field, or an out-of-range result **deopts**: the operand stack is left
//! at that op's entry and [`Vm::try_run_jit`] resumes the interpreter at that same instruction,
//! with the locals the compiled code already wrote. A deopt never restarts the proto, so no side
//! effect replays; a side-effecting callee is refused before it runs, because the caller's deopt
//! would re-run the whole call. A reduction yield re-enters the compiled loop at its header. The
//! interpreter therefore stays the engine of record for every input the spike does not cover.
//!
//! The `jit` feature is off the default build. With it on, eligible protos compile and run; a test
//! that needs the interpreter clears `Vm::jit_enabled`. Why each helper exists and what it owns is
//! in [`docs/design/jit-abi.md`] §10.

use super::*;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlagsData, StackSlotData, StackSlotKind, UserFuncName, types,
};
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
/// Compiled calls that may nest on the host Rust stack. A compiled frame is a host frame; the
/// interpreter's call flattening (its heap `frames` `Vec`) is what lets a deep plain recursion run on
/// a 1 MiB stack, so past this depth a direct call deopts and the interpreter runs the callee on a
/// heap frame. The hot benchmarks nest well below it (`fib(30)` is depth 30).
const JIT_MAX_NEST: u32 = 256;

/// The C-ABI signature every compiled proto uses: `(vm, base, argc)` plus the proto's start
/// selector (`0` for the prologue, `ip + 1` for a loop header) and the frame's home module (the
/// `GetGlobalSlot` namespace) -> status.
const PARAMS: usize = 5;

/// A helper symbol the JIT imports. Its name is the JITBuilder key, so it is also what Cranelift
/// prints in a disassembly.
struct Helpers {
    slot_base: FuncId,
    push_bits: FuncId,
    pop_bits: FuncId,
    pop_any: FuncId,
    as_bool: FuncId,
    pop_bool: FuncId,
    get_global: FuncId,
    new_struct: FuncId,
    get_field: FuncId,
    set_field: FuncId,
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
    /// A reachable op mutates reachable heap state. Such a proto is never direct-called: a deopt
    /// returns to the caller's `Call`, whose interpreter frame re-runs the call, so a write the
    /// callee already performed would happen twice. Nothing can restore a heap write (unlike a
    /// saved argument word), so the safe set of direct-callable protos is the side-effect-free one.
    mutates_heap: bool,
}

/// The feature-gated Cranelift JIT. One per `Vm` (a worker shell compiles lazily against its own
/// program handle; compiled code is immutable and program-derived, so every shell may keep its own).
///
/// The ISA and module are built on the first proto that actually compiles, not in [`Jit::new`]. A
/// task gets a fresh `Vm`, and a spawn-heavy program's task protos are often all ineligible; paying
/// the module build for each of them dominated `spawn_daemon_grid` (one build per daemon).
pub(super) struct Jit {
    cranelift: Option<Cranelift>,
    funcs: Vec<FuncState>,
}

/// The expensive half: the Cranelift module, its declared helpers and the builder scratch buffer.
struct Cranelift {
    module: JITModule,
    helpers: Helpers,
    func_ctx: FunctionBuilderContext,
}

/// SAFETY: the only non-`Send` field is a `*const u8` in `FuncState` to executable memory owned by
/// `JITModule`, which moves with this value. Compiled code reads only `Arc<Program>` data and the
/// owning `Vm`'s stack; a `Jit` is never shared across threads (each worker owns its `Vm`).
unsafe impl Send for Jit {}

impl Jit {
    pub(super) fn new(program: &Program) -> Jit {
        Jit {
            cranelift: None,
            funcs: vec![FuncState::Unknown; program.protos.len()],
        }
    }
}

impl Cranelift {
    #[allow(clippy::expect_used)] // a host Cranelift cannot target is a build/host error, not a run
    fn build() -> Cranelift {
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
            "chezzi_jit_slot_base",
            host_slot_base as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_push_bits",
            host_push_bits as *const () as *const u8,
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
        builder.symbol(
            "chezzi_jit_new_struct",
            host_new_struct as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_get_field",
            host_get_field as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_set_field",
            host_set_field as *const () as *const u8,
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
            slot_base: declare_helper(&mut module, "chezzi_jit_slot_base", 2),
            push_bits: declare_helper(&mut module, "chezzi_jit_push_bits", 2),
            pop_bits: declare_helper(&mut module, "chezzi_jit_pop_bits", 2),
            pop_any: declare_helper(&mut module, "chezzi_jit_pop_any", 2),
            as_bool: declare_helper(&mut module, "chezzi_jit_as_bool", 1),
            pop_bool: declare_helper(&mut module, "chezzi_jit_pop_bool", 1),
            get_global: declare_helper(&mut module, "chezzi_jit_get_global", 3),
            new_struct: declare_helper(&mut module, "chezzi_jit_new_struct", 4),
            get_field: declare_helper(&mut module, "chezzi_jit_get_field", 6),
            set_field: declare_helper(&mut module, "chezzi_jit_set_field", 6),
            call: declare_helper(&mut module, "chezzi_jit_call", 3),
            call_print: declare_helper(&mut module, "chezzi_jit_call_print", 5),
            poll: declare_helper(&mut module, "chezzi_jit_poll", 6),
            ret: declare_helper(&mut module, "chezzi_jit_return", 2),
        };
        Cranelift {
            module,
            helpers,
            func_ctx: FunctionBuilderContext::new(),
        }
    }
}

impl Jit {
    /// The finalised entry point for `pid`, compiling it once if this is its first call. `None`
    /// means the proto is (or became) ineligible; the interpreter runs it.
    fn entry(&mut self, program: &Program, pid: ProtoId) -> Option<*const u8> {
        match self.funcs[pid] {
            FuncState::Compiled { ptr, .. } => Some(ptr),
            FuncState::Ineligible => None,
            FuncState::Unknown => match self.compile(program, pid) {
                Ok((ptr, effects)) => {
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

    fn compile(&mut self, program: &Program, pid: ProtoId) -> Result<(*const u8, Effects), ()> {
        let proto = &program.protos[pid];
        let reachable = reachable_ips(proto).ok_or(())?;
        if !reachable.iter().all(|&ip| op_supported(&proto.code[ip])) {
            return Err(());
        }
        // From here the proto compiles: build the Cranelift module (now, not in `new`, so a Vm that
        // only meets ineligible protos never pays for one).
        let Jit { cranelift, .. } = self;
        let Cranelift {
            module,
            helpers,
            func_ctx,
        } = cranelift.get_or_insert_with(Cranelift::build);
        // Filled in by the lowering arms that own each fact (see `Effects`).
        let mut effects = Effects::default();
        let mut sig = module.make_signature();
        for _ in 0..PARAMS {
            sig.params.push(AbiParam::new(types::I64));
        }
        sig.returns.push(AbiParam::new(types::I64));
        let name = format!("chezzi_jit_proto_{pid}");
        let id = module
            .declare_function(&name, Linkage::Local, &sig)
            .map_err(|_| ())?;

        let mut ctx = module.make_context();
        ctx.func.signature = sig;
        ctx.func.name = UserFuncName::user(0, id.as_u32());

        {
            let mut bcx = FunctionBuilder::new(&mut ctx.func, func_ctx);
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

            // A *run* is a straight-line span lowered into one Cranelift block: operand values stay
            // in SSA between ops and touch `vm.stack` only at a safepoint or before a deopt. A run
            // starts at entry, at every jump target, and after any op that calls a helper or
            // returns; the ops between two starts never branch.
            let mut starts: HashSet<usize> = HashSet::new();
            starts.insert(0);
            for &ip in &reachable {
                if let Op::Jump(t) | Op::JumpIfFalse(t) = &proto.code[ip] {
                    starts.insert(*t);
                }
                let ends = matches!(
                    &proto.code[ip],
                    Op::Jump(_)
                        | Op::JumpIfFalse(_)
                        | Op::Return
                        | Op::Call(_)
                        | Op::CallPrint(_)
                        | Op::GetGlobalSlot(_)
                );
                if ends && reachable.contains(&(ip + 1)) {
                    starts.insert(ip + 1);
                }
            }
            let mut starts: Vec<usize> = starts.into_iter().collect();
            starts.sort_unstable();

            // Every block carries the frame's slot base (`&mut stack[base]`) as a parameter, so a
            // run reloads it once per incoming edge instead of once per local access. A push helper
            // can reallocate `vm.stack`; the successor receives the re-derived pointer.
            let mut blocks: HashMap<usize, Block> = HashMap::new();
            for &ip in &starts {
                let block = bcx.create_block();
                bcx.append_block_param(block, types::I64);
                blocks.insert(ip, block);
            }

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
            let slot_base_fn = declare(module, &mut bcx, helpers.slot_base);
            let dispatch_call = bcx.ins().call(slot_base_fn, &[vm, base]);
            let dispatch_base = bcx.inst_results(dispatch_call)[0];
            for &header in &headers {
                let hit = bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, start, (header + 1) as i64);
                let next = bcx.create_block();
                bcx.ins()
                    .brif(hit, blocks[&header], &[barg(dispatch_base)], next, &[]);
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

            // Any `Value` word may arrive as an argument or a local. The arithmetic lowering tests
            // the inline-int tag and deopts on anything else, so no prologue type check is needed.
            let first = blocks[&0];
            let slot_base_fn = declare(module, &mut bcx, helpers.slot_base);
            let call = bcx.ins().call(slot_base_fn, &[vm, base]);
            let entry_base = bcx.inst_results(call)[0];
            bcx.ins().jump(first, &[barg(entry_base)]);

            let mut lower = Lower {
                module,
                bcx: &mut bcx,
                helpers,
                vm,
                base,
                floor,
                home,
                arity: proto.arity,
                bail,
                blocks: &blocks,
                slot_base: entry_base,
                vst: Vec::new(),
                entry_vst: Vec::new(),
                stack_pops: Vec::new(),
                effects: &mut effects,
                terminated: false,
            };
            for &start_ip in &starts {
                let block = blocks[&start_ip];
                lower.bcx.switch_to_block(block);
                lower.slot_base = lower.bcx.block_params(block)[0];
                lower.vst.clear();
                lower.terminated = false;
                let mut ip = start_ip;
                loop {
                    lower.begin_op();
                    lower.lower_op(&proto.code[ip], ip, proto.lines[ip])?;
                    if lower.terminated {
                        break;
                    }
                    let next_ip = ip + 1;
                    if !reachable.contains(&next_ip) || starts.binary_search(&next_ip).is_ok() {
                        break;
                    }
                    ip = next_ip;
                }
                if !lower.terminated {
                    lower.sync();
                    let Some(&next_block) = blocks.get(&(ip + 1)) else {
                        return Err(());
                    };
                    lower.bcx.ins().jump(next_block, &[barg(lower.slot_base)]);
                }
            }
            drop(lower);

            bcx.switch_to_block(bail);
            let code = bcx.block_params(bail)[0];
            bcx.ins().return_(&[code]);
            bcx.seal_all_blocks();
            bcx.finalize(module.target_config());
        }

        module.define_function(id, &mut ctx).map_err(|_| ())?;
        module.clear_context(&mut ctx);
        module.finalize_definitions().map_err(|_| ())?;
        Ok((module.get_finalized_function(id), effects))
    }
}

/// A block argument from a plain value (a bail code or a run's slot base).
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

/// Encode an inline i64 as its `Value` word, `(n << 1) | 1` (`src/vm/value.rs`).
fn encode_int(
    bcx: &mut FunctionBuilder<'_>,
    n: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let shifted = bcx.ins().ishl_imm_s(n, 1);
    bcx.ins().bor_imm_s(shifted, 1)
}

/// Encode `n`, plus a "wide result" flag for a value outside the inline `±2^62` range. The
/// interpreter boxes such a result, so the op opts out instead.
fn encode_int_checked(
    bcx: &mut FunctionBuilder<'_>,
    n: cranelift_codegen::ir::Value,
) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
    let below = bcx
        .ins()
        .icmp_imm_s(IntCC::SignedLessThan, n, Value::INT_MIN_INLINE);
    let above = bcx
        .ins()
        .icmp_imm_s(IntCC::SignedGreaterThan, n, Value::INT_MAX_INLINE);
    let bad = bcx.ins().bor(below, above);
    (encode_int(bcx, n), bad)
}

/// Codegen state for one straight-line run. `vst` holds operands that live only in SSA; they are
/// pushed to `vm.stack` at a safepoint or before a deopt (ABI §8.3). `slot_base` is
/// `&mut vm.stack[base]` and is reloaded whenever a push helper may have moved the buffer.
struct Lower<'a, 'b> {
    module: &'a mut JITModule,
    bcx: &'a mut FunctionBuilder<'b>,
    helpers: &'a Helpers,
    vm: cranelift_codegen::ir::Value,
    base: cranelift_codegen::ir::Value,
    floor: cranelift_codegen::ir::Value,
    home: cranelift_codegen::ir::Value,
    arity: usize,
    bail: Block,
    blocks: &'a HashMap<usize, Block>,
    slot_base: cranelift_codegen::ir::Value,
    vst: Vec<cranelift_codegen::ir::Value>,
    entry_vst: Vec<cranelift_codegen::ir::Value>,
    stack_pops: Vec<cranelift_codegen::ir::Value>,
    effects: &'a mut Effects,
    terminated: bool,
}

impl Lower<'_, '_> {
    /// Re-derive `&mut vm.stack[base]`. Valid only until the next push that can grow the buffer.
    fn derive_slot_base(&mut self) -> cranelift_codegen::ir::Value {
        let f = declare(self.module, self.bcx, self.helpers.slot_base);
        let call = self.bcx.ins().call(f, &[self.vm, self.base]);
        self.bcx.inst_results(call)[0]
    }

    /// Push one raw value word onto the operand stack.
    fn push_word(&mut self, word: cranelift_codegen::ir::Value) {
        let f = declare(self.module, self.bcx, self.helpers.push_bits);
        self.bcx.ins().call(f, &[self.vm, word]);
    }

    /// Materialise every pending SSA operand into `vm.stack`, then reload the slot base (a push may
    /// reallocate the buffer).
    fn sync(&mut self) {
        if self.vst.is_empty() {
            return;
        }
        for word in std::mem::take(&mut self.vst) {
            self.push_word(word);
        }
        self.slot_base = self.derive_slot_base();
    }

    fn begin_op(&mut self) {
        self.entry_vst.clone_from(&self.vst);
        self.stack_pops.clear();
    }

    /// The top operand, popped from SSA or (cold) from `vm.stack`.
    fn pop(&mut self) -> cranelift_codegen::ir::Value {
        if let Some(word) = self.vst.pop() {
            return word;
        }
        let f = declare(self.module, self.bcx, self.helpers.pop_bits);
        let call = self.bcx.ins().call(f, &[self.vm, self.floor]);
        let word = self.bcx.inst_results(call)[0];
        self.stack_pops.push(word);
        word
    }

    /// Put the op's entry operand stack back before a deopt: the values popped from `vm.stack`
    /// (bottom to top), then the values that were still in SSA.
    fn restore_entry(&mut self) {
        for word in self.stack_pops.clone().iter().rev() {
            self.push_word(*word);
        }
        for word in self.entry_vst.clone() {
            self.push_word(word);
        }
    }

    fn bail_now(&mut self, ip: usize) {
        let code = self
            .bcx
            .ins()
            .iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
        self.bcx.ins().jump(self.bail, &[barg(code)]);
    }

    /// Materialise the pending operands, then hand the interpreter the op to re-run.
    fn plain_bail(&mut self, ip: usize) {
        self.sync();
        self.bail_now(ip);
        self.terminated = true;
    }

    /// Branch to a deopt (restoring the op's entry stack) when `bad` is set, then continue.
    fn guard(&mut self, bad: cranelift_codegen::ir::Value, ip: usize) {
        let deopt = self.bcx.create_block();
        let cont = self.bcx.create_block();
        self.bcx.ins().brif(bad, deopt, &[], cont, &[]);
        self.bcx.switch_to_block(deopt);
        self.restore_entry();
        self.bail_now(ip);
        self.bcx.switch_to_block(cont);
    }

    fn load_slot(&mut self, slot: usize) -> cranelift_codegen::ir::Value {
        self.bcx.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.slot_base,
            (slot as i32) * 8,
        )
    }

    fn store_slot(&mut self, slot: usize, word: cranelift_codegen::ir::Value) {
        self.bcx.ins().store(
            MemFlagsData::trusted(),
            word,
            self.slot_base,
            (slot as i32) * 8,
        );
    }

    fn bool_word(&mut self, b: cranelift_codegen::ir::Value) -> cranelift_codegen::ir::Value {
        let t = self
            .bcx
            .ins()
            .iconst(types::I64, Value::bool(true).to_bits() as i64);
        let f = self
            .bcx
            .ins()
            .iconst(types::I64, Value::bool(false).to_bits() as i64);
        self.bcx.ins().select(b, t, f)
    }

    /// An 8-byte compiler stack slot a helper can write one `Value` word into. It keeps a
    /// helper-produced operand in SSA without a `vm.stack` round-trip, which would otherwise have
    /// to be reconciled with the values still pending in `vst`.
    fn out_slot(&mut self) -> cranelift_codegen::ir::Value {
        let slot =
            self.bcx
                .create_sized_stack_slot(StackSlotData::new(StackSlotKind::ExplicitSlot, 8, 3));
        self.bcx.ins().stack_addr(types::I64, slot, 0)
    }

    /// `(ptr, len)` for a field or struct name owned by the `Arc<Program>` the compiled code runs
    /// against. The program outlives every compiled call (each is made through the `Vm` that owns
    /// both), and an op's name is never mutated after compile, so the pointer is valid for the
    /// code's lifetime. The helper rebuilds the `&str` from the two words.
    fn name_const(
        &mut self,
        s: &str,
    ) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
        let ptr = self.bcx.ins().iconst(types::I64, s.as_ptr() as i64);
        let len = self.bcx.ins().iconst(types::I64, s.len() as i64);
        (ptr, len)
    }

    /// Lower one op inside a run. Sets `terminated` when the block is finished.
    fn lower_op(&mut self, op: &Op, ip: usize, span: crate::lexer::Span) -> Result<(), ()> {
        use crate::base::op::BinKind;

        match op {
            Op::ConstInt(n) => {
                if (Value::INT_MIN_INLINE..=Value::INT_MAX_INLINE).contains(n) {
                    let word = self
                        .bcx
                        .ins()
                        .iconst(types::I64, Value::int(*n).to_bits() as i64);
                    self.vst.push(word);
                } else {
                    // The interpreter boxes a wide literal; resume there before the push.
                    self.plain_bail(ip);
                }
            }
            Op::True | Op::False => {
                let word = self.bcx.ins().iconst(
                    types::I64,
                    Value::bool(matches!(op, Op::True)).to_bits() as i64,
                );
                self.vst.push(word);
            }
            Op::Nil => {
                let word = self
                    .bcx
                    .ins()
                    .iconst(types::I64, Value::nil().to_bits() as i64);
                self.vst.push(word);
            }
            Op::NewStruct(name, argc) => {
                // The constructor takes its arguments from `vm.stack`; materialise them first.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.new_struct);
                let (ptr, len) = self.name_const(name);
                let argc = self.bcx.ins().iconst(types::I64, *argc as i64);
                let call = self.bcx.ins().call(f, &[self.vm, ptr, len, argc]);
                let status = self.bcx.inst_results(call)[0];
                let bad = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                let deopt = self.bcx.create_block();
                let cont = self.bcx.create_block();
                self.bcx.ins().brif(bad, deopt, &[], cont, &[]);
                self.bcx.switch_to_block(deopt);
                // `sync` already materialised the entry stack, and the helper put the arguments
                // back on its own error path, so there is nothing for `restore_entry` to re-push.
                self.bail_now(ip);
                self.bcx.switch_to_block(cont);
                self.slot_base = self.derive_slot_base();
            }
            Op::GetField { name, ic } => {
                // The helper takes the object as a word and writes the value to a compiler stack
                // slot, so neither operand touches `vm.stack`; a pending SSA value above it can
                // never be jumped over. `guard` restores the entry stack if the read fails.
                let obj = self.pop();
                let f = declare(self.module, self.bcx, self.helpers.get_field);
                let ic = self.bcx.ins().iconst(types::I64, *ic as i64);
                let (ptr, len) = self.name_const(name);
                let out = self.out_slot();
                let call = self.bcx.ins().call(f, &[self.vm, obj, ic, ptr, len, out]);
                let status = self.bcx.inst_results(call)[0];
                let bad = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                self.guard(bad, ip);
                let word = self
                    .bcx
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), out, 0);
                self.vst.push(word);
            }
            Op::SetField { name, ic } => {
                // Stack-neutral: the helper writes the field from the two words, so a deopt only
                // has to put the popped words back (no round-trip through `vm.stack`).
                self.effects.mutates_heap = true;
                let val = self.pop();
                let obj = self.pop();
                let f = declare(self.module, self.bcx, self.helpers.set_field);
                let ic = self.bcx.ins().iconst(types::I64, *ic as i64);
                let (ptr, len) = self.name_const(name);
                let call = self.bcx.ins().call(f, &[self.vm, obj, val, ic, ptr, len]);
                let status = self.bcx.inst_results(call)[0];
                let bad = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                self.guard(bad, ip);
            }
            Op::GetLocal(slot) => {
                let word = self.load_slot(*slot);
                self.vst.push(word);
            }
            Op::SetLocal(slot) => {
                self.effects.writes_param |= *slot < self.arity;
                let word = self.pop();
                self.store_slot(*slot, word);
            }
            Op::IncLocal { slot, delta } => {
                self.effects.writes_param |= *slot < self.arity;
                let cur = self.load_slot(*slot);
                let (x, not_int) = int_of(self.bcx, cur);
                let d = self.bcx.ins().iconst(types::I64, *delta);
                let (value, overflow) = int_bin(self.bcx, x, d, BinKind::Add);
                let bad = self.bcx.ins().bor(not_int, overflow);
                self.guard(bad, ip);
                let word = encode_int(self.bcx, value);
                self.store_slot(*slot, word);
            }
            Op::BinLocalConst { slot, val, kind } => {
                let cur = self.load_slot(*slot);
                let (x, not_int) = int_of(self.bcx, cur);
                let r = self.bcx.ins().iconst(types::I64, *val);
                self.lower_bin(x, r, not_int, *kind, ip)?;
            }
            Op::BinLocalLocal { a, b, kind } => {
                let la = self.load_slot(*a);
                let lb = self.load_slot(*b);
                let (x, bx) = int_of(self.bcx, la);
                let (y, by) = int_of(self.bcx, lb);
                let bad = self.bcx.ins().bor(bx, by);
                self.lower_bin(x, y, bad, *kind, ip)?;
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
                let kind = if matches!(op, Op::Add) {
                    BinKind::Add
                } else if matches!(op, Op::Sub) {
                    BinKind::Sub
                } else if matches!(op, Op::Mul) {
                    BinKind::Mul
                } else if matches!(op, Op::Div) {
                    BinKind::Div
                } else if matches!(op, Op::Mod) {
                    BinKind::Mod
                } else if matches!(op, Op::Lt) {
                    BinKind::Lt
                } else if matches!(op, Op::LtEq) {
                    BinKind::LtEq
                } else if matches!(op, Op::Gt) {
                    BinKind::Gt
                } else if matches!(op, Op::GtEq) {
                    BinKind::GtEq
                } else {
                    unreachable!("the arm's pattern admits only the stack binops")
                };
                let r = self.pop();
                let l = self.pop();
                let (rv, br) = int_of(self.bcx, r);
                let (lv, bl) = int_of(self.bcx, l);
                let bad = self.bcx.ins().bor(bl, br);
                self.lower_bin(lv, rv, bad, kind, ip)?;
            }
            Op::Eq => {
                let r = self.pop();
                let l = self.pop();
                let (rv, br) = int_of(self.bcx, r);
                let (lv, bl) = int_of(self.bcx, l);
                let bad = self.bcx.ins().bor(bl, br);
                let cmp = self.bcx.ins().icmp(IntCC::Equal, lv, rv);
                let word = self.bool_word(cmp);
                self.guard(bad, ip);
                self.vst.push(word);
            }
            Op::AsBool => self.lower_as_bool(ip)?,
            Op::Jump(t) => {
                let Some(&target) = self.blocks.get(t) else {
                    return Err(());
                };
                self.sync();
                if *t <= ip {
                    back_edge_poll(self.module, self.bcx, self.helpers, self.vm, span, *t, ip);
                }
                self.bcx.ins().jump(target, &[barg(self.slot_base)]);
                self.terminated = true;
            }
            Op::JumpIfFalse(t) => {
                let Some(&target) = self.blocks.get(t) else {
                    return Err(());
                };
                let Some(&fallthrough) = self.blocks.get(&(ip + 1)) else {
                    return Err(());
                };
                if self.vst.is_empty() {
                    // The helper pops, and puts a non-bool back before a deopt.
                    let f = declare(self.module, self.bcx, self.helpers.pop_bool);
                    let call = self.bcx.ins().call(f, &[self.vm]);
                    let status = self.bcx.inst_results(call)[0];
                    let not_bool =
                        self.bcx
                            .ins()
                            .icmp_imm_s(IntCC::Equal, status, POPPED_NOT_BOOL as i64);
                    let deopt = self.bcx.create_block();
                    let check = self.bcx.create_block();
                    self.bcx.ins().brif(not_bool, deopt, &[], check, &[]);
                    self.bcx.switch_to_block(deopt);
                    self.bail_now(ip);
                    self.bcx.switch_to_block(check);
                    let is_false =
                        self.bcx
                            .ins()
                            .icmp_imm_s(IntCC::Equal, status, POPPED_FALSE as i64);
                    self.bcx.ins().brif(
                        is_false,
                        target,
                        &[barg(self.slot_base)],
                        fallthrough,
                        &[barg(self.slot_base)],
                    );
                } else {
                    let word = self.pop();
                    let is_false = self.bcx.ins().icmp_imm_s(
                        IntCC::Equal,
                        word,
                        Value::bool(false).to_bits() as i64,
                    );
                    let is_true = self.bcx.ins().icmp_imm_s(
                        IntCC::Equal,
                        word,
                        Value::bool(true).to_bits() as i64,
                    );
                    let ok = self.bcx.ins().bor(is_false, is_true);
                    // `bnot` would leave `0xFE` for "true" and still read as a failing flag.
                    let not_bool = self.bcx.ins().icmp_imm_s(IntCC::Equal, ok, 0);
                    self.guard(not_bool, ip);
                    self.sync();
                    self.bcx.ins().brif(
                        is_false,
                        target,
                        &[barg(self.slot_base)],
                        fallthrough,
                        &[barg(self.slot_base)],
                    );
                }
                self.terminated = true;
            }
            Op::GetGlobalSlot(slot) => {
                // Materialise the operands below the pushed global, then read it.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.get_global);
                let slot = self.bcx.ins().iconst(types::I64, *slot as i64);
                let call = self.bcx.ins().call(f, &[self.vm, self.home, slot]);
                let status = self.bcx.inst_results(call)[0];
                let bad = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                let deopt = self.bcx.create_block();
                let cont = self.bcx.create_block();
                self.bcx.ins().brif(bad, deopt, &[], cont, &[]);
                self.bcx.switch_to_block(deopt);
                self.bail_now(ip);
                self.bcx.switch_to_block(cont);
                self.slot_base = self.derive_slot_base();
            }
            Op::Call(argc) => {
                // The callee and its arguments must be on `vm.stack` for the helper to see.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.call);
                let argc = self.bcx.ins().iconst(types::I64, *argc as i64);
                let call = self.bcx.ins().call(f, &[self.vm, argc, self.floor]);
                let status = self.bcx.inst_results(call)[0];
                let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, OK as i64);
                let halt = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, HALT as i64);
                let Some(&next) = self.blocks.get(&(ip + 1)) else {
                    return Err(());
                };
                let cont = self.bcx.create_block();
                let defer = self.bcx.create_block();
                self.bcx.ins().brif(ok, cont, &[], defer, &[]);
                self.bcx.switch_to_block(defer);
                let code = self
                    .bcx
                    .ins()
                    .iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
                let out = self.bcx.create_block();
                self.bcx
                    .ins()
                    .brif(halt, out, &[], self.bail, &[barg(code)]);
                self.bcx.switch_to_block(out);
                self.bcx.ins().return_(&[status]);
                self.bcx.switch_to_block(cont);
                // The call may have reallocated `vm.stack` (nil-fill, result).
                self.slot_base = self.derive_slot_base();
                self.bcx.ins().jump(next, &[barg(self.slot_base)]);
                self.terminated = true;
            }
            Op::CallPrint(argc) => {
                self.effects.prints = true;
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.call_print);
                let argc = self.bcx.ins().iconst(types::I64, *argc as i64);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let call = self.bcx.ins().call(f, &[self.vm, argc, line, col, file]);
                let status = self.bcx.inst_results(call)[0];
                let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, OK as i64);
                let halt = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, HALT as i64);
                let Some(&next) = self.blocks.get(&(ip + 1)) else {
                    return Err(());
                };
                let cont = self.bcx.create_block();
                let defer = self.bcx.create_block();
                self.bcx.ins().brif(ok, cont, &[], defer, &[]);
                self.bcx.switch_to_block(defer);
                let code = self
                    .bcx
                    .ins()
                    .iconst(types::I64, (BAIL_BASE | ip as u64) as i64);
                let out = self.bcx.create_block();
                self.bcx
                    .ins()
                    .brif(halt, out, &[], self.bail, &[barg(code)]);
                self.bcx.switch_to_block(out);
                self.bcx.ins().return_(&[status]);
                self.bcx.switch_to_block(cont);
                self.slot_base = self.derive_slot_base();
                self.bcx.ins().jump(next, &[barg(self.slot_base)]);
                self.terminated = true;
            }
            Op::Return => {
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.ret);
                self.bcx.ins().call(f, &[self.vm, self.floor]);
                let ok = self.bcx.ins().iconst(types::I64, OK as i64);
                self.bcx.ins().return_(&[ok]);
                self.terminated = true;
            }
            Op::Pop => {
                if self.vst.pop().is_none() {
                    let f = declare(self.module, self.bcx, self.helpers.pop_any);
                    let call = self.bcx.ins().call(f, &[self.vm, self.floor]);
                    let status = self.bcx.inst_results(call)[0];
                    let bad = self
                        .bcx
                        .ins()
                        .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                    self.guard(bad, ip);
                }
            }
            // `op_supported` admitted it, so this is unreachable; a deopt keeps the match
            // exhaustive without a wildcard arm.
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
            | Op::GetIndex
            | Op::SliceRange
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
                self.plain_bail(ip);
            }
        }
        Ok(())
    }

    /// Lower one binary op over two decoded ints. Ordering pushes a bool; `Add`/`Sub`/`Mul`
    /// push the checked result; `Div`/`Mod` guard a zero divisor *before* the trapping machine
    /// instruction. A failure deopts at this op with the entry stack restored.
    fn lower_bin(
        &mut self,
        l: cranelift_codegen::ir::Value,
        r: cranelift_codegen::ir::Value,
        bad0: cranelift_codegen::ir::Value,
        kind: crate::base::op::BinKind,
        ip: usize,
    ) -> Result<(), ()> {
        use crate::base::op::BinKind;
        if let Some(cc) = ordered_cc(kind) {
            let cmp = self.bcx.ins().icmp(cc, l, r);
            let word = self.bool_word(cmp);
            self.guard(bad0, ip);
            self.vst.push(word);
            return Ok(());
        }
        match kind {
            BinKind::Div | BinKind::Mod => {
                // `int_of` admits only inline ints (|v| ≤ 2^62), so `i64::MIN / -1` cannot occur
                // and a zero divisor is the only input that traps the machine instruction. The
                // guard must branch, not `select`: the latter still evaluates the `sdiv`. The
                // quotient can still leave the inline range, so the result is re-tested.
                let zero = self.bcx.ins().icmp_imm_s(IntCC::Equal, r, 0);
                let bad = self.bcx.ins().bor(bad0, zero);
                self.guard(bad, ip);
                let value = if matches!(kind, BinKind::Div) {
                    self.bcx.ins().sdiv(l, r)
                } else {
                    self.bcx.ins().srem(l, r)
                };
                let (word, range_bad) = encode_int_checked(self.bcx, value);
                self.guard(range_bad, ip);
                self.vst.push(word);
            }
            BinKind::Add | BinKind::Sub | BinKind::Mul => {
                let (value, overflow) = int_bin(self.bcx, l, r, kind);
                let bad = self.bcx.ins().bor(bad0, overflow);
                self.guard(bad, ip);
                let word = encode_int(self.bcx, value);
                self.vst.push(word);
            }
            BinKind::Lt | BinKind::LtEq | BinKind::Gt | BinKind::GtEq => {
                unreachable!("ordered compares return above")
            }
        }
        Ok(())
    }

    /// `AsBool` keeps its operand: test it in place, or ask the helper when it is already on the
    /// operand stack.
    fn lower_as_bool(&mut self, ip: usize) -> Result<(), ()> {
        if self.vst.is_empty() {
            let f = declare(self.module, self.bcx, self.helpers.as_bool);
            let call = self.bcx.ins().call(f, &[self.vm]);
            let status = self.bcx.inst_results(call)[0];
            let bad = self
                .bcx
                .ins()
                .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
            self.guard(bad, ip);
        } else {
            let word = *self.vst.last().expect("the stack is not empty");
            let is_true =
                self.bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, word, Value::bool(true).to_bits() as i64);
            let is_false =
                self.bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, word, Value::bool(false).to_bits() as i64);
            let ok = self.bcx.ins().bor(is_true, is_false);
            // `bnot` would leave `0xFE` for "true" and still read as a failing flag.
            let bad = self.bcx.ins().icmp_imm_s(IntCC::Equal, ok, 0);
            self.guard(bad, ip);
        }
        Ok(())
    }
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
            | Op::NewStruct(..)
            | Op::GetField { .. }
            | Op::SetField { .. }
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

/// `&mut vm.stack[base]`: the frame's slot 0. A cached pointer is valid only until the next push
/// that can grow the buffer; compiled code re-derives it after every such helper call.
extern "C" fn host_slot_base(vm: *mut Vm, base: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let base = base as usize;
    debug_assert!(
        base <= vm.stack.len(),
        "compiled slot base past the operand stack"
    );
    unsafe { vm.stack.as_mut_ptr().add(base) as u64 }
}

extern "C" fn host_push_bits(vm: *mut Vm, bits: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    vm.stack.push(Value::from_bits(bits));
    OK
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

/// Rebuild a name the compiler embedded as `(ptr, len)`. The bytes belong to an op in the
/// `Arc<Program>` the compiled code runs against; see `Lower::name_const`.
fn embedded_str(ptr: u64, len: u64) -> &'static str {
    // SAFETY: the pointer/len pair is a live `String` in `Arc<Program>`, which outlives every
    // compiled call; it was a Rust `String`, so the bytes are UTF-8.
    unsafe {
        std::str::from_utf8_unchecked(std::slice::from_raw_parts(ptr as *const u8, len as usize))
    }
}

/// `NewStruct`: its arguments are on `vm.stack`. On any failure (an unknown type, a wrong arity, a
/// field width, a `Range` step of 0) the helper puts them back and deopts; the interpreter re-runs
/// the op and raises the fault. The checker owns the static validity of a constructor; a program
/// compiled without the checker still gets that fault from the interpreter, not a JIT refusal.
extern "C" fn host_new_struct(vm: *mut Vm, name_ptr: u64, name_len: u64, argc: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let argc = argc as usize;
    if vm.stack.len() < argc {
        return BAIL_BASE;
    }
    let at = vm.stack.len() - argc;
    // `new_struct` may split the arguments off before it fails; keep a GC-rooted copy (the same
    // buffer a direct call uses) so the deopt hands the interpreter its entry stack.
    let mark = vm.jit_saved_args.len();
    vm.jit_saved_args.extend_from_slice(&vm.stack[at..]);
    let name = embedded_str(name_ptr, name_len);
    if vm.new_struct(name, argc, Span::RUNTIME).is_ok() {
        vm.jit_saved_args.truncate(mark);
        OK
    } else {
        vm.stack.truncate(at);
        for i in 0..argc {
            vm.stack.push(vm.jit_saved_args[mark + i]);
        }
        vm.jit_saved_args.truncate(mark);
        BAIL_BASE
    }
}

/// `GetField`: takes the object as a word and writes the value to the caller's stack slot
/// (`out`), so the operand stack is untouched. Any failure is a deopt; the interpreter re-runs
/// the op and builds the fault (and its span) itself.
extern "C" fn host_get_field(
    vm: *mut Vm,
    obj: u64,
    ic: u64,
    name_ptr: u64,
    name_len: u64,
    out: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let name = embedded_str(name_ptr, name_len);
    match vm.get_field_value(Value::from_bits(obj), name, ic as u32, Span::RUNTIME) {
        Ok(v) => {
            // SAFETY: `out` is the 8-byte, 8-aligned stack slot the compiled function passed; it
            // lives on the Rust stack for this call and nothing can move it.
            unsafe { (out as *mut u64).write_unaligned(v.to_bits()) };
            OK
        }
        Err(_) => BAIL_BASE,
    }
}

/// `SetField`: stack-neutral, so a failed write only has to deopt (the caller restores the two
/// words it popped from SSA or the operand stack).
extern "C" fn host_set_field(
    vm: *mut Vm,
    obj: u64,
    val: u64,
    ic: u64,
    name_ptr: u64,
    name_len: u64,
) -> u64 {
    let vm = unsafe { &mut *vm };
    let name = embedded_str(name_ptr, name_len);
    match vm.set_field_value(
        Value::from_bits(obj),
        Value::from_bits(val),
        name,
        ic as u32,
        Span::RUNTIME,
    ) {
        Ok(()) => OK,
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
    // Any `Value` word may cross; the callee's arithmetic deopts on a non-int operand.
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
    // `prints` covers replayed output; `mutates_heap` covers a replayed field write (and any
    // future heap mutation arm must set it). Both are refused for the same reason: a deopt here
    // sends the interpreter back to the caller's `Call`, which runs the callee again.
    if effects.prints || effects.mutates_heap {
        return BAIL_BASE;
    }
    // A compiled direct call is a host Rust frame. Deep plain recursion relies on the interpreter's
    // call flattening (heap frames) to run on a small host stack, so past the cap the interpreter
    // takes the call: its own frame, and every deeper call, costs no host stack.
    if vm.jit_nest >= JIT_MAX_NEST {
        return BAIL_BASE;
    }
    // The interpreter charges one reduction unit per dispatched op and the dispatcher yields when
    // the budget hits zero. A compiled call chain has no back-edge and dispatches nothing, so a
    // loop-free recursion would never pay the budget and would never relinquish its runner: at one
    // runner, a sibling that was queued (an `Executor` job) or woken (a timer) would wait for the
    // recursion to return, and its `os.exit` or heap-cap halt would land after the work it should
    // have stopped. Charge the call here, and at zero deopt at this `Call`: the interpreter's next
    // dispatch sees `reds == 0` and takes the same yield path an interpreted call chain takes.
    //
    // Only at ONE runner: with more, an idle worker picks the queued or woken work up directly
    // (`notify_woken`'s `wake_idle`), so a yield here is pure overhead — measured on `fib`, charging
    // unconditionally cost 2.77×→1.56× because every budget slice ended in a handover.
    // Only where the dispatcher maintains a budget at all: a `Vm` with no M:N sched (`mn` is `None`)
    // never charges `reds` and never refills it, so treating its permanent 0 as an exhausted budget
    // would disable every compiled direct call there forever.
    if vm.jit_one_runner && vm.mn.is_some() {
        if vm.reds == 0 {
            return BAIL_BASE;
        }
        vm.reds -= 1;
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
    // The callee's slots are the argument values themselves, so a callee that writes a parameter
    // would leave the mutated value where the interpreter re-reads the arguments on a deopt. Copy
    // the values aside (the root walker roots this buffer) and put them back at `at..at + argc`.
    let saved = if effects.writes_param {
        let mark = vm.jit_saved_args.len();
        for i in 0..argc {
            let v = vm.stack[at + i];
            vm.jit_saved_args.push(v);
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
                vm.stack[at + i] = vm.jit_saved_args[mark + i];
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
            self.jit_bails
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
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

    fn run(src: &str, jit: bool) -> (Vec<u8>, usize, usize) {
        let program = crate::compiler::compile_source(src).expect("compiles");
        let mut vm = Vm::new(Arc::new(program));
        // The `jit` feature turns the engine on; this test needs the interpreter too, so it flips
        // the one bit directly (a child module of `vm` may read its private field).
        vm.jit_enabled = jit;
        let result = vm.run();
        assert!(result.is_ok(), "run failed: {:?}", result.err());
        let runs = vm.jit_runs.load(std::sync::atomic::Ordering::Relaxed);
        let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
        (vm.out, runs, bails)
    }

    /// Run and return the fault instead of asserting success. The compiled helper's failure is a
    /// deopt, so the interpreter must raise the same `(message, span)` it raises alone.
    fn run_err(src: &str, jit: bool) -> (Option<(String, crate::lexer::Span)>, usize) {
        let program = crate::compiler::compile_source(src).expect("compiles");
        let mut vm = Vm::new(Arc::new(program));
        vm.jit_enabled = jit;
        let err = vm.run().err().map(|e| (e.message, e.span));
        let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
        (err, bails)
    }

    /// Whether the named proto is eligible (a refused op would make it ineligible).
    fn compiles(src: &str, name: &str) -> bool {
        let program = crate::compiler::compile_source(src).expect("compiles");
        let pid = program
            .protos
            .iter()
            .position(|p| p.name == name)
            .unwrap_or_else(|| panic!("no proto named {name}"));
        let mut jit = Jit::new(&program);
        jit.entry(&program, pid).is_some()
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the JIT did not run fib");
        // At ONE runner the call tick charges the reduction budget and deopts at a spent budget, the
        // interpreter's own fairness rule (`host_call`); elsewhere a deopt is a bug. The integration
        // grid owns the one-runner behaviour.
        if super::worker_count() > 1 {
            assert_eq!(bails, 0, "fib deopted; the compiled body must run");
        }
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
            let (interpreted, _, _) = run(src, false);
            let (compiled, runs, bails) = run(src, true);
            assert!(runs > 0, "{family}: compiled code never ran");
            // `op` prints in this one: its caller deopts before the direct call by design.
            if family != "call_print/pop" {
                assert_eq!(bails, 0, "{family}: a deopt; the compiled body must run");
            }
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the call chain never entered compiled code");
        assert!(bails > 0, "the wide add must deopt");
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the call chain never entered compiled code");
        assert!(bails > 0, "the printing callee must not be direct-called");
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "1\n4611686018427387909\n"
        );
    }

    #[test]
    fn a_non_int_argument_deopts_at_the_op() {
        let src = "\
fn add_one(x) -> int:
    return x + 1

print(add_one(1.5))
";
        let (interpreted, _, _) = run(src, false);
        let (compiled, _, bails) = run(src, true);
        assert!(bails > 0, "the float add must deopt");
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "2.5\n");
    }

    /// Task 2 — a float, a string, `None` and a boxed int all cross a compiled call. Each `id*`
    /// proto only reads a slot and returns it, so every entry returns through compiled code; the
    /// caller's print deopts for a non-int render and the interpreter prints it identically.
    #[test]
    fn non_int_arguments_flow_through_compiled_code() {
        let src = "\
big := 4611686018427387904
fn idf(x: float) -> float:
    return x
fn ids(x: str) -> str:
    return x
fn idn(x: int?) -> int?:
    return x
fn idi(x: int) -> int:
    return x

print(idf(1.5))
print(ids(\"hi\"))
print(idn(None))
print(idi(big))
";
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, _) = run(src, true);
        assert!(
            runs >= 4,
            "each non-int call must return through compiled code (runs={runs})"
        );
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "1.5\nhi\nNone\n4611686018427387904\n"
        );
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, _, _bails) = run(src, true);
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
            ("struct.chz", &["main"][..]),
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

    /// Wave 1a: a struct constructor, field reads and field writes compile as one body. The loop
    /// writes a field that the next iteration reads back, so a lost store shows up in the result.
    #[test]
    fn struct_fields_run_compiled_and_match() {
        let src = "\
struct Point:
    x: int
    y: int

fn shift(n: int) -> int:
    p := Point(1, 2)
    total := 0
    i := 0
    while i < n:
        total = total + p.x + p.y
        p.x = p.y
        p.y = total % 7
        i += 1
    return total

fn diff(a: Point, b: Point) -> int:
    return a.x - b.x

# `ConstStr` is refused, so this top-level proto stays interpreted and calls the two helpers
# below through `do_call`; a compiled caller's direct call would be refused (the helpers write a
# field), and the refusal would show up in `bails`.
tag := \"jit\"
print(tag.len())
print(shift(1000))
print(diff(Point(3, 2), Point(1, 9)))
";
        assert!(compiles(src, "shift"), "the struct loop is not compiled");
        assert!(compiles(src, "diff"), "the two-field read is not compiled");
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the struct loop did not reach the JIT");
        assert_eq!(bails, 0, "the struct loop deopted; it must run compiled");
        assert_eq!(compiled, interpreted);
        // `diff` is the regression shape: a second `GetField` runs while the first one's value
        // is still pending in SSA, so a result delivered through `vm.stack` would be popped in
        // the wrong order (it once returned -2 here).
        assert_eq!(String::from_utf8(compiled).unwrap(), "3\n6990\n2\n");
    }

    /// A direct call that deopts must not replay a heap write it already performed. The callee
    /// writes `c.n`, then its wide add deopts; the interpreter re-runs the *caller's* call, so the
    /// callee must never have been run in a replayable compiled call (D8). The counter is 1.
    #[test]
    fn a_direct_called_callee_that_wrote_a_field_does_not_replay() {
        let src = "\
struct Counter:
    n: int

fn bump(c: Counter, step: int) -> int:
    c.n = c.n + 1
    return c.n + step

fn outer(c: Counter, step: int) -> int:
    return bump(c, step)

fn main():
    c := Counter(0)
    print(outer(c, 4611686018427387903))
    print(c.n)

main()
";
        assert!(compiles(src, "bump"), "bump is not compiled");
        assert!(compiles(src, "outer"), "outer is not compiled");
        let (interpreted, _, _) = run(src, false);
        let (compiled, _, bails) = run(src, true);
        assert!(bails > 0, "the mutating call must be refused");
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "4611686018427387904\n1\n"
        );
    }

    /// A field write that the interpreter rejects (an `int8` field above its width) deopts from
    /// compiled code and raises the interpreter's exact fault, at the same span.
    #[test]
    fn a_struct_field_fault_deopts_and_matches_the_interpreter() {
        let src = "\
import int8 from std.ffi

struct Narrow:
    a: int8

fn write(n: int) -> int:
    x := Narrow(0)
    x.a = n
    return x.a

write(300)
";
        assert!(compiles(src, "write"), "the field write is not compiled");
        let (interpreted, _) = run_err(src, false);
        let (compiled, bails) = run_err(src, true);
        assert!(bails > 0, "the bad field write must deopt");
        assert_eq!(compiled, interpreted);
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the loop did not reach the JIT");
        assert_eq!(bails, 0, "the loop deopted; it must run compiled");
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, _, bails) = run(src, true);
        assert!(bails > 0, "the wide add must deopt");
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, _, bails) = run(src, true);
        assert!(bails > 0, "the wide literal must deopt");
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
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the loop did not return through compiled code");
        assert_eq!(bails, 0, "the loop deopted; it must run compiled");
        assert_eq!(compiled, interpreted);
        assert_eq!(String::from_utf8(compiled).unwrap(), "49995000\n");
    }

    /// Task 1 repro — direct slot access. A compiled loop writes a local, prints (a zero-arg print
    /// pushes its nil at the stack's end, so the push can grow `vm.stack` and move
    /// `&mut stack[base]`) and writes again, then deopts on a wide literal after the loop. Every slot
    /// access must use the re-derived base, and the deopt must resume with the loop's slot values
    /// and no replayed output.
    #[test]
    fn a_printing_loop_mutates_locals_across_a_stack_growth() {
        let src = "\
fn f(n: int) -> int:
    total := 0
    i := 0
    while i < n:
        total += i
        print(total)
        print()
        i += 1
    total += 4611686018427387904
    return total

print(f(5))
";
        assert!(compiles(src, "f"), "f is not compiled");
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the loop did not reach the JIT");
        assert!(bails > 0, "the wide literal after the loop must deopt");
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "0\n\n1\n\n3\n\n6\n\n10\n\n4611686018427387914\n"
        );
    }

    /// Task 1 repro — a deopt inside a stack-form binop whose right operand is still in SSA and
    /// whose left operand was popped from `vm.stack` (a call result). Subtraction is order
    /// sensitive, so a swapped restore would print the positive result; the interpreter must resume
    /// with both operands in their original order and box the wide difference once.
    #[test]
    fn a_mixed_ssa_and_stack_operand_deopt_restores_both() {
        let src = "\
fn one(a: int) -> int:
    return a

fn f() -> int:
    x := 4611686018427387903
    return one(-4611686018427387903) - x

print(f())
";
        assert!(compiles(src, "f"), "f is not compiled");
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the call chain never entered compiled code");
        assert!(bails > 0, "the mixed-operand subtract must deopt");
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "-9223372036854775806\n"
        );
    }

    /// Task 1 repro — a deopt whose two operands were both popped from `vm.stack` (two call
    /// results). The restore must push them bottom to top, the reverse of the pop order; a
    /// non-reversed restore would compute the positive difference here.
    #[test]
    fn a_two_stack_operand_deopt_restores_both_in_order() {
        let src = "\
fn one(a: int) -> int:
    return a

fn f() -> int:
    return one(-4611686018427387903) - one(4611686018427387903)

print(f())
";
        assert!(compiles(src, "f"), "f is not compiled");
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "the call chain never entered compiled code");
        assert!(bails > 0, "the two-stack-operand subtract must deopt");
        assert_eq!(compiled, interpreted);
        assert_eq!(
            String::from_utf8(compiled).unwrap(),
            "-9223372036854775806\n"
        );
    }
}
