//! VM: the optional Cranelift JIT (feature `jit`) — DEC-301 Task 4 spike.
//!
//! One proto shape, chosen for `fib`: an all-integer function whose reachable ops are locals,
//! `ConstInt`, `Add`/`Sub`/`Mul`/`Lt`, `AsBool`, a forward `Jump`/`JumpIfFalse`, `GetGlobalSlot`,
//! `Call`, and `Return`. It is the smallest honest slice of the ABI in
//! [`docs/design/jit-abi.md`](../../../docs/design/jit-abi.md):
//!
//! - the frame's locals are the interpreter's `stack[base+i]` slots — compiled code never invents a
//!   private local file;
//! - every operand crossing an op boundary is on the same operand stack the GC walks;
//! - a call is charged to `call_depth` and polls for a collection at the same point the interpreter's
//!   `Op::Call` does;
//! - the compiled function returns through [`Vm::return_finish`], so `defer`s, `RetAction` and the
//!   operand-stack truncation stay the interpreter's one implementation.
//!
//! **Eligibility is a refusal, not a shipping arm** (ABI §4.6): a proto with any unsupported
//! reachable op, a backward jump (a loop back-edge needs a safepoint), a mutable local
//! (`SetLocal`/`IncLocal`, so a bail can re-run the proto from scratch), or a generator is never
//! compiled and simply runs interpreted. A compiled function that meets a non-inline int, an
//! arithmetic overflow, a callee other than itself, or an out-of-range result bails: the caller
//! truncates the frame back to its slots, rewinds `ip` to 0, and the interpreter runs the proto.
//! The interpreter therefore stays the engine of record for every input the spike does not cover.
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

/// A compiled function closed successfully.
const OK: u64 = 0;
/// The compiled function met a shape this spike does not lower; fall back to the interpreter.
const BAIL: u64 = 1;
/// `host_pop_bool`: the popped value is `false` (true is [`OK`]).
const POPPED_FALSE: u64 = 1;
/// `host_pop_bool`: the popped value is not a bool (0/1 are the values).
const POPPED_NOT_BOOL: u64 = 2;

/// The C-ABI signature every compiled proto and every helper uses: `(vm, base, argc) -> status`.
const PARAMS: usize = 3;

/// A helper symbol the JIT imports. Its name is the JITBuilder key, so it is also what Cranelift
/// prints in a disassembly.
struct Helpers {
    push_int: FuncId,
    push_bits: FuncId,
    push_bool: FuncId,
    check_args: FuncId,
    load_local_bits: FuncId,
    pop_bits: FuncId,
    as_bool: FuncId,
    pop_bool: FuncId,
    get_global: FuncId,
    call: FuncId,
    ret: FuncId,
}

