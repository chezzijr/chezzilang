//! VM: the optional Cranelift JIT (feature `jit`) — DEC-301 Task 4 spike, Task 6 coverage, and
//! direct slot access (the second-gate plan's Task 1).
//!
//! `op_class` (`jit_ops.rs`) says which ops are lowered here. Field, list item, global
//! and `match` ops read the object directly (`jit_access.rs`). Their slow cases, and the constructor and
//! map ops, are helper arms that take their operand words and call the interpreter's own cores (see
//! [`host_get_field`]); a failure deopts. A method call resolves the runtime receiver's
//! method-table entry in the `jit_native_method` seam and runs the same core the interpreter runs, so
//! any receiver outside that set deopts at the call. Arguments, locals and returns carry any `Value`
//! word; the arithmetic lowering takes two inline ints or two inline floats (`jit_float.rs`), with no test
//! for one of a known kind (`jit_facts.rs`, `jit_plain.rs`), and deopts
//! on anything else. It is the smallest
//! honest slice of the ABI in
//! [`docs/design/jit-abi.md`](../../../docs/design/jit-abi.md):
//!
//! - the frame's locals are the interpreter's `stack[base+i]` slots — compiled code loads and
//!   stores them directly through a `&mut stack[base]` it re-derives after any push that can grow
//!   the buffer; a register copy of a local's number is never the only one (`jit_plain.rs`);
//! - every operand crossing an op boundary is on the same operand stack the GC walks: a
//!   straight-line run keeps operands in Cranelift SSA and spills them in order at its safepoint
//!   or before a deopt (ABI §8.3);
//! - a call is charged to `call_depth` and polls for a collection at the same point the interpreter's
//!   `Op::Call` does; a loop back-edge runs the interpreter's own checkpoint (deadline, cancel,
//!   run-wide halt, GC collection, reduction budget) and leaves a pending fault for
//!   [`Vm::on_step_fault`];
//! - the compiled function returns through [`Vm::return_finish`], so `RetAction` and the operand-stack
//!   truncation stay the interpreter's one implementation. A body with a `defer` or a `parallel` block
//!   returns in the interpreter, which runs them.
//!
//! **An op without a lowering is a planned exit** (ABI §4.6): the interpreter runs it, then the frame
//! goes back into compiled code. Only a proto with an out-of-range jump target or a backward conditional
//! jump, or a generator, is never compiled. A compiled function that meets a non-inline int, an
//! arithmetic overflow, a non-int comparison, a zero divisor, a callee that is not compiled
//! or that needs its own frame, or an out-of-range result **deopts**: the operand stack is left
//! at that op's entry and [`Vm::try_run_jit`] resumes the interpreter at that same instruction,
//! with the locals the compiled code already wrote. A deopt never restarts the proto, so no side
//! effect replays. In a nested call, every compiled caller becomes an interpreter frame at its pending
//! call ([`CALL_YIELD`]), so the calls that led there do not run again. A reduction yield re-enters the compiled loop at its header. The
//! interpreter therefore stays the engine of record for every input the lowering does not cover.
//!
//! The `jit` feature is off by default in the `chezzi-vm` library and on in the `chezzi` CLI's
//! default build. With it on, hot protos compile and run; a test
//! that needs the interpreter clears `Vm::jit_enabled`. One Cranelift module and eligibility table
//! serves the whole run ([`SharedJit`]): the root `Vm` makes it, every worker clones the `Arc`, and
//! each `Vm` keeps a lock-free local copy of the entry table for its per-call lookup. Why each
//! helper exists and what it owns is in [`docs/design/jit-abi.md`] §10.

use super::jit_facts::{Facts, Num, State, facts, step};
use super::jit_heat::{Heat, hot_from_env};
use super::jit_host::*;
use super::jit_layout::ObjLayout;
use super::jit_ops::{
    OpClass, helper_method, needs_frame, op_class, reachable_ips, resume_points,
    returns_interpreted,
};
use super::jit_poll::{back_edge_poll, call_poll};
use super::*;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlagsData, StackSlotData, StackSlotKind, UserFuncName, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch, Variable};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};
use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::{Arc, OnceLock};

#[path = "jit_access.rs"]
mod access;
#[path = "jit_inline.rs"]
mod inline;
#[path = "jit_map.rs"]
mod map;
#[path = "jit_virtual.rs"]
mod virtuals;
pub(super) use access::DIRECT;
pub(super) use inline::inline_implementors;
use inline::{Inlined, inline_callee, inlined_carrier, is_inlined};
use virtuals::{Objects, read_at_once, virtual_objects};

/// A compiled function closed successfully.
pub(super) const OK: u64 = 0;
/// A loop back-edge checkpoint captured a fault in `Vm::jit_halt`; the interpreter's fault funnel
/// (`Vm::on_step_fault`) must see it before any other step runs.
pub(super) const HALT: u64 = 1;
/// The reduction budget ran out at the outermost compiled back-edge; resume the interpreter at
/// `Vm::jit_resume_ip` so the dispatcher can yield this fiber at its safepoint.
pub(super) const YIELD: u64 = 2;
/// A nested compiled call stopped before its end: the reduction budget ran out (`run_compiled`'s
/// charge), the chain reached [`JIT_MAX_NEST`], or a callee deopted. The nested compiled frames on the
/// way out materialize themselves as interpreter frames parked at their pending calls
/// (`Vm::jit_resume_ip` carries each pending call's ip, rewritten per level), so the whole chain stays
/// and the deepest frame goes on — no completed subcall is replayed.
pub(super) const CALL_YIELD: u64 = 3;
/// A deopt status carries the instruction to resume the interpreter at: `BAIL_BASE | ip`. At a
/// bail the operand stack is back at that op's entry state, so the interpreter runs exactly that
/// instruction — no restart, no replayed side effect. The compiled prologue bails at ip 0.
pub(super) const BAIL_BASE: u64 = 1 << 32;
/// `host_pop_bool`: the popped value is `false` (true is [`OK`]).
pub(super) const POPPED_FALSE: u64 = 1;
/// `host_pop_bool`: the popped value is not a bool (0/1 are the values).
pub(super) const POPPED_NOT_BOOL: u64 = 2;
/// `host_iter_next`: the cursor is at its end.
pub(super) const ITER_END: u64 = 1;
/// Compiled calls that may nest on the host Rust stack. A compiled frame is a host frame; the
/// interpreter's call flattening (its heap `frames` `Vec`) is what lets a deep plain recursion run on
/// a 1 MiB stack, so past this depth the compiled chain moves to heap frames ([`CALL_YIELD`]) and goes
/// on compiled above them. The hot benchmarks nest well below it (`fib(30)` is depth 30).
pub(super) const JIT_MAX_NEST: u32 = 256;

/// The C-ABI signature every compiled proto uses: `(vm, base, argc)` plus the proto's start
/// selector (`0` for the prologue, `ip + 1` for a loop header) and the frame's home module (the
/// `GetGlobalSlot` namespace) -> status.
const PARAMS: usize = 5;