/// Per-proto compile state. `Compiled` holds the finalised entry point; the code it points at is
/// immutable and owned by the module, so the raw pointer is valid until this `Jit` drops.
#[derive(Clone, Copy)]
enum FuncState {
    Unknown,
    Ineligible,
    Compiled { ptr: *const u8 },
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
            "chezzi_jit_check_args",
            host_check_args as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_load_local_bits",
            host_load_local_bits as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_pop_bits",
            host_pop_bits as *const () as *const u8,
        );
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
        builder.symbol("chezzi_jit_return", host_return as *const () as *const u8);
        let mut module = JITModule::new(builder);
        let helpers = Helpers {
            push_int: declare_helper(&mut module, "chezzi_jit_push_int", 2),
            push_bits: declare_helper(&mut module, "chezzi_jit_push_bits", 2),
            push_bool: declare_helper(&mut module, "chezzi_jit_push_bool", 2),
            check_args: declare_helper(&mut module, "chezzi_jit_check_args", 3),
            load_local_bits: declare_helper(&mut module, "chezzi_jit_load_local_bits", 3),
            pop_bits: declare_helper(&mut module, "chezzi_jit_pop_bits", 2),
            as_bool: declare_helper(&mut module, "chezzi_jit_as_bool", 1),
            pop_bool: declare_helper(&mut module, "chezzi_jit_pop_bool", 1),
            get_global: declare_helper(&mut module, "chezzi_jit_get_global", 2),
            call: declare_helper(&mut module, "chezzi_jit_call", 4),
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
            FuncState::Compiled { ptr } => Some(ptr),
            FuncState::Ineligible => None,
            FuncState::Unknown => match self.compile(program, pid) {
                Ok(id) => {
                    if self.module.finalize_definitions().is_err() {
                        self.funcs[pid] = FuncState::Ineligible;
                        return None;
                    }
                    let ptr = self.module.get_finalized_function(id);
                    self.funcs[pid] = FuncState::Compiled { ptr };
                    Some(ptr)
                }
                Err(_) => {
                    self.funcs[pid] = FuncState::Ineligible;
                    None
                }
            },
        }
    }

    fn compile(&mut self, program: &Program, pid: ProtoId) -> Result<FuncId, ()> {
        let proto = &program.protos[pid];
        let reachable = reachable_ips(proto).ok_or(())?;
        if !reachable.iter().all(|&ip| op_supported(&proto.code[ip])) {
            return Err(());
        }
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
            bcx.append_block_params_for_function_params(entry);
            bcx.switch_to_block(entry);
            let params = bcx.block_params(entry).to_vec();
            let (vm, base, argc) = (params[0], params[1], params[2]);
            let n_slots = proto.n_slots as i64;
            let floor = bcx.ins().iadd_imm_s(base, n_slots);

            // The frame's arrival count must be the proto's exact arity: a short entry has
            // `JumpIfProvided` prologue ops, which are not in the supported set.
            let arity_ok = bcx.ins().icmp_imm_s(IntCC::Equal, argc, proto.arity as i64);
            let check = bcx.create_block();
            bcx.ins().brif(arity_ok, check, &[], bail, &[]);
            bcx.switch_to_block(check);

            // Every parameter must be an inline int; the helpers below only lower that tag.
            let check_args = declare(&mut self.module, &mut bcx, self.helpers.check_args);
            let call = bcx.ins().call(check_args, &[vm, base, argc]);
            let status = bcx.inst_results(call)[0];
            let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);

            let blocks: HashMap<usize, Block> = reachable
                .iter()
                .map(|&ip| (ip, bcx.create_block()))
                .collect();
            let first = blocks[&0];
            let again = bcx.create_block();
            bcx.ins().brif(bad, bail, &[], again, &[]);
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
                        let (int, bad0) = int_of(&mut bcx, bits);
                        let rhs = bcx.ins().iconst(types::I64, *val);
                        if matches!(*kind, crate::base::op::BinKind::Lt) {
                            let push = declare(&mut self.module, &mut bcx, self.helpers.push_bool);
                            let lt = bcx.ins().icmp(IntCC::SignedLessThan, int, rhs);
                            let lt = bcx.ins().uextend(types::I64, lt);
                            let call = bcx.ins().call(push, &[vm, lt]);
                            let status = bcx.inst_results(call)[0];
                            let status_bad =
                                bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                            let bad = bcx.ins().bor(bad0, status_bad);
                            next_of(&blocks, ip, &mut bcx, bail, bad)
                        } else {
                            let push = declare(&mut self.module, &mut bcx, self.helpers.push_int);
                            let (value, failed) = int_bin(&mut bcx, int, rhs, *kind);
                            let bad = bcx.ins().bor(bad0, failed);
                            let value = bcx.ins().select(bad, rhs, value);
                            let call = bcx.ins().call(push, &[vm, value]);
                            let status = bcx.inst_results(call)[0];
                            let status_bad =
                                bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                            let bad = bcx.ins().bor(bad, status_bad);
                            next_of(&blocks, ip, &mut bcx, bail, bad)
                        }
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
                        let not_int = bcx.ins().bor(bx, by);
                        if matches!(*kind, crate::base::op::BinKind::Lt) {
                            let push = declare(&mut self.module, &mut bcx, self.helpers.push_bool);
                            let lt = bcx.ins().icmp(IntCC::SignedLessThan, x, y);
                            let lt = bcx.ins().uextend(types::I64, lt);
                            let call = bcx.ins().call(push, &[vm, lt]);
                            let status = bcx.inst_results(call)[0];
                            let status_bad =
                                bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                            let bad = bcx.ins().bor(not_int, status_bad);
                            next_of(&blocks, ip, &mut bcx, bail, bad)
                        } else {
                            let push = declare(&mut self.module, &mut bcx, self.helpers.push_int);
                            let (value, failed) = int_bin(&mut bcx, x, y, *kind);
                            let bad = bcx.ins().bor(not_int, failed);
                            let value = bcx.ins().select(bad, y, value);
                            let call = bcx.ins().call(push, &[vm, value]);
                            let status = bcx.inst_results(call)[0];
                            let status_bad =
                                bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                            let bad = bcx.ins().bor(bad, status_bad);
                            next_of(&blocks, ip, &mut bcx, bail, bad)
                        }
                    }
                    Op::Add | Op::Sub | Op::Mul | Op::Lt => {
                        let pop = declare(&mut self.module, &mut bcx, self.helpers.pop_bits);
                        let rb = bcx.ins().call(pop, &[vm, floor]);
                        let lb = bcx.ins().call(pop, &[vm, floor]);
                        let rb = bcx.inst_results(rb)[0];
                        let lb = bcx.inst_results(lb)[0];
                        let (r, br) = int_of(&mut bcx, rb);
                        let (l, bl) = int_of(&mut bcx, lb);
                        if matches!(&proto.code[ip], Op::Lt) {
                            let push = declare(&mut self.module, &mut bcx, self.helpers.push_bool);
                            let lt = bcx.ins().icmp(IntCC::SignedLessThan, l, r);
                            let lt = bcx.ins().uextend(types::I64, lt);
                            bcx.ins().call(push, &[vm, lt]);
                            let bad = bcx.ins().bor(bl, br);
                            next_of(&blocks, ip, &mut bcx, bail, bad)
                        } else {
                            let kind = if matches!(&proto.code[ip], Op::Add) {
                                op::BinKind::Add
                            } else if matches!(&proto.code[ip], Op::Sub) {
                                op::BinKind::Sub
                            } else {
                                op::BinKind::Mul
                            };
                            let push = declare(&mut self.module, &mut bcx, self.helpers.push_int);
                            let (value, failed) = int_bin(&mut bcx, l, r, kind);
                            let bad = bcx.ins().bor(bl, br);
                            let bad = bcx.ins().bor(bad, failed);
                            let value = bcx.ins().select(bad, l, value);
                            let call = bcx.ins().call(push, &[vm, value]);
                            let status = bcx.inst_results(call)[0];
                            let status_bad =
                                bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                            let bad = bcx.ins().bor(bad, status_bad);
                            next_of(&blocks, ip, &mut bcx, bail, bad)
                        }
                    }
                    Op::AsBool => {
                        let as_bool = declare(&mut self.module, &mut bcx, self.helpers.as_bool);
                        let call = bcx.ins().call(as_bool, &[vm]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::JumpIfFalse(t) => {
                        let pop = declare(&mut self.module, &mut bcx, self.helpers.pop_bool);
                        let call = bcx.ins().call(pop, &[vm]);
                        let status = bcx.inst_results(call)[0];
                        let not_bool =
                            bcx.ins()
                                .icmp_imm_s(IntCC::Equal, status, POPPED_NOT_BOOL as i64);
                        let check = bcx.create_block();
                        bcx.ins().brif(not_bool, bail, &[], check, &[]);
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
                        let call = bcx.ins().call(get, &[vm, slot]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
                    }
                    Op::Call(argc) => {
                        let call_h = declare(&mut self.module, &mut bcx, self.helpers.call);
                        let pid = bcx.ins().iconst(types::I64, pid as i64);
                        let argc = bcx.ins().iconst(types::I64, *argc as i64);
                        let call = bcx.ins().call(call_h, &[vm, pid, argc, floor]);
                        let status = bcx.inst_results(call)[0];
                        let bad = bcx.ins().icmp_imm_s(IntCC::NotEqual, status, OK as i64);
                        next_of(&blocks, ip, &mut bcx, bail, bad)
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
                    Op::Jump(_)
                    | Op::ConstFloat(_)
                    | Op::ConstStr(_)
                    | Op::ConstBytes(_)
                    | Op::True
                    | Op::False
                    | Op::Nil
                    | Op::Pop
                    | Op::Assert { .. }
                    | Op::LoadBuiltin(_)
                    | Op::SetLocal(_)
                    | Op::DefineGlobalSlot(_)
                    | Op::SetGlobalSlot(_)
                    | Op::GetCaptured(_)
                    | Op::Div
                    | Op::Mod
                    | Op::Neg
                    | Op::Not
                    | Op::LtEq
                    | Op::Gt
                    | Op::GtEq
                    | Op::Eq
                    | Op::NotEq
                    | Op::BitAnd
                    | Op::BitOr
                    | Op::BitXor
                    | Op::Shl
                    | Op::Shr
                    | Op::Contains
                    | Op::AsInt
                    | Op::IncLocal { .. }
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
                    | Op::CallPrint(_)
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
                        let bailv = bcx.ins().iconst(types::I64, BAIL as i64);
                        bcx.ins().return_(&[bailv]);
                        None
                    }
                };
                if let Some(next) = next {
                    bcx.ins().jump(next, &[]);
                }
            }

            bcx.switch_to_block(bail);
            let bailv = bcx.ins().iconst(types::I64, BAIL as i64);
            bcx.ins().return_(&[bailv]);
            bcx.seal_all_blocks();
            bcx.finalize(self.module.target_config());
        }

        self.module.define_function(id, &mut ctx).map_err(|_| ())?;
        self.module.clear_context(&mut ctx);
        Ok(id)
    }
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
fn next_of(
    blocks: &HashMap<usize, Block>,
    ip: usize,
    bcx: &mut FunctionBuilder<'_>,
    bail: Block,
    bad: cranelift_codegen::ir::Value,
) -> Option<Block> {
    let next = *blocks.get(&(ip + 1))?;
    bcx.ins().brif(bad, bail, &[], next, &[]);
    None
}