/// A helper symbol the JIT imports. Its name is the JITBuilder key, so it is also what Cranelift
/// prints in a disassembly.
pub(super) struct Helpers {
    slot_base: FuncId,
    push_bits: FuncId,
    pop_bits: FuncId,
    pop_any: FuncId,
    as_bool: FuncId,
    pop_bool: FuncId,
    get_global: FuncId,
    set_global: FuncId,
    get_captured: FuncId,
    make_float: FuncId,
    unbox_float: FuncId,
    unbox_int: FuncId,
    eq: FuncId,
    new_struct: FuncId,
    new_enum: FuncId,
    new_list: FuncId,
    new_tuple: FuncId,
    new_map: FuncId,
    set_index: FuncId,
    method: FuncId,
    method_dispatch: FuncId,
    truncate: FuncId,
    inline_call: FuncId,
    iter_init: FuncId,
    iter_next: FuncId,
    get_index: FuncId,
    body_index: FuncId,
    body_len: FuncId,
    contains: FuncId,
    const_str: FuncId,
    to_str: FuncId,
    build_str: FuncId,
    get_field: FuncId,
    set_field: FuncId,
    call: FuncId,
    call_proto: FuncId,
    call_print: FuncId,
    pub(super) poll: FuncId,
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
pub(super) struct Effects {
    /// The body needs its own `CallFrame` ([`needs_frame`]). A direct-called body has none: the top
    /// frame is its caller's. Such a proto is never direct-called.
    pub(super) needs_frame: bool,
}

/// A `Vm`'s handle on the run's JIT state and its lock-free per-call lookup cache.
///
/// One [`SharedJit`] serves every `Vm` of a run: the root `Vm` makes it and [`Vm::spawn_worker`]
/// clones the `Arc`, so a spawn-heavy program compiles and scans each proto once for the whole run
/// instead of once per task. The compiled code takes `*mut Vm`, not a borrowed `self`, so one
/// module serves every `Vm`.
///
/// `funcs` is this `Vm`'s copy of the eligibility/entry table. `entry` reads it first and locks the
/// shared state only on the cold path (a proto this `Vm` has not looked up yet), so the per-call
/// cost stays a plain `Vec` index.
pub(super) struct Jit {
    shared: Arc<SharedJit>,
    funcs: Vec<FuncState>,
    /// One resolved-callee cache per compiled `Op::Call` site (indexed by the site id the lowering
    /// embeds). Per `Jit` = per `Vm`, so no locking: a `Jit` is never shared across threads. A hit
    /// skips the callee's heap walk, arity check, entry lookup and effects scan.
    pub(super) call_sites: Vec<CallCache>,
    /// One cache per `CallMethod`/`CallHook` site, indexed by the op's own `ic` (the interpreter's
    /// method-IC id, dense `0..program.method_ic_sites`). Every way is keyed by the receiver shape
    /// and the method id; a hit skips `method_entry`, the arity check, the entry lookup and the
    /// effects read. The table is immutable per program, so no live-heap validation is needed.
    pub(super) method_sites: Vec<[Option<MethodWay>; METHOD_WAYS]>,
}
/// A resolved callee for one `Op::Call` site. `word` is the callee `Value` this entry was built
/// from; it is only a fast reject — a swept slot can be reused, so a hit also re-reads the heap
/// object at `word` and requires the same `(proto, home)` (see `host_call`). `ptr` is the
/// compiled entry, valid for the run's module lifetime.
#[derive(Clone, Copy, Default)]
pub(super) struct CallCache {
    pub(super) word: u64,
    pub(super) pid: ProtoId,
    pub(super) home: u32,
    pub(super) ptr: usize,
    pub(super) n_slots: u32,
    pub(super) effects: Effects,
}

/// How many receiver shapes one `CallMethod` site remembers: the interpreter's method IC keeps
/// four ways, and the megamorphic bench rotates exactly four.
pub(super) const METHOD_WAYS: usize = 4;

/// One resolved method entry at a `CallMethod`/`CallHook` site.
#[derive(Clone, Copy)]
pub(super) struct MethodWay {
    pub(super) shape: super::method_call::ShapeKey,
    pub(super) method: crate::base::method_table::MethodId,
    pub(super) target: MethodTarget,
}

/// What a cached `MethodWay` runs. The method table is immutable per program, so a shape and a
/// method id are the whole key; no live-heap re-validation is needed (unlike a call site's cached
/// callee word, which can be a swept slot).
#[derive(Clone, Copy)]
pub(super) enum MethodTarget {
    /// A method body: its home module index, compiled entry (`0` = not compiled), slot count and
    /// effects. A zero entry bails, as the resolver would.
    Proto {
        home: u32,
        pid: ProtoId,
        ptr: usize,
        n_slots: u32,
        effects: Effects,
    },
    /// A whitelisted native core (`push`, `len`, `join`).
    Native(crate::base::method_table::NativeArm),
}

/// The per-run half of the JIT: the Cranelift module and the authoritative eligibility table.
///
/// It is bound to the run's one `Program`: `Jit::new` sizes from it and `Jit::entry` compiles only
/// that program, so a table can never hand program A's compiled entry to program B's proto. The
/// ISA and module are built on the first proto that actually compiles, not at construction. A task
/// gets a fresh `Vm`, and a spawn-heavy program's task protos are often all ineligible; a module
/// build for each of them dominated `spawn_daemon_grid` (one build per daemon).
pub(super) struct SharedJit {
    /// The program this table is for. Kept here so the table cannot outlive the proto metadata its
    /// compiled entry points were derived from.
    program: Arc<Program>,
    /// `call_site_base[pid]` is the first call-site id of `pid`'s body; the ids are dense over the
    /// program's `Op::Call` ops, so one `Jit`'s cache is a flat `Vec`.
    call_site_base: Vec<usize>,
    /// Total `Op::Call` ops in the program (the cache's length).
    call_site_count: usize,
    state: Mutex<SharedState>,
    pub(super) heat: Heat,
    /// `resume[pid]`: the [`resume_points`] of a compiled proto, set once with its entry.
    resume: Vec<OnceLock<Box<[usize]>>>,
    /// Test-only: `Jit::compile` calls for this run, one eligibility scan each. Proves a proto is
    /// scanned and compiled once even when several `Vm`s or threads ask for it.
    #[cfg(test)]
    scans: AtomicUsize,
    /// Test-only: calls of the back-edge helper this run (`host_poll`), over every `Vm`.
    #[cfg(test)]
    pub(super) poll_calls: AtomicUsize,
    /// Test-only: calls of a field, item, length or global helper this run (`count_access`).
    #[cfg(test)]
    pub(super) access_calls: AtomicUsize,
}

/// Everything the cold path mutates, behind [`SharedJit::state`]. The table is sized lazily to the
/// program's proto count, so a run that never attempts a compiled proto allocates no table.
struct SharedState {
    cranelift: Option<Box<Cranelift>>,
    funcs: Vec<FuncState>,
}

/// The expensive half: the Cranelift module and its declared helpers.
struct Cranelift {
    module: JITModule,
    helpers: Helpers,
    layout: ObjLayout,
}

/// SAFETY: the only non-`Send` field is a `*const u8` in `FuncState` to executable memory owned by
/// the `SharedJit` that `Jit::shared` keeps alive; the pointer does not move with this value, and
/// the module outlives every `Jit` that uses it. Compiled code reads `Arc<Program>` data, reads and
/// writes the calling `Vm`'s stack and slots, and reaches the run's heap only through the
/// interpreter's helpers; a `Jit` is never shared across threads (each worker owns its `Vm`).
unsafe impl Send for Jit {}

/// SAFETY: the raw pointers in `funcs` point into executable memory owned by `cranelift` in the
/// same value, which lives as long as every `Arc<SharedJit>`. That code is immutable and reentrant:
/// it reads `Arc<Program>`, writes the calling `Vm`'s stack and slots, and writes the run's shared
/// heap only through the interpreter's helper cores, so any number of threads may hold a pointer
/// and run it. Every mutation of the table and of the Cranelift module happens under `state`'s
/// mutex, and a `JitModule` is moved between threads only through that guard.
unsafe impl Send for SharedJit {}
unsafe impl Sync for SharedJit {}

impl SharedJit {
    pub(super) fn new(program: Arc<Program>, hot: u32) -> SharedJit {
        let mut call_site_base = Vec::with_capacity(program.protos.len());
        let mut total = 0;
        for proto in &program.protos {
            call_site_base.push(total);
            total += proto
                .code
                .iter()
                .filter(|op| matches!(op, Op::Call(_)))
                .count();
        }
        SharedJit {
            heat: Heat::new(&program, hot),
            resume: program.protos.iter().map(|_| OnceLock::new()).collect(),
            program,
            call_site_base,
            call_site_count: total,
            state: Mutex::new(SharedState {
                cranelift: None,
                funcs: Vec::new(),
            }),
            #[cfg(test)]
            scans: AtomicUsize::new(0),
            #[cfg(test)]
            poll_calls: AtomicUsize::new(0),
            #[cfg(test)]
            access_calls: AtomicUsize::new(0),
        }
    }
}

impl Jit {
    pub(super) fn new(shared: Arc<SharedJit>) -> Jit {
        let n_protos = shared.program.protos.len();
        let n_sites = shared.call_site_count;
        let n_method_sites = shared.program.method_ic_sites as usize;
        Jit {
            shared,
            funcs: vec![FuncState::Unknown; n_protos],
            call_sites: vec![CallCache::default(); n_sites],
            method_sites: vec![[None; METHOD_WAYS]; n_method_sites],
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
        flags.set("opt_level", "speed").expect("flag");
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
            "chezzi_jit_set_global",
            host_set_global as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_get_captured",
            host_get_captured as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_make_float",
            host_make_float as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_unbox_float",
            host_unbox_float as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_unbox_int",
            host_unbox_int as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_eq", host_eq as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_new_struct",
            host_new_struct as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_new_enum",
            host_new_enum as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_new_list",
            host_new_list as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_new_tuple",
            host_new_tuple as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_new_map", host_new_map as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_set_index",
            host_set_index as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_method", host_method as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_method_dispatch",
            host_method_dispatch as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_truncate",
            host_truncate as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_inline_call",
            host_inline_call as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_iter_init",
            host_iter_init as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_iter_next",
            host_iter_next as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_get_index",
            host_get_index as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_body_index",
            host_body_index as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_body_len",
            host_body_len as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_contains",
            host_contains as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_const_str",
            host_const_str as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_to_str", host_to_str as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_build_str",
            host_build_str as *const () as *const u8,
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
            "chezzi_jit_call_proto",
            host_call_proto as *const () as *const u8,
        );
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
            get_global: declare_helper(&mut module, "chezzi_jit_get_global", 4),
            set_global: declare_helper(&mut module, "chezzi_jit_set_global", 4),
            get_captured: declare_helper(&mut module, "chezzi_jit_get_captured", 3),
            make_float: declare_helper(&mut module, "chezzi_jit_make_float", 2),
            unbox_float: declare_helper(&mut module, "chezzi_jit_unbox_float", 2),
            unbox_int: declare_helper(&mut module, "chezzi_jit_unbox_int", 2),
            eq: declare_helper(&mut module, "chezzi_jit_eq", 5),
            new_struct: declare_helper(&mut module, "chezzi_jit_new_struct", 4),
            new_enum: declare_helper(&mut module, "chezzi_jit_new_enum", 11),
            new_list: declare_helper(&mut module, "chezzi_jit_new_list", 2),
            new_tuple: declare_helper(&mut module, "chezzi_jit_new_tuple", 3),
            new_map: declare_helper(&mut module, "chezzi_jit_new_map", 5),
            set_index: declare_helper(&mut module, "chezzi_jit_set_index", 4),
            method: declare_helper(&mut module, "chezzi_jit_method", 10),
            method_dispatch: declare_helper(&mut module, "chezzi_jit_method_dispatch", 9),
            truncate: declare_helper(&mut module, "chezzi_jit_truncate", 2),
            inline_call: declare_helper(&mut module, "chezzi_jit_inline_call", 5),
            iter_init: declare_helper(&mut module, "chezzi_jit_iter_init", 1),
            iter_next: declare_helper(&mut module, "chezzi_jit_iter_next", 3),
            get_index: declare_helper(&mut module, "chezzi_jit_get_index", 5),
            body_index: declare_helper(&mut module, "chezzi_jit_body_index", 4),
            body_len: declare_helper(&mut module, "chezzi_jit_body_len", 4),
            contains: declare_helper(&mut module, "chezzi_jit_contains", 5),
            const_str: declare_helper(&mut module, "chezzi_jit_const_str", 2),
            to_str: declare_helper(&mut module, "chezzi_jit_to_str", 4),
            build_str: declare_helper(&mut module, "chezzi_jit_build_str", 2),
            get_field: declare_helper(&mut module, "chezzi_jit_get_field", 6),
            set_field: declare_helper(&mut module, "chezzi_jit_set_field", 6),
            call: declare_helper(&mut module, "chezzi_jit_call", 8),
            call_proto: declare_helper(&mut module, "chezzi_jit_call_proto", 8),
            call_print: declare_helper(&mut module, "chezzi_jit_call_print", 5),
            poll: declare_helper(&mut module, "chezzi_jit_poll", 6),
            ret: declare_helper(&mut module, "chezzi_jit_return", 2),
        };
        Cranelift {
            module,
            helpers,
            layout: ObjLayout::probe(),
        }
    }
}

impl Jit {
    /// The finalised entry point for `pid`, compiled once for the run when the proto is hot
    /// ([`Heat`]). `None` means the proto is cold or ineligible; the interpreter runs it.
    ///
    /// The hot path is the local table. A proto this `Vm` has not seen is looked up in the run's
    /// table under the mutex (and compiled there against the table's program if it is still
    /// `Unknown`); a hit is copied into the local table so every later call is a plain index.
    pub(super) fn entry(&mut self, pid: ProtoId) -> Option<*const u8> {
        let program = &self.shared.program;
        let state = match self.funcs[pid] {
            FuncState::Compiled { .. } | FuncState::Ineligible => self.funcs[pid],
            FuncState::Unknown => {
                if !self.shared.heat.add(pid) {
                    return None;
                }
                let call_base = self.shared.call_site_base[pid];
                let mut shared = self.shared.state.lock().unwrap_or_else(|e| e.into_inner());
                if shared.funcs.is_empty() {
                    shared
                        .funcs
                        .resize(program.protos.len(), FuncState::Unknown);
                }
                let state = match shared.funcs[pid] {
                    FuncState::Unknown => {
                        // One thread compiles at a time (the mutex); the module keeps serving
                        // every `Vm` because compiled code is program-derived and reentrant.
                        #[cfg(test)]
                        self.shared.scans.fetch_add(1, Ordering::Relaxed);
                        let state =
                            match Self::compile(program, pid, &mut shared.cranelift, call_base) {
                                Ok((ptr, effects, resume)) => {
                                    let _ = self.shared.resume[pid].set(resume);
                                    FuncState::Compiled { ptr, effects }
                                }
                                Err(_) => FuncState::Ineligible,
                            };
                        shared.funcs[pid] = state;
                        state
                    }
                    state @ (FuncState::Ineligible | FuncState::Compiled { .. }) => state,
                };
                self.funcs[pid] = state;
                state
            }
        };
        match state {
            FuncState::Compiled { ptr, .. } => Some(ptr),
            FuncState::Unknown | FuncState::Ineligible => None,
        }
    }

    /// Where a frame of the compiled proto `pid` that the interpreter runs at `ip` goes back into
    /// compiled code ([`resume_points`]).
    pub(super) fn resume_at(&self, pid: ProtoId, ip: usize) -> usize {
        self.shared.resume[pid].get().map_or(NO_RESUME, |t| t[ip])
    }

    /// Where an interpreted back-edge of `pid` to `target` goes on compiled. It heats a proto that is
    /// not compiled yet; `entry` then compiles it.
    pub(super) fn loop_resume(&self, pid: ProtoId, target: usize) -> usize {
        match self.funcs.get(pid) {
            Some(FuncState::Compiled { .. }) => self.resume_at(pid, target),
            Some(FuncState::Unknown) if self.shared.heat.add(pid) => target,
            // `None`: one of the interpreter's own trampolines.
            Some(FuncState::Unknown | FuncState::Ineligible) | None => NO_RESUME,
        }
    }

    /// The entry point and [`Effects`] of `pid` when this `Vm` already knows its compiled body. It
    /// neither heats nor compiles.
    pub(super) fn compiled(&self, pid: ProtoId) -> Option<(*const u8, Effects)> {
        match self.funcs[pid] {
            FuncState::Compiled { ptr, effects } => Some((ptr, effects)),
            FuncState::Unknown | FuncState::Ineligible => None,
        }
    }

    /// The [`Effects`] of the compiled body `entry` returned for `pid`.
    pub(super) fn effects(&self, pid: ProtoId) -> Effects {
        match self.funcs[pid] {
            FuncState::Compiled { effects, .. } => effects,
            FuncState::Unknown | FuncState::Ineligible => Effects::default(),
        }
    }

    /// The home module index of `pid` (the one dense `Program::proto_home` table): the module a
    /// `CallProto` frame's globals resolve against.
    pub(super) fn home(&self, pid: ProtoId) -> u32 {
        self.shared.program.proto_home[pid] as u32
    }