/// A `false` failure flag, for an op that cannot fail.
fn none(bcx: &mut FunctionBuilder<'_>) -> cranelift_codegen::ir::Value {
    bcx.ins().iconst(types::I8, 0)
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

/// The reachable instruction indices from 0, or `None` when the shape is not spike-eligible:
/// a backward jump (a loop back-edge without a poll), an unreachable fall-off, or an empty body.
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
            if *t >= code.len() || *t <= ip {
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

/// The one op set the spike lowers. Everything else (mutation, loops, hooks, containers, floats,
/// builtins) is a deterministic refusal.
fn op_supported(op: &Op) -> bool {
    use crate::base::op::BinKind;
    matches!(
        op,
        Op::ConstInt(_)
            | Op::GetLocal(_)
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Lt
            | Op::AsBool
            | Op::Jump(_)
            | Op::JumpIfFalse(_)
            | Op::GetGlobalSlot(_)
            | Op::Call(_)
            | Op::Return
    ) || matches!(
        op,
        Op::BinLocalConst { kind, .. } | Op::BinLocalLocal { kind, .. }
            if matches!(kind, BinKind::Add | BinKind::Sub | BinKind::Mul | BinKind::Lt)
    )
}

// ===== helpers called from compiled code =====
//
// Each receives the running `Vm` as a raw pointer. The compiled function was entered from
// `Vm::try_run_jit`, which passes its own `self`; the helpers touch only the operand stack, the
// current frame and `call_depth`, and they never allocate a heap object, so no GC root can go
// missing. `host_call` polls before a nested call, exactly as a dispatched `Op::Call` does.

extern "C" fn host_push_int(vm: *mut Vm, n: i64) -> u64 {
    let vm = unsafe { &mut *vm };
    if !(Value::INT_MIN_INLINE..=Value::INT_MAX_INLINE).contains(&n) {
        return BAIL;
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
        return BAIL;
    };
    if end > vm.stack.len() || !vm.stack[base..end].iter().all(|v| v.is_int()) {
        return BAIL;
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
        None => BAIL,
    }
}

extern "C" fn host_pop_bool(vm: *mut Vm) -> u64 {
    let vm = unsafe { &mut *vm };
    match vm.stack.pop().and_then(|v| v.as_bool()) {
        Some(true) => OK,
        Some(false) => POPPED_FALSE,
        None => POPPED_NOT_BOOL,
    }
}

extern "C" fn host_get_global(vm: *mut Vm, slot: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let Some(frame) = vm.frames.last() else {
        return BAIL;
    };
    let (home, span) = (frame.home, frame.call_span);
    match vm.read_slot(home, slot as u32, span) {
        Ok(v) => {
            vm.stack.push(v);
            OK
        }
        Err(_) => BAIL,
    }
}

extern "C" fn host_call(vm: *mut Vm, pid: u64, argc: u64, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    let (pid, argc, floor) = (pid as usize, argc as usize, floor as usize);
    if vm.stack.len() < floor + argc + 1 {
        return BAIL;
    }
    let at = vm.stack.len() - argc;
    let callee_idx = at - 1;
    let callee = vm.stack[callee_idx];
    let same_proto = match callee.as_obj() {
        Some(h) => match vm.heap.get(h) {
            Obj::Func { proto, .. } => *proto == pid,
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
            | Obj::Generator(_) => false,
        },
        None => false,
    };
    if !same_proto || vm.program.protos[pid].arity != argc {
        return BAIL;
    }
    if !vm.stack[at..at + argc].iter().all(|v| v.is_int()) {
        return BAIL;
    }
    // Charge and bound the call through the interpreter's own entry guard: it bumps
    // `call_depth`, reads the run-wide halt (`os.exit`, `--max-heap`, a deadlock verdict) and
    // raises the one depth error. A refused entry bails to the interpreter, which re-runs the
    // proto and raises the same fault at the same point.
    let span = vm.frames.last().map_or(Span::RUNTIME, |f| f.call_span);
    if vm.frame_depth_guard(true, span).is_err() {
        return BAIL;
    }
    vm.gc_poll();
    let n_slots = vm.program.protos[pid].n_slots;
    while vm.stack.len() < at + n_slots {
        vm.stack.push(Value::nil());
    }
    let Some(ptr) = vm.jit.as_ref().and_then(|j| match j.funcs[pid] {
        FuncState::Compiled { ptr } => Some(ptr),
        FuncState::Unknown | FuncState::Ineligible => None,
    }) else {
        vm.call_depth -= 1;
        return BAIL;
    };
    // SAFETY: `ptr` is a finalised function of `vm.jit`'s module with this exact signature.
    let f: extern "C" fn(*mut Vm, u64, u64) -> u64 = unsafe { mem::transmute(ptr) };
    let status = f(vm as *mut Vm, at as u64, argc as u64);
    vm.call_depth -= 1;
    if status == OK
        && let Some(result) = vm.stack.pop()
    {
        vm.stack.truncate(callee_idx);
        vm.stack.push(result);
    }
    status
}

extern "C" fn host_return(vm: *mut Vm, floor: u64) -> u64 {
    let vm = unsafe { &mut *vm };
    if let Some(value) = vm.stack.pop() {
        vm.stack.truncate(floor as usize);
        vm.stack.push(value);
    }
    OK
}

impl Vm {
    /// Run `pid`'s compiled proto for the current frame, at `ip == 0`. `Ok(true)` means the frame
    /// returned (through [`Vm::return_finish`]); `Ok(false)` means "run it interpreted", with the
    /// operand stack restored to the frame's slots.
    pub(super) fn try_run_jit(&mut self, pid: ProtoId) -> Result<bool, RuntimeError> {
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
        // SAFETY: `ptr` is a finalised function of this VM's JIT module with this signature. The
        // compiled body reads/writes this `Vm`'s operand stack and frame slots only, and polls at
        // every call (see the helpers above).
        let f: extern "C" fn(*mut Vm, u64, u64) -> u64 = unsafe { mem::transmute(ptr) };
        let status = f(self as *mut Vm, base as u64, argc as u64);
        if status == OK {
            self.jit_runs
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            self.return_finish(None)?;
            Ok(true)
        } else {
            let floor = base + self.program.protos[pid].n_slots;
            self.stack.truncate(floor);
            self.frames[fi].ip = 0;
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

    #[test]
    fn a_non_int_argument_bails_to_the_interpreter() {
        let src = "\
fn add_one(x) -> int:
    return x + 1

print(add_one(1.5))
";
        let (interpreted, _) = run(src, false);
        let (compiled, runs) = run(src, true);
        assert_eq!(
            runs, 0,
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
}