    fn compile(
        program: &Program,
        pid: ProtoId,
        cranelift: &mut Option<Box<Cranelift>>,
        call_base: usize,
    ) -> Result<(*const u8, Effects, Box<[usize]>), ()> {
        let proto = &program.protos[pid];
        let reachable = reachable_ips(proto).ok_or(())?;
        if reachable
            .iter()
            .any(|&ip| matches!(op_class(&proto.code[ip]), OpClass::Refused))
        {
            return Err(());
        }
        // From here the proto compiles: build the Cranelift module (now, not at construction, so
        // a run that only meets ineligible protos never pays for one).
        let Cranelift {
            module,
            helpers,
            layout,
        } = &mut **cranelift.get_or_insert_with(|| Box::new(Cranelift::build()));
        let effects = Effects {
            needs_frame: needs_frame(proto),
        };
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

        let resume;
        {
            // Its own, not one of the run: a compile that panics leaves it half filled, and the run goes on.
            let mut func_ctx = FunctionBuilderContext::new();
            let mut bcx = FunctionBuilder::new(&mut ctx.func, &mut func_ctx);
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

            let (starts, after_inlined) = block_starts(program, proto, &reachable);
            let mut entries = [&starts[..], &after_inlined[..]].concat();
            entries.sort_unstable();
            let facts = facts(proto, &reachable, &entries);
            let virtuals = virtual_objects(program, proto, &reachable, &starts);
            let mut open = entries.clone();
            open.retain(|&ip| virtuals.is_open(ip));
            resume = resume_points(proto, &open);

            // Every block carries the frame's slot base (`&mut stack[base]`) as a parameter, so a
            // run reloads it once per incoming edge instead of once per local access. A push helper
            // can reallocate `vm.stack`; the successor receives the re-derived pointer.
            let mut blocks_at = |ips: &[usize]| -> HashMap<usize, Block> {
                let block = |&ip: &usize| {
                    let block = bcx.create_block();
                    bcx.append_block_param(block, types::I64);
                    (ip, block)
                };
                ips.iter().map(block).collect()
            };
            let blocks = blocks_at(&starts);
            let rejoins = blocks_at(&after_inlined);

            // Task 6 — a reduction `YIELD` resumes a compiled loop at its header, so the
            // function takes a start selector: `0` is the normal prologue, `ip + 1` a backward-jump
            // target. At a loop header every live value is already in a slot or on the operand
            // stack (ABI §8.3), so no prologue check is needed. Only `Jump` can target backwards
            // (`reachable_ips` refuses a backward `JumpIfFalse`).
            //
            // Task 3 — a `CALL_YIELD` also parks a caller just past its `Call`, and it resumes
            // compiled at that block start when the callee returns. So the selector accepts
            // every block start in `starts`, not only backward-jump headers: at any block start
            // the operands are already on the operand stack (`sync` materialized them before
            // the call), so entering the block directly is valid.
            let prologue = bcx.create_block();
            let dispatch = bcx.create_block();
            let is_prologue = bcx.ins().icmp_imm_s(IntCC::Equal, start, 0);
            bcx.ins().brif(is_prologue, prologue, &[], dispatch, &[]);
            bcx.switch_to_block(dispatch);
            let slot_base_fn = declare(module, &mut bcx, helpers.slot_base);
            let dispatch_call = bcx.ins().call(slot_base_fn, &[vm, base]);
            let dispatch_base = bcx.inst_results(dispatch_call)[0];
            let dispatch_end = bcx.create_block();
            bcx.ins().jump(dispatch_end, &[]);
            let mut select = Switch::new();
            let unknown_start = bcx.create_block();
            let mut vars = HashMap::new();
            let unbox_float = declare(module, &mut bcx, helpers.unbox_float);
            let unbox_int = declare(module, &mut bcx, helpers.unbox_int);
            // The starts with the same facts share one test of them, or the tests are most of the code.
            let mut entered: Vec<(usize, Block)> = (blocks.iter().chain(&rejoins))
                .map(|(&ip, &b)| (ip, b))
                .filter(|&(ip, _)| virtuals.is_open(ip))
                .collect();
            entered.sort_unstable_by_key(|&(ip, _)| (facts.get(&ip), ip));
            for same in entered.chunk_by(|a, b| facts.get(&a.0) == facts.get(&b.0)) {
                let enter = bcx.create_block();
                for &(ip, _) in same {
                    select.set_entry((ip + 1) as u128, enter);
                }
                bcx.switch_to_block(enter);
                for &(slot, num) in facts.get(&same[0].0).into_iter().flatten() {
                    let unbox = match num {
                        Num::Int => unbox_int,
                        Num::Float => unbox_float,
                    };
                    test_entry_slot(
                        &mut bcx,
                        &mut vars,
                        (dispatch_base, slot),
                        num,
                        (vm, unbox),
                        unknown_start,
                    );
                }
                if let [(_, block)] = same {
                    bcx.ins().jump(*block, &[barg(dispatch_base)]);
                    continue;
                }
                let tested = bcx.create_block();
                bcx.ins().jump(tested, &[]);
                let mut select = Switch::new();
                for &(ip, block) in same {
                    let to = bcx.create_block();
                    select.set_entry((ip + 1) as u128, to);
                    bcx.switch_to_block(to);
                    bcx.ins().jump(block, &[barg(dispatch_base)]);
                }
                bcx.switch_to_block(tested);
                select.emit(&mut bcx, start, unknown_start);
            }
            bcx.switch_to_block(dispatch_end);
            select.emit(&mut bcx, start, unknown_start);
            bcx.switch_to_block(unknown_start);
            // Not a block start, or a local is not the number its fact says: hand the encoded ip back and
            // let the interpreter run it.
            let unknown = bcx.ins().iadd_imm_s(start, (BAIL_BASE - 1) as i64);
            bcx.ins().return_(&[unknown]);

            bcx.switch_to_block(prologue);
            // The frame's arrival count must be one the proto takes; a short entry fills its
            // defaults in `JumpIfProvided`.
            let takes = proto.arg_counts();
            let extra = bcx.ins().iadd_imm_s(argc, -(*takes.start() as i64));
            let defaults = (takes.end() - takes.start()) as i64;
            let arity_ok = bcx
                .ins()
                .icmp_imm_s(IntCC::UnsignedLessThanOrEqual, extra, defaults);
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
                layout,
                module,
                bcx: &mut bcx,
                helpers,
                program,
                vm,
                base,
                argc,
                floor,
                home,
                returns_interpreted: returns_interpreted(proto),
                bail,
                blocks,
                rejoins,
                slot_base: entry_base,
                vst: Vec::new(),
                entry_vst: Vec::new(),
                stack_pops: Vec::new(),
                terminated: false,
                call_next: call_base,
                inline: None,
                facts: &facts,
                vars,
                state: State::at(&facts, 0, proto.n_slots),
                plain: HashMap::new(),
                objects: Objects::new(&virtuals),
            };
            for &start_ip in &starts {
                let block = lower.blocks[&start_ip];
                lower.bcx.switch_to_block(block);
                lower.slot_base = lower.bcx.block_params(block)[0];
                lower.vst.clear();
                lower.terminated = false;
                lower.start_run(start_ip);
                let mut ip = start_ip;
                loop {
                    lower.begin_op();
                    lower.objects.ip = ip;
                    step(&proto.code[ip], &mut lower.state);
                    lower.lower_op(&proto.code[ip], ip, proto.lines[ip]);
                    lower.check_facts_after(&proto.code[ip], ip);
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
                    let next_block = lower.block(ip + 1);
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
        Ok((module.get_finalized_function(id), effects, resume))
    }
}

/// A *run* is a straight-line span lowered into one Cranelift block: operand values stay
/// in SSA between ops and touch `vm.stack` only at a safepoint or before a deopt. A run
/// starts at entry, at every jump target, and after any op that calls a helper or
/// returns; the ops between two starts never branch.
///
/// The second list holds the other ips where the frame can go back in: after an inlined call, after an
/// `m.get(k)` that is read at once, and after an `x.len()`.
fn block_starts(
    program: &Program,
    proto: &crate::base::op::Proto,
    reachable: &HashSet<usize>,
) -> (Vec<usize>, Vec<usize>) {
    let mut starts: HashSet<usize> = HashSet::new();
    starts.insert(0);
    // The op after an inlined call is in the middle of a run, but the frame can go back in there
    // when the interpreter made the call.
    let mut after_inlined = Vec::new();
    for &ip in reachable {
        let read_at_once = read_at_once(program, &proto.code[ip], proto.code.get(ip + 1)).is_some();
        let len = map::is_len(program, &proto.code[ip]);
        if read_at_once || len || is_inlined(program, &proto.code[ip]) {
            after_inlined.push(ip + 1);
        }
        if len || inline_callee(program, &proto.code[ip]).is_some() {
            continue;
        }
        proto.code[ip].jump_targets(|t| {
            starts.insert(t);
        });
        // Task 3 — a `CALL_YIELD` parks the deepest materialized frame AT its pending
        // call, and it resumes compiled there; the call must start a block so the start
        // selector can dispatch to it. The call's operands are synced on the stack by
        // then (the lowering syncs before every call), so block entry is valid.
        if matches!(
            &proto.code[ip],
            Op::Call(_) | Op::CallProto { .. } | Op::CallMethod { .. } | Op::CallHook { .. }
        ) {
            starts.insert(ip);
        }
        let ends = matches!(
            &proto.code[ip],
            Op::Jump(_)
                | Op::JumpIfFalse(_)
                | Op::JumpIfFalseKeep(_)
                | Op::JumpIfTrueKeep(_)
                | Op::JumpIfProvided(..)
                | Op::Return
                | Op::Call(_)
                | Op::CallProto { .. }
                | Op::CallPrint(_)
        ) || matches!(&proto.code[ip], Op::ConstInt(n) if !fits_inline(*n))
            || matches!(op_class(&proto.code[ip]), OpClass::Interpreted);
        if ends && reachable.contains(&(ip + 1)) {
            starts.insert(ip + 1);
        }
        // The interpreter makes some steps of a `for`, and the frame goes back in after them.
        let steps = matches!(&proto.code[ip], Op::IterInit | Op::IterNext { .. });
        if steps || !read_at_once && helper_method(program, &proto.code[ip]) {
            // A result that is dropped or stored at once stays out of `vm.stack`.
            let drop = matches!(proto.code.get(ip + 1), Some(Op::Pop))
                || steps && matches!(proto.code.get(ip + 1), Some(Op::SetLocal(_)));
            let next = ip + 1 + drop as usize;
            if reachable.contains(&next) {
                starts.insert(next);
            }
        }
    }
    let mut starts: Vec<usize> = starts.into_iter().collect();
    starts.sort_unstable();
    after_inlined.retain(|ip| starts.binary_search(ip).is_err());
    (starts, after_inlined)
}

/// Whether the int literal `n` needs no box. The interpreter pushes one that does.
fn fits_inline(n: i64) -> bool {
    (Value::INT_MIN_INLINE..=Value::INT_MAX_INLINE).contains(&n)
}

/// A block argument from a plain value (a bail code or a run's slot base).
fn barg(v: cranelift_codegen::ir::Value) -> cranelift_codegen::ir::BlockArg {
    cranelift_codegen::ir::BlockArg::Value(v)
}

/// Declare a helper's `FuncRef` in the function currently being built.
pub(super) fn declare(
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

/// Encode an inline i64 as its `Value` word, `(n << 1) | 1` (`src/vm/value.rs`), written so that it is
/// one `lea` on x86-64.
fn encode_int(
    bcx: &mut FunctionBuilder<'_>,
    n: cranelift_codegen::ir::Value,
) -> cranelift_codegen::ir::Value {
    let twice = bcx.ins().iadd(n, n);
    bcx.ins().iadd_imm_s(twice, 1)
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

/// Codegen state for one straight-line run. `vst` holds operands that live only in SSA: a `Value` word
/// (`I64`), or a number that has no word yet, a float (`F64`) or a bool (`I8`), which [`Lower::word`] encodes
/// when something needs the word. They are
/// pushed to `vm.stack` at a safepoint or before a deopt (ABI §8.3). `slot_base` is
/// `&mut vm.stack[base]` and is reloaded whenever a push helper may have moved the buffer.
struct Lower<'a, 'b> {
    layout: &'a ObjLayout,
    module: &'a mut JITModule,
    bcx: &'a mut FunctionBuilder<'b>,
    helpers: &'a Helpers,
    program: &'a Program,
    vm: cranelift_codegen::ir::Value,
    base: cranelift_codegen::ir::Value,
    /// The arguments this entry arrived with; fewer than the arity when the callee fills defaults.
    argc: cranelift_codegen::ir::Value,
    floor: cranelift_codegen::ir::Value,
    home: cranelift_codegen::ir::Value,
    returns_interpreted: bool,
    bail: Block,
    /// Each run's block, by its first op; an inlined body has its own.
    blocks: HashMap<usize, Block>,
    /// Where the frame goes back in after an inlined call that the interpreter made, by the op after it.
    rejoins: HashMap<usize, Block>,
    slot_base: cranelift_codegen::ir::Value,
    vst: Vec<cranelift_codegen::ir::Value>,
    entry_vst: Vec<cranelift_codegen::ir::Value>,
    stack_pops: Vec<cranelift_codegen::ir::Value>,
    terminated: bool,
    /// The next `Op::Call` site id this body embeds; starts at its proto's dense base.
    call_next: usize,
    /// Set while an inlined body is lowered: its slots are SSA, and a failed check leaves at the call.
    inline: Option<Inlined>,
    facts: &'a Facts,
    /// The plain number of a slot, beside the word in `vm.stack`, which every write still stores.
    vars: HashMap<(usize, Num), Variable>,
    /// The slots whose variable is set. While an op is lowered, what is known after it.
    state: State,
    /// The plain number of an operand word, for a word that needs no tag test.
    plain: HashMap<cranelift_codegen::ir::Value, Plain>,
    /// The objects that this function makes without the heap.
    objects: Objects<'a>,
}

impl Lower<'_, '_> {
    /// The block of the run at `ip`. Every place where the lowering leaves a run has one ([`block_starts`]).
    fn block(&self, ip: usize) -> Block {
        *(self.blocks.get(&ip)).unwrap_or_else(|| panic!("no compiled block starts at {ip}"))
    }

    /// Re-derive `&mut vm.stack[base]`. Valid only until the next push that can grow the buffer.
    fn derive_slot_base(&mut self) -> cranelift_codegen::ir::Value {
        let f = declare(self.module, self.bcx, self.helpers.slot_base);
        let call = self.bcx.ins().call(f, &[self.vm, self.base]);
        self.bcx.inst_results(call)[0]
    }

    /// Push one raw value word onto the operand stack.
    fn push_word(&mut self, operand: cranelift_codegen::ir::Value) {
        let word = self.word(operand);
        let f = declare(self.module, self.bcx, self.helpers.push_bits);
        self.bcx.ins().call(f, &[self.vm, word]);
    }

    /// Materialise every pending SSA operand into `vm.stack`, then reload the slot base (a push may
    /// reallocate the buffer). An inlined body copies its operands
    /// to its variables, for the runs a jump goes to; this run keeps them.
    fn sync(&mut self) {
        if self.vst.is_empty() {
            return;
        }
        if let Some(inline) = &self.inline {
            let vars: Vec<Variable> = (0..self.vst.len()).map(|d| inline.operand(d)).collect();
            for (depth, var) in vars.into_iter().enumerate() {
                let word = self.word(self.vst[depth]);
                self.vst[depth] = word;
                self.bcx.def_var(var, word);
            }
            return;
        }
        for word in std::mem::take(&mut self.vst) {
            self.push_word(word);
        }
        self.slot_base = self.derive_slot_base();
    }

    /// [`Lower::sync`] for an op with a way out of this run in its middle: a deopt after it has no operand
    /// left to restore. An inlined body restores its call's.
    fn sync_run(&mut self) {
        self.sync();
        if self.inline.is_none() {
            self.entry_vst.clear();
        }
    }

    fn begin_op(&mut self) {
        self.entry_vst.clone_from(&self.vst);
        self.stack_pops.clear();
    }

    /// The word of the top operand.
    fn pop(&mut self) -> cranelift_codegen::ir::Value {
        let operand = self.pop_operand();
        self.word(operand)
    }

    /// The top operand, popped from SSA or (cold) from `vm.stack`.
    fn pop_operand(&mut self) -> cranelift_codegen::ir::Value {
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
    /// (bottom to top), then the values that were still in SSA. An inlined body does it once, for its
    /// call ([`Lower::leave_at_call`]).
    fn restore_entry(&mut self) {
        if self.inline.is_some() {
            return;
        }
        for word in self.stack_pops.clone().iter().rev() {
            self.push_word(*word);
        }
        for operand in self.entry_vst.clone() {
            let object = self.objects.of(operand);
            let word = object.map_or(operand, |site| self.build(site));
            self.push_word(word);
        }
    }

    fn bail_now(&mut self, ip: usize) {
        if let Some(inline) = &self.inline {
            self.bcx.ins().jump(inline.fail(), &[]);
            return;
        }
        self.build_slots();
        let code = (BAIL_BASE | ip as u64) as i64;
        let code = self.bcx.ins().iconst(types::I64, code);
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
        if let Some(inline) = &self.inline {
            return self.bcx.use_var(inline.slot(slot));
        }
        self.bcx.ins().load(
            types::I64,
            MemFlagsData::trusted(),
            self.slot_base,
            (slot as i32) * 8,
        )
    }

    /// Store `word` in a slot. `plain` is its number, when that is known.
    fn store_slot(
        &mut self,
        slot: usize,
        word: cranelift_codegen::ir::Value,
        plain: Option<Plain>,
    ) {
        if let Some(inline) = &self.inline {
            self.bcx.def_var(inline.slot(slot), word);
            return;
        }
        self.bcx.ins().store(
            MemFlagsData::trusted(),
            word,
            self.slot_base,
            (slot as i32) * 8,
        );
        self.learn(slot, plain)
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

    /// `(is false, is not a bool)` for a `Value` word.
    fn bool_tests(
        &mut self,
        word: cranelift_codegen::ir::Value,
    ) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
        let f = Value::bool(false).to_bits() as i64;
        let t = Value::bool(true).to_bits() as i64;
        let is_false = self.bcx.ins().icmp_imm_s(IntCC::Equal, word, f);
        let is_true = self.bcx.ins().icmp_imm_s(IntCC::Equal, word, t);
        let ok = self.bcx.ins().bor(is_false, is_true);
        // `bnot` would leave `0xFE` for "true" and still read as a failing flag.
        let not_bool = self.bcx.ins().icmp_imm_s(IntCC::Equal, ok, 0);
        (is_false, not_bool)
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
    fn lower_op(&mut self, op: &Op, ip: usize, span: crate::lexer::Span) {
        use crate::base::op::BinKind;

        match op {
            Op::ConstInt(n) => {
                if fits_inline(*n) {
                    let plain = self.bcx.ins().iconst(types::I64, *n);
                    let word = self
                        .bcx
                        .ins()
                        .iconst(types::I64, Value::int(*n).to_bits() as i64);
                    self.plain.insert(word, Plain::Int(plain));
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
                if self.lower_virtual_struct(*argc) {
                    return;
                }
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
            Op::NewEnum {
                variant,
                variant_id,
                argc,
                origin,
            } => self.lower_new_enum((variant, *variant_id), *argc, *origin, ip, span),
            Op::NewTuple(n) => self.lower_new_tuple(*n),
            Op::Try => self.lower_try(ip),
            Op::EnsureEnum(slot) => self.lower_ensure_enum(*slot, ip),
            Op::MatchArm { .. } => self.lower_match_arm(op, ip),
            Op::NewList(n) => {
                // The items are on `vm.stack`; the helper builds the list and pushes it back. On
                // failure it leaves the entry stack, so `sync` has already rooted everything.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.new_list);
                let n = self.bcx.ins().iconst(types::I64, *n as i64);
                let call = self.bcx.ins().call(f, &[self.vm, n]);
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
            Op::NewMap(n) => {
                // The literal's operands are on `vm.stack`; the helper runs the interpreter's one
                // `new_map` core and pushes the map. Only plain keys are admitted (a
                // struct/enum key's `hash`/`eq` is user code, so it deopts before any hook runs).
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.new_map);
                let n = self.bcx.ins().iconst(types::I64, *n as i64);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let call = self.bcx.ins().call(f, &[self.vm, n, line, col, file]);
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
            }
            Op::IterInit => {
                // The operand is on `vm.stack`, so it stays rooted across the helper's collection; the
                // helper replaces it with the iterator.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.iter_init);
                let call = self.bcx.ins().call(f, &[self.vm]);
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
            }
            Op::IterNext { slot, exit, .. } => self.lower_iter_next(*slot, *exit, ip),
            Op::GetIndex => self.lower_get_index(ip, span),
            Op::Contains => self.lower_contains(ip, span),
            Op::SetIndex => {
                self.lower_set_index(ip, span);
            }
            Op::ConstStr(s) => {
                // The literal's address keys the interpreter's interning table, so a compiled push
                // reuses the same handle the interpreter would.
                let f = declare(self.module, self.bcx, self.helpers.const_str);
                let key = std::ptr::from_ref(s) as usize as i64;
                let key = self.bcx.ins().iconst(types::I64, key);
                let call = self.bcx.ins().call(f, &[self.vm, key]);
                self.vst.push(self.bcx.inst_results(call)[0]);
            }
            Op::ToStr => {
                // Renders the stack top in place. `sync` roots it and any operand below it; a value
                // needing a `str` hook deopts before anything runs.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.to_str);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let call = self.bcx.ins().call(f, &[self.vm, line, col, file]);
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
            }
            Op::BuildStr(n) => {
                // One buffer over hook-free parts; the parts stay rooted on `vm.stack` across the
                // helper's poll. A part that needs the walk deopts before the helper touches the
                // stack.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.build_str);
                let n = self.bcx.ins().iconst(types::I64, *n as i64);
                let call = self.bcx.ins().call(f, &[self.vm, n]);
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
            }
            Op::GetField { name, ic } => self.lower_get_field(name, *ic, ip),
            Op::SetField { name, ic } => {
                self.lower_set_field(name, *ic, ip);
            }
            Op::GetLocal(slot) => {
                if let Some(site) = self.object_in(*slot) {
                    return self.push_object(site);
                }
                let word = self.get_local(*slot);
                self.vst.push(word);
            }
            Op::SetLocal(slot) => {
                let operand = self.pop_operand();
                if self.objects.of(operand).is_some() {
                    // `virtual_objects` knows which slots hold it. In a test, a read of the old word shows.
                    #[cfg(test)]
                    {
                        let poison = Value::uninit(0).to_bits() as i64;
                        let poison = self.bcx.ins().iconst(types::I64, poison);
                        self.store(
                            poison,
                            (self.slot_base, (*slot * size_of::<Value>()) as i32),
                        );
                    }
                    return;
                }
                let plain = self.plain_of(operand);
                let word = self.word(operand);
                self.store_slot(*slot, word, plain);
            }
            Op::IncLocal { slot, delta } => {
                let cur = self.get_local(*slot);
                if let Some(Plain::Float(x)) = self.plain_of(cur) {
                    let d = self.bcx.ins().f64const(*delta as f64);
                    let value = self.bcx.ins().fadd(x, d);
                    let word = self.word(value);
                    self.store_slot(*slot, word, Some(Plain::Float(value)));
                    return;
                }
                let (x, not_int) = self.int_operand(cur);
                let d = self.bcx.ins().iconst(types::I64, *delta);
                let (value, overflow) = int_bin(self.bcx, x, d, BinKind::Add);
                let bad = self.either(not_int, overflow);
                self.guard(bad, ip);
                let word = encode_int(self.bcx, value);
                self.store_slot(*slot, word, Some(Plain::Int(value)));
            }
            Op::BinLocalConst { slot, val, kind } => {
                let cur = self.get_local(*slot);
                if let Some(Plain::Float(_)) = self.plain_of(cur) {
                    let r = self.bcx.ins().iconst(types::I64, *val);
                    self.push_int(r);
                    let r = self.pop_operand();
                    return self.lower_bin_words(cur, r, *kind, ip);
                }
                let (x, not_int) = self.int_operand(cur);
                let r = self.bcx.ins().iconst(types::I64, *val);
                self.lower_bin(x, r, not_int, *kind, ip);
            }
            Op::BinLocalLocal { a, b, kind } => {
                let la = self.get_local(*a);
                let lb = self.get_local(*b);
                self.lower_bin_words(la, lb, *kind, ip);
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
                let r = self.pop_operand();
                let l = self.pop_operand();
                self.lower_bin_words(l, r, kind, ip);
            }
            Op::Eq => self.lower_eq(false, ip),
            Op::NotEq => self.lower_eq(true, ip),
            Op::AsInt => {
                // Keeps its operand. A boxed int is an int too; the interpreter answers for it.
                let word = self.pop();
                let (n, not_int) = self.int_operand(word);
                if let Some(not_int) = not_int {
                    self.guard(not_int, ip);
                    // The word of an inlined body's local can be used on a path with no such test.
                    if self.inline.is_none() {
                        self.plain.insert(word, Plain::Int(n));
                    }
                }
                self.vst.push(word);
            }
            Op::Not => {
                let operand = self.pop_operand();
                let is_false = self.is_false(operand, ip);
                self.vst.push(is_false);
            }
            Op::Neg => self.lower_neg(ip),
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shr => {
                let r = self.pop();
                let l = self.pop();
                let (rv, br) = self.int_operand(r);
                let (lv, bl) = self.int_operand(l);
                // Two inline ints give an inline int, but a known int can be wider.
                let can_be_wide = bl.is_none() || br.is_none();
                let mut bad = self.any(bl, br);
                let value = if matches!(op, Op::BitAnd) {
                    self.bcx.ins().band(lv, rv)
                } else if matches!(op, Op::BitOr) {
                    self.bcx.ins().bor(lv, rv)
                } else if matches!(op, Op::BitXor) {
                    self.bcx.ins().bxor(lv, rv)
                } else {
                    // A count outside 0..=63 faults; unsigned, a negative one is above 63.
                    let range = self
                        .bcx
                        .ins()
                        .icmp_imm_s(IntCC::UnsignedGreaterThan, rv, 63);
                    bad = Some(self.either(bad, range));
                    self.bcx.ins().sshr(lv, rv)
                };
                if can_be_wide {
                    let (_, wide) = encode_int_checked(self.bcx, value);
                    bad = Some(self.either(bad, wide));
                }
                if let Some(bad) = bad {
                    self.guard(bad, ip);
                }
                self.push_int(value);
            }
            Op::Dup => {
                let operand = self.pop_operand();
                self.vst.extend([operand, operand]);
            }
            Op::Dup2 => {
                let b = self.pop_operand();
                let a = self.pop_operand();
                self.vst.extend([a, b, a, b]);
            }
            Op::AsBool => self.lower_as_bool(ip),
            Op::Jump(t) => {
                let target = self.block(*t);
                self.sync();
                if *t <= ip {
                    back_edge_poll(self.module, self.bcx, self.helpers, self.vm, span, *t, ip);
                }
                self.bcx.ins().jump(target, &[barg(self.slot_base)]);
                self.terminated = true;
            }
            Op::JumpIfFalse(t) => {
                let target = self.block(*t);
                let fallthrough = self.block(ip + 1);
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
                    let operand = self.pop_operand();
                    let is_false = self.is_false(operand, ip);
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
            Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) => {
                let (target, next) = (self.block(*t), self.block(ip + 1));
                let word = self.pop();
                self.vst.push(word);
                self.sync();
                // The interpreter does not check for a bool here: any other value falls through.
                let jumps = Value::bool(matches!(op, Op::JumpIfTrueKeep(_))).to_bits() as i64;
                let taken = self.bcx.ins().icmp_imm_s(IntCC::Equal, word, jumps);
                let base = [barg(self.slot_base)];
                self.bcx.ins().brif(taken, target, &base, next, &base);
                self.terminated = true;
            }
            Op::JumpIfProvided(slot, t) => {
                let (target, next) = (self.block(*t), self.block(ip + 1));
                self.sync();
                let provided = self.bcx.ins().icmp_imm_s(
                    IntCC::UnsignedGreaterThan,
                    self.argc,
                    i64::from(*slot),
                );
                let base = [barg(self.slot_base)];
                self.bcx.ins().brif(provided, target, &base, next, &base);
                self.terminated = true;
            }
            Op::DefineGlobalSlot(slot) | Op::SetGlobalSlot(slot) => {
                let word = self.pop();
                let f = declare(self.module, self.bcx, self.helpers.set_global);
                let slot = self.bcx.ins().iconst(types::I64, *slot as i64);
                self.bcx.ins().call(f, &[self.vm, self.home, slot, word]);
            }
            Op::GetCaptured(slot) => {
                let slot = self.bcx.ins().iconst(types::I64, *slot as i64);
                self.lower_out_helper(self.helpers.get_captured, &[slot], ip);
            }
            Op::ConstFloat(x) => {
                let plain = self.bcx.ins().f64const(*x);
                // One that needs a box has no word until something stores it.
                let operand = Value::float_inline(*x).map_or(plain, |v| {
                    let word = self.bcx.ins().iconst(types::I64, v.to_bits() as i64);
                    self.plain.insert(word, Plain::Float(plain));
                    word
                });
                self.vst.push(operand);
            }
            Op::GetGlobalSlot(slot) => self.lower_get_global(*slot as usize, ip),
            Op::Call(argc) => {
                // The callee and its arguments must be on `vm.stack` for the helper to see. The
                // site id keys the per-run resolved-callee cache; `ip` and the span name this
                // call site for a budget yield (the frame parks here / materializes its callee).
                self.sync();
                let site = self.bcx.ins().iconst(types::I64, self.call_next as i64);
                self.call_next += 1;
                let f = declare(self.module, self.bcx, self.helpers.call);
                let argc = self.bcx.ins().iconst(types::I64, *argc as i64);
                let ip_w = self.bcx.ins().iconst(types::I64, ip as i64);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let call = self
                    .bcx
                    .ins()
                    .call(f, &[self.vm, argc, self.floor, site, ip_w, line, col, file]);
                let status = self.bcx.inst_results(call)[0];
                let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, OK as i64);
                let halt = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, HALT as i64);
                let cyield = self
                    .bcx
                    .ins()
                    .icmp_imm_s(IntCC::Equal, status, CALL_YIELD as i64);
                let out_if = self.bcx.ins().bor(halt, cyield);
                let next = self.block(ip + 1);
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
                    .brif(out_if, out, &[], self.bail, &[barg(code)]);
                self.bcx.switch_to_block(out);
                self.bcx.ins().return_(&[status]);
                self.bcx.switch_to_block(cont);
                // The call may have reallocated `vm.stack` (nil-fill, result).
                self.slot_base = self.derive_slot_base();
                self.bcx.ins().jump(next, &[barg(self.slot_base)]);
                self.terminated = true;
            }
            Op::CallProto { proto, argc } => {
                if let Some(body) = inline_callee(self.program, op) {
                    return self.lower_call_inline(&body, *argc, ip, span);
                }
                // A statically resolved callee: the proto id rides in the op, so there is no
                // callee word to resolve and no per-site cache (a function name is immutable).
                // `[args…]` is materialised on `vm.stack`; `ip` names this site for a budget
                // yield, exactly like `Op::Call`'s.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.call_proto);
                let proto = self.bcx.ins().iconst(types::I64, *proto as i64);
                let argc = self.bcx.ins().iconst(types::I64, *argc as i64);
                let ip_w = self.bcx.ins().iconst(types::I64, ip as i64);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let call = self.bcx.ins().call(
                    f,
                    &[self.vm, proto, argc, self.floor, ip_w, line, col, file],
                );
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
                let next = self.block(ip + 1);
                self.bcx.ins().jump(next, &[barg(self.slot_base)]);
                self.terminated = true;
            }
            Op::CallPrint(argc) => {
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
                let next = self.block(ip + 1);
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
            Op::CallMethod { method, argc, ic } => {
                self.lower_method(*method, *argc, None, *ic, ip, span);
            }
            Op::CallHook {
                hook,
                method,
                argc,
                ic,
            } => {
                self.lower_method(*method, *argc, Some(*hook), *ic, ip, span);
            }
            Op::Return if self.returns_interpreted => self.plain_bail(ip),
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
            // `OpClass::Interpreted`: a planned exit. (`Yield` never gets here: it refuses the proto.)
            Op::ConstBytes(_)
            | Op::Assert { .. }
            | Op::LoadBuiltin(_)
            | Op::Shl
            | Op::PushHandler(_)
            | Op::PopHandler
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
            | Op::JsonDecode(_)
            | Op::Json(_)
            | Op::ErrorOrigin
            | Op::RangeCursor
            | Op::NewSet(_)
            | Op::NewCell
            | Op::CellLoad
            | Op::CellStore
            | Op::MakeFunc(_)
            | Op::MakeFuncIn(_)
            | Op::MakeMethodFunc { .. }
            | Op::MakeCffi(_)
            | Op::MakeClosure(..)
            | Op::SliceRange
            | Op::ToStrFmt(_)
            | Op::ChanRecvOrClosed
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
    }

    /// Lower one `CallMethod` (`hook: None`) or `CallHook`. The receiver and arguments are
    /// materialised on `vm.stack`, so the helper both roots them across its GC poll and leaves a
    /// deopt this op's entry stack unchanged. A user method's compiled body is admitted by
    /// `run_compiled`'s guards; a builtin only through the narrow `jit_native_method` seam.
    fn lower_method(
        &mut self,
        method: crate::base::method_table::MethodId,
        argc: usize,
        hook: Option<crate::base::hooks::Hook>,
        ic: u32,
        ip: usize,
        span: crate::lexer::Span,
    ) {
        if self.program.methods.name(method) == crate::base::hooks::Hook::Next.method() {
            // The interpreter makes the call: a generator or a channel cursor needs a frame of its own
            // for `next`. A struct's `next` does not, and pays for the bail too.
            self.plain_bail(ip);
            return;
        }
        // Inline a small pure body behind the site's per-implementor pid compare when the method
        // has at most four distinct eligible bodies and this is a plain `CallMethod`.
        if hook.is_none()
            && let Some(bodies) = inline_implementors(self.program, method, argc)
        {
            return self.lower_method_inline(method, argc, ic, ip, span, &bodies);
        }
        if hook.is_none() && self.lower_lookup_method(method, argc, ic, ip, span) {
            return;
        }
        self.sync();
        let word = self.call_method(method, argc, hook, ic, ip, span);
        self.vst.push(word);
    }

    /// Call `host_method`, with the receiver and the arguments on `vm.stack`; gives the result.
    fn call_method(
        &mut self,
        method: crate::base::method_table::MethodId,
        argc: usize,
        hook: Option<crate::base::hooks::Hook>,
        ic: u32,
        ip: usize,
        span: crate::lexer::Span,
    ) -> cranelift_codegen::ir::Value {
        let f = declare(self.module, self.bcx, self.helpers.method);
        let method = self.bcx.ins().iconst(types::I64, method.0 as i64);
        let argc = self.bcx.ins().iconst(types::I64, argc as i64);
        let site = self.bcx.ins().iconst(types::I64, ic as i64);
        let hook = self
            .bcx
            .ins()
            .iconst(types::I64, hook.map_or(0, |h| h.bit()) as i64);
        let line = self.bcx.ins().iconst(types::I64, span.line as i64);
        let col = self.bcx.ins().iconst(types::I64, span.col as i64);
        let file = self.bcx.ins().iconst(types::I64, span.file as i64);
        // `ip` names this call site for a budget yield, like `Op::Call`'s.
        let ip_w = self.bcx.ins().iconst(types::I64, ip as i64);
        let out = self.out_slot();
        let call = self.bcx.ins().call(
            f,
            &[
                self.vm, method, argc, site, hook, line, col, file, ip_w, out,
            ],
        );
        let status = self.bcx.inst_results(call)[0];
        self.finish_synced_status(status, ip);
        self.bcx
            .ins()
            .load(types::I64, MemFlagsData::trusted(), out, 0)
    }

    /// Lower one binary op over two decoded ints. Ordering pushes a plain bool; `Add`/`Sub`/`Mul`
    /// push the checked result; `Div`/`Mod` guard a zero divisor *before* the trapping machine
    /// instruction. A failure, or `bad0` ("an operand is not an inline int") when the caller has not
    /// tested it, deopts at this op with the entry stack restored.
    fn lower_bin(
        &mut self,
        l: cranelift_codegen::ir::Value,
        r: cranelift_codegen::ir::Value,
        bad0: Option<cranelift_codegen::ir::Value>,
        kind: crate::base::op::BinKind,
        ip: usize,
    ) {
        use crate::base::op::BinKind;
        if let Some(cc) = ordered_cc(kind) {
            let cmp = self.bcx.ins().icmp(cc, l, r);
            if let Some(bad) = bad0 {
                self.guard(bad, ip);
            }
            self.vst.push(cmp);
            return;
        }
        match kind {
            BinKind::Div | BinKind::Mod => {
                // A zero divisor and `i64::MIN / -1` trap the machine instruction (`srem` gives 0 for
                // `i64::MIN % -1`). The guard must branch, not `select`: the latter still evaluates the
                // `sdiv`. The quotient can still leave the inline range, so the result is re-tested.
                let zero = self.bcx.ins().icmp_imm_s(IntCC::Equal, r, 0);
                let mut bad = self.either(bad0, zero);
                if matches!(kind, BinKind::Div) {
                    let least = self.bcx.ins().iconst(types::I64, i64::MIN);
                    let least = self.bcx.ins().icmp(IntCC::Equal, l, least);
                    bad = self.bcx.ins().bor(bad, least);
                }
                self.guard(bad, ip);
                let value = if matches!(kind, BinKind::Div) {
                    self.bcx.ins().sdiv(l, r)
                } else {
                    self.bcx.ins().srem(l, r)
                };
                let (_, range_bad) = encode_int_checked(self.bcx, value);
                self.guard(range_bad, ip);
                self.push_int(value);
            }
            BinKind::Add | BinKind::Sub | BinKind::Mul => {
                let (value, overflow) = int_bin(self.bcx, l, r, kind);
                let bad = bad0.map_or(overflow, |bad| self.bcx.ins().bor(bad, overflow));
                self.guard(bad, ip);
                self.push_int(value);
            }
            BinKind::Lt | BinKind::LtEq | BinKind::Gt | BinKind::GtEq => {
                unreachable!("ordered compares return above")
            }
        }
    }

    /// [`Lower::call_out`], with the word pushed.
    fn lower_out_helper(
        &mut self,
        helper: FuncId,
        args: &[cranelift_codegen::ir::Value],
        ip: usize,
    ) {
        let word = self.call_out(helper, args, ip);
        self.vst.push(word);
    }

    /// Call `(vm, args…, out) -> status` for the `Value` word it writes. The helper never touches
    /// `vm.stack`; a non-`OK` status deopts at `ip`.
    fn call_out(
        &mut self,
        helper: FuncId,
        args: &[cranelift_codegen::ir::Value],
        ip: usize,
    ) -> cranelift_codegen::ir::Value {
        let f = declare(self.module, self.bcx, helper);
        let out = self.out_slot();
        let mut all = vec![self.vm];
        all.extend_from_slice(args);
        all.push(out);
        let call = self.bcx.ins().call(f, &all);
        let status = self.bcx.inst_results(call)[0];
        let bad = self
            .bcx
            .ins()
            .icmp_imm_s(IntCC::NotEqual, status, OK as i64);
        self.guard(bad, ip);
        self.bcx
            .ins()
            .load(types::I64, MemFlagsData::trusted(), out, 0)
    }

    /// `==` (`negate`: `!=`). Two inline ints or two inline floats compare natively; any other pair asks
    /// `host_eq`, which answers when no `eq` hook can run and else deopts at `ip` before one does.
    fn lower_eq(&mut self, negate: bool, ip: usize) {
        let r = self.pop_operand();
        let l = self.pop_operand();
        let cc = if negate {
            IntCC::NotEqual
        } else {
            IntCC::Equal
        };
        if let (Some(l), Some(r)) = (self.plain_of(l), self.plain_of(r)) {
            if let (Plain::Int(l), Plain::Int(r)) = (l, r) {
                let cmp = self.bcx.ins().icmp(cc, l, r);
                self.vst.push(cmp);
                return;
            }
            if let (Plain::Float(l), Plain::Float(r)) = (l, r) {
                let cmp = self.eq_floats(l, r, negate);
                self.vst.push(cmp);
                return;
            }
        }
        let (r, l) = (self.word(r), self.word(l));
        let (rv, br) = self.int_operand(r);
        let (lv, bl) = self.int_operand(l);
        let ints = self.bcx.create_block();
        let other = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I8);
        match self.any(bl, br) {
            Some(not_ints) => self.bcx.ins().brif(not_ints, other, &[], ints, &[]),
            None => self.bcx.ins().jump(ints, &[]),
        };
        self.bcx.switch_to_block(ints);
        let cmp = self.bcx.ins().icmp(cc, lv, rv);
        self.bcx.ins().jump(join, &[barg(cmp)]);
        self.bcx.switch_to_block(other);
        let cmp = self.eq_floats_or_helper(l, r, negate, ip);
        self.bcx.ins().jump(join, &[barg(cmp)]);
        self.bcx.switch_to_block(join);
        self.vst.push(self.bcx.block_params(join)[0]);
    }

    /// Split a helper's status when the op's entry stack is already materialised on `vm.stack`:
    /// `OK` continues in a fresh block, `HALT` returns the captured fault to the interpreter's
    /// funnel, `CALL_YIELD` (the chain stopped in the method body) returns straight out like `HALT`, and
    /// any other status deopts at `ip` (the helper left the stack as it found it).
    fn finish_synced_status(&mut self, status: cranelift_codegen::ir::Value, ip: usize) {
        let ok = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, OK as i64);
        let halt = self.bcx.ins().icmp_imm_s(IntCC::Equal, status, HALT as i64);
        let cyield = self
            .bcx
            .ins()
            .icmp_imm_s(IntCC::Equal, status, CALL_YIELD as i64);
        let out_if = self.bcx.ins().bor(halt, cyield);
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
            .brif(out_if, out, &[], self.bail, &[barg(code)]);
        self.bcx.switch_to_block(out);
        self.bcx.ins().return_(&[status]);
        self.bcx.switch_to_block(cont);
        self.slot_base = self.derive_slot_base();
    }

    /// `AsBool` keeps its operand: test it in place, or ask the helper when it is already on the
    /// operand stack.
    fn lower_as_bool(&mut self, ip: usize) {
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
            let operand = *self.vst.last().expect("the stack is not empty");
            self.is_false(operand, ip);
        }
    }
}

/// Decode an inline-int `Value` word to i64, plus a "not an inline int" flag.
fn int_of(
    bcx: &mut FunctionBuilder<'_>,
    bits: cranelift_codegen::ir::Value,
) -> (cranelift_codegen::ir::Value, cranelift_codegen::ir::Value) {
    #[cfg(test)]
    TAG_TESTS.with(|n| n.set(n.get() + 1));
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

impl Vm {
    /// The interpreter dispatch loop's per-op collection check (`gc_stress || should_collect()`),
    /// for a compiled call or return safepoint. `gc_poll` (the stop handshake) is the caller's.
    /// `--max-heap`'s over-cap check waits for [`Vm::jit_over_cap`] (ABI §8.3 item 8).
    pub(super) fn jit_gc_check(&mut self) {
        if self.gc_stress || self.heap.should_collect() {
            self.gc_collect();
            self.jit_collected = true;
        }
    }

    /// The `--max-heap` abort, when a collection in compiled code since the last check found the live
    /// heap over the cap. A helper cannot unwind, so the next back-edge or exit asks here.
    pub(super) fn jit_over_cap(&mut self, span: Span) -> Option<RuntimeError> {
        mem::take(&mut self.jit_collected)
            .then(|| self.over_cap_abort(span))
            .flatten()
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
            let shared = Arc::clone(self.jit_shared.get_or_insert_with(|| {
                Arc::new(SharedJit::new(Arc::clone(&self.program), hot_from_env()))
            }));
            self.jit = Some(Jit::new(shared));
        }
        let Some(ptr) = self.jit.as_mut().and_then(|j| j.entry(pid)) else {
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
        self.jit_run = self.jit_run_state();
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
            // A `CALL_YIELD`-materialized frame returns to a caller parked past ITS call;
            // mark that caller for compiled re-entry at its block start so the chain unwinds
            // compiled. Ordinary frames never mark: only a yield-parked frame's caller was
            // itself parked mid-chain and needs compiled re-entry to unwind it; an ordinary
            // caller just continues in the interpreter (marking it would re-enter it compiled
            // after every nested return, for no yield to resume). A loop-`YIELD` resume also
            // has `entry_ip > 0`, so the flag, not the ip, decides
            // (`poly_method_compiles_with_zero_bails` pins the zero-deopt flow). The result is already on
            // the operand stack (`return_finish` placed it); a caller ip that is no block
            // start deopts straight back. The marker is an exact `(frame, ip)` match, inert
            // if stale.
            let parked = self.frames[fi].yield_parked;
            let r = self.return_finish(None);
            if r.is_ok()
                && parked
                && let Some(caller) = self.frames.last()
            {
                let ci = self.frames.len() - 1;
                let cip = caller.ip;
                self.frames[ci].jit_resume = cip;
            }
            match r.err().or_else(|| self.jit_over_cap(Span::default())) {
                None => Ok(true),
                Some(e) => self.on_step_fault(base_level, e).map(|()| true),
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
            self.frames[fi].jit_resume = ip;
            Ok(true)
        } else if status == CALL_YIELD {
            self.jit_push_yielded();
            // `jit_resume_ip` is this frame's call ip (the last stash on the way out). With nothing
            // materialized the call is still pending: go back in at the call's block, which runs it
            // through `host_call` with the callee slot and args already on the operand stack.
            // Otherwise the call is complete into the chain, so this frame, which often holds the hot
            // loop, goes back in after it. After a spent budget the dispatcher's reduction check
            // yields the fiber first, and the next slice goes on here.
            let top = self.frames.len() - 1;
            let call_ip = self.jit_resume_ip;
            (self.frames[fi].ip, self.frames[fi].jit_resume) = if top == fi {
                (call_ip, call_ip)
            } else {
                (call_ip + 1, self.jit_resume_after(pid, call_ip))
            };
            match self.jit_over_cap(Span::default()) {
                None => Ok(true),
                Some(e) => self.on_step_fault(base_level, e).map(|()| true),
            }
        } else {
            // A deopt or a planned exit: the compiled code already put the operand stack back at this op's entry,
            // so the interpreter runs exactly this instruction. Slots keep their values.
            let ip = if status >= BAIL_BASE {
                (status - BAIL_BASE) as usize
            } else {
                entry_ip
            };
            self.frames[fi].ip = ip;
            #[cfg(test)]
            if let Some(shared) = &self.jit_shared {
                shared.heat.exits.fetch_add(1, Ordering::Relaxed);
            }
            // The module body is not counted: it runs once, and its call of a printing function exits
            // by design.
            if !self.frames[fi].is_toplevel {
                self.jit_count_bail(pid, ip);
            }
            self.frames[fi].jit_resume = self.jit_resume_after(pid, ip);
            match self.jit_over_cap(Span::default()) {
                None => Ok(false),
                Some(e) => self.on_step_fault(base_level, e).map(|()| true),
            }
        }
    }

    /// Push the frames of a stopped chain ([`CALL_YIELD`]) in call order, the deepest on top. Every
    /// frame but the deepest completed its pending call into the chain below it, so it parks just past
    /// that `Call` (`ip + 1`). The deepest carries its own `ip` and resume point (`run_compiled`).
    pub(super) fn jit_push_yielded(&mut self) {
        while let Some(mut f) = self.jit_yield_frames.pop() {
            if !self.jit_yield_frames.is_empty() {
                f.ip += 1;
            }
            self.cur_base = f.base;
            self.frames.push(f);
        }
    }

    /// Count a deopt of `pid` at `ip`. A planned exit is not one.
    pub(super) fn jit_count_bail(&self, pid: ProtoId, ip: usize) {
        let op = &self.program.protos[pid].code[ip];
        if matches!(op_class(op), OpClass::Interpreted) || matches!(op, Op::Return) {
            return;
        }
        #[cfg(test)]
        if let Some(shared) = &self.jit_shared {
            shared.heat.bails[pid].fetch_add(1, Ordering::Relaxed);
        }
        self.jit_bails.fetch_add(1, Ordering::Relaxed);
    }

    /// Where a frame that left compiled code at `ip` goes back in: the next compiled block after that
    /// op, if it runs to its end.
    pub(super) fn jit_resume_after(&self, pid: ProtoId, ip: usize) -> usize {
        self.jit
            .as_ref()
            .map_or(NO_RESUME, |jit| jit.resume_at(pid, ip + 1))
    }
}

#[path = "jit_float.rs"]
mod float;
#[path = "jit_plain.rs"]
mod plain;
use plain::{Plain, test_entry_slot};

// How many tag tests the lowering emitted on this thread, without those of the entry stubs.
#[cfg(test)]
thread_local!(static TAG_TESTS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) });

#[cfg(test)]
#[path = "jit_tests.rs"]
mod tests;
