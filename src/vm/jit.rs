//! VM: the optional Cranelift JIT (feature `jit`) — DEC-301 Task 4 spike, Task 6 coverage, and
//! direct slot access (the second-gate plan's Task 1).
//!
//! `op_class` (`jit_ops.rs`) says which ops are lowered here. The struct, list and map ops are helper
//! arms that take their operand words directly and call the interpreter's own field/constructor/list
//! cores (see [`host_get_field`]); a failure deopts. A method call resolves the runtime receiver's
//! method-table entry in the `jit_native_method` seam and runs the same core the interpreter runs, so
//! any receiver outside that set deopts at the call. Arguments, locals and returns carry any `Value`
//! word; the arithmetic lowering tests the inline-int tag and deopts on anything else. It is the smallest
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
//! - the compiled function returns through [`Vm::return_finish`], so `RetAction` and the operand-stack
//!   truncation stay the interpreter's one implementation. A body with a `defer` or a `parallel` block
//!   returns in the interpreter, which runs them.
//!
//! **An op without a lowering is a planned exit** (ABI §4.6): the interpreter runs it, then the frame
//! goes back into compiled code. Only a proto with an out-of-range jump target or a backward conditional
//! jump, or a generator, is never compiled. A compiled function that meets a non-inline int, an
//! arithmetic overflow, a non-int comparison, a zero divisor, a callee that is not compiled
//! or that prints, writes a field or a global or needs its own frame, or an out-of-range result **deopts**: the operand stack is left
//! at that op's entry and [`Vm::try_run_jit`] resumes the interpreter at that same instruction,
//! with the locals the compiled code already wrote. A deopt never restarts the proto, so no side
//! effect replays; a side-effecting callee is refused before it runs, because the caller's deopt
//! would re-run the whole call. A reduction yield re-enters the compiled loop at its header. The
//! interpreter therefore stays the engine of record for every input the lowering does not cover.
//!
//! The `jit` feature is off by default in the `chezzi-vm` library and on in the `chezzi` CLI's
//! default build. With it on, hot protos compile and run; a test
//! that needs the interpreter clears `Vm::jit_enabled`. One Cranelift module and eligibility table
//! serves the whole run ([`SharedJit`]): the root `Vm` makes it, every worker clones the `Arc`, and
//! each `Vm` keeps a lock-free local copy of the entry table for its per-call lookup. Why each
//! helper exists and what it owns is in [`docs/design/jit-abi.md`] §10.

use super::jit_heat::{Heat, hot_from_env};
use super::jit_host::*;
use super::jit_ops::{
    OpClass, helper_method, inline_implementors, needs_frame, op_class, reachable_ips,
    resume_points, returns_interpreted,
};
use super::*;
use cranelift_codegen::ir::condcodes::IntCC;
use cranelift_codegen::ir::{
    AbiParam, Block, InstBuilder, MemFlagsData, StackSlotData, StackSlotKind, UserFuncName, types,
};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module, default_libcall_names};
use std::collections::{HashMap, HashSet};
use std::mem;
use std::sync::{Arc, OnceLock};

/// A compiled function closed successfully.
pub(super) const OK: u64 = 0;
/// A loop back-edge checkpoint captured a fault in `Vm::jit_halt`; the interpreter's fault funnel
/// (`Vm::on_step_fault`) must see it before any other step runs.
pub(super) const HALT: u64 = 1;
/// The reduction budget ran out at the outermost compiled back-edge; resume the interpreter at
/// `Vm::jit_resume_ip` so the dispatcher can yield this fiber at its safepoint.
const YIELD: u64 = 2;
/// The reduction budget ran out at a compiled call (`run_compiled`'s charge). Unlike a deopt the
/// nested compiled frames on the way out materialize themselves as interpreter frames parked at
/// their pending calls (`Vm::jit_resume_ip` carries each pending call's ip, rewritten per level),
/// so the fiber yields with the whole chain intact and resumes at the deepest pending call — no
/// completed subcall is replayed. A deopt for any other reason keeps the bail path.
pub(super) const CALL_YIELD: u64 = 3;
/// A deopt status carries the instruction to resume the interpreter at: `BAIL_BASE | ip`. At a
/// bail the operand stack is back at that op's entry state, so the interpreter runs exactly that
/// instruction — no restart, no replayed side effect. The compiled prologue bails at ip 0.
pub(super) const BAIL_BASE: u64 = 1 << 32;
/// `host_pop_bool`: the popped value is `false` (true is [`OK`]).
pub(super) const POPPED_FALSE: u64 = 1;
/// `host_pop_bool`: the popped value is not a bool (0/1 are the values).
pub(super) const POPPED_NOT_BOOL: u64 = 2;
/// Compiled calls that may nest on the host Rust stack. A compiled frame is a host frame; the
/// interpreter's call flattening (its heap `frames` `Vec`) is what lets a deep plain recursion run on
/// a 1 MiB stack, so past this depth a direct call deopts and the interpreter runs the callee on a
/// heap frame. The hot benchmarks nest well below it (`fib(30)` is depth 30).
pub(super) const JIT_MAX_NEST: u32 = 256;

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
    set_global: FuncId,
    get_captured: FuncId,
    const_float: FuncId,
    eq: FuncId,
    new_struct: FuncId,
    new_list: FuncId,
    new_map: FuncId,
    set_index: FuncId,
    method: FuncId,
    method_dispatch: FuncId,
    truncate: FuncId,
    iterable_to_cursor: FuncId,
    is_channel: FuncId,
    has_next_hook: FuncId,
    is_generator: FuncId,
    is_cursor: FuncId,
    list_clone: FuncId,
    arr_len: FuncId,
    get_index: FuncId,
    const_str: FuncId,
    to_str: FuncId,
    build_str: FuncId,
    get_field: FuncId,
    set_field: FuncId,
    call: FuncId,
    call_proto: FuncId,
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
pub(super) struct Effects {
    /// A reachable op writes a parameter slot (slot < arity). A direct call then copies its argument
    /// words to `Vm::jit_saved_args` so a deopt can hand the interpreter the original arguments.
    pub(super) writes_param: bool,
    /// A reachable op prints. Such a proto is never direct-called: a deopt would replay its output.
    pub(super) prints: bool,
    /// A reachable op may write reachable heap state. A lowered `CallMethod` sets it only when the
    /// site's method name is `push` (`len`/`join` allocate but write nothing reachable, and a fresh
    /// allocation replays harmlessly); a helper arm that writes (`SetField`, `SetIndex`) sets it
    /// directly. Such a proto is never direct-called: a deopt
    /// returns to the caller's `Call`, whose interpreter frame re-runs the call, so a write the
    /// callee already performed would happen twice. Nothing can restore a heap write (unlike a
    /// saved argument word), so the safe set of direct-callable protos is the side-effect-free one.
    pub(super) mutates_heap: bool,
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
}

/// Everything the cold path mutates, behind [`SharedJit::state`]. The table is sized lazily to the
/// program's proto count, so a run that never attempts a compiled proto allocates no table.
struct SharedState {
    cranelift: Option<Box<Cranelift>>,
    funcs: Vec<FuncState>,
}

/// The expensive half: the Cranelift module, its declared helpers and the builder scratch buffer.
struct Cranelift {
    module: JITModule,
    helpers: Helpers,
    func_ctx: FunctionBuilderContext,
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
            "chezzi_jit_const_float",
            host_const_float as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_eq", host_eq as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_new_struct",
            host_new_struct as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_new_list",
            host_new_list as *const () as *const u8,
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
            "chezzi_jit_iterable_to_cursor",
            host_iterable_to_cursor as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_is_channel",
            host_is_channel as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_has_next_hook",
            host_has_next_hook as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_is_generator",
            host_is_generator as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_is_cursor",
            host_is_cursor as *const () as *const u8,
        );
        builder.symbol(
            "chezzi_jit_list_clone",
            host_list_clone as *const () as *const u8,
        );
        builder.symbol("chezzi_jit_arr_len", host_arr_len as *const () as *const u8);
        builder.symbol(
            "chezzi_jit_get_index",
            host_get_index as *const () as *const u8,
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
            get_global: declare_helper(&mut module, "chezzi_jit_get_global", 3),
            set_global: declare_helper(&mut module, "chezzi_jit_set_global", 4),
            get_captured: declare_helper(&mut module, "chezzi_jit_get_captured", 3),
            const_float: declare_helper(&mut module, "chezzi_jit_const_float", 3),
            eq: declare_helper(&mut module, "chezzi_jit_eq", 5),
            new_struct: declare_helper(&mut module, "chezzi_jit_new_struct", 4),
            new_list: declare_helper(&mut module, "chezzi_jit_new_list", 2),
            new_map: declare_helper(&mut module, "chezzi_jit_new_map", 5),
            set_index: declare_helper(&mut module, "chezzi_jit_set_index", 4),
            method: declare_helper(&mut module, "chezzi_jit_method", 10),
            method_dispatch: declare_helper(&mut module, "chezzi_jit_method_dispatch", 10),
            truncate: declare_helper(&mut module, "chezzi_jit_truncate", 2),
            iterable_to_cursor: declare_helper(&mut module, "chezzi_jit_iterable_to_cursor", 3),
            is_channel: declare_helper(&mut module, "chezzi_jit_is_channel", 3),
            has_next_hook: declare_helper(&mut module, "chezzi_jit_has_next_hook", 3),
            is_generator: declare_helper(&mut module, "chezzi_jit_is_generator", 3),
            is_cursor: declare_helper(&mut module, "chezzi_jit_is_cursor", 3),
            list_clone: declare_helper(&mut module, "chezzi_jit_list_clone", 4),
            arr_len: declare_helper(&mut module, "chezzi_jit_arr_len", 3),
            get_index: declare_helper(&mut module, "chezzi_jit_get_index", 5),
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
            func_ctx: FunctionBuilderContext::new(),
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

    /// The side effects of the compiled body `entry` returned for `pid`.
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
            func_ctx,
        } = &mut **cranelift.get_or_insert_with(|| Box::new(Cranelift::build()));
        // Filled in by the lowering arms that own each fact (see `Effects`).
        let mut effects = Effects {
            needs_frame: needs_frame(program, proto),
            ..Effects::default()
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
                proto.code[ip].jump_targets(|t| {
                    starts.insert(t);
                });
                // Task 3 — a `CALL_YIELD` parks the deepest materialized frame AT its pending
                // call, and it resumes compiled there; the call must start a block so the start
                // selector can dispatch to it. The call's operands are synced on the stack by
                // then (the lowering syncs before every call), so block entry is valid.
                if matches!(
                    &proto.code[ip],
                    Op::Call(_)
                        | Op::CallProto { .. }
                        | Op::CallMethod { .. }
                        | Op::CallHook { .. }
                ) {
                    starts.insert(ip);
                }
                let ends = matches!(
                    &proto.code[ip],
                    Op::Jump(_)
                        | Op::JumpIfFalse(_)
                        | Op::JumpIfFalseKeep(_)
                        | Op::JumpIfTrueKeep(_)
                        | Op::Return
                        | Op::Call(_)
                        | Op::CallProto { .. }
                        | Op::CallPrint(_)
                        | Op::GetGlobalSlot(_)
                ) || matches!(op_class(&proto.code[ip]), OpClass::Interpreted);
                if ends && reachable.contains(&(ip + 1)) {
                    starts.insert(ip + 1);
                }
                if helper_method(program, &proto.code[ip]) {
                    // A result that is dropped at once stays out of `vm.stack`.
                    let drop = matches!(proto.code.get(ip + 1), Some(Op::Pop));
                    let next = ip + 1 + drop as usize;
                    if reachable.contains(&next) {
                        starts.insert(next);
                    }
                }
            }
            let mut starts: Vec<usize> = starts.into_iter().collect();
            starts.sort_unstable();
            resume = resume_points(proto, &starts);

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
            for &ip in &starts {
                let enter = bcx.create_block();
                select.set_entry((ip + 1) as u128, enter);
                bcx.switch_to_block(enter);
                bcx.ins().jump(blocks[&ip], &[barg(dispatch_base)]);
            }
            let unknown_start = bcx.create_block();
            bcx.switch_to_block(dispatch_end);
            select.emit(&mut bcx, start, unknown_start);
            bcx.switch_to_block(unknown_start);
            // Not a block start: hand the encoded ip back and let the interpreter run it.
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
                program,
                vm,
                base,
                floor,
                home,
                arity: proto.arity,
                returns_interpreted: returns_interpreted(proto),
                bail,
                blocks: &blocks,
                slot_base: entry_base,
                vst: Vec::new(),
                entry_vst: Vec::new(),
                stack_pops: Vec::new(),
                effects: &mut effects,
                terminated: false,
                call_next: call_base,
                inline_bail: None,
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
        Ok((module.get_finalized_function(id), effects, resume))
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

/// While lowering an inlined method body: the `CallMethod`/`CallHook` ip to resume the interpreter
/// at, and the operand-stack length (the receiver and its arguments) a deopt must truncate back to.
/// The inline body's operands do not sit below a fresh frame, so `restore_entry` cannot reconstruct
/// the call's entry stack; `host_truncate` trims every body operand in one step instead.
#[derive(Clone, Copy)]
struct InlineBail {
    ip: usize,
    len: cranelift_codegen::ir::Value,
}

/// Codegen state for one straight-line run. `vst` holds operands that live only in SSA; they are
/// pushed to `vm.stack` at a safepoint or before a deopt (ABI §8.3). `slot_base` is
/// `&mut vm.stack[base]` and is reloaded whenever a push helper may have moved the buffer.
struct Lower<'a, 'b> {
    module: &'a mut JITModule,
    bcx: &'a mut FunctionBuilder<'b>,
    helpers: &'a Helpers,
    program: &'a Program,
    vm: cranelift_codegen::ir::Value,
    base: cranelift_codegen::ir::Value,
    floor: cranelift_codegen::ir::Value,
    home: cranelift_codegen::ir::Value,
    arity: usize,
    returns_interpreted: bool,
    bail: Block,
    blocks: &'a HashMap<usize, Block>,
    slot_base: cranelift_codegen::ir::Value,
    vst: Vec<cranelift_codegen::ir::Value>,
    entry_vst: Vec<cranelift_codegen::ir::Value>,
    stack_pops: Vec<cranelift_codegen::ir::Value>,
    effects: &'a mut Effects,
    terminated: bool,
    /// The next `Op::Call` site id this body embeds; starts at its proto's dense base.
    call_next: usize,
    /// Set while lowering an inlined method body: every guard bails to the call ip after trimming
    /// the operand stack back to the receiver and arguments.
    inline_bail: Option<InlineBail>,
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
    /// (bottom to top), then the values that were still in SSA. An inlined method body has no
    /// per-op entry stack to rebuild: `bail_now` trims the whole body away instead.
    fn restore_entry(&mut self) {
        if self.inline_bail.is_some() {
            return;
        }
        for word in self.stack_pops.clone().iter().rev() {
            self.push_word(*word);
        }
        for word in self.entry_vst.clone() {
            self.push_word(word);
        }
    }

    fn bail_now(&mut self, ip: usize) {
        let code = match self.inline_bail {
            // An inlined body deopts to its call op: drop the body's operands (the trimmed length
            // leaves the receiver and arguments) and resume the interpreter at the call.
            Some(bail) => {
                let f = declare(self.module, self.bcx, self.helpers.truncate);
                self.bcx.ins().call(f, &[self.vm, bail.len]);
                (BAIL_BASE | bail.ip as u64) as i64
            }
            None => (BAIL_BASE | ip as u64) as i64,
        };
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
                // `new_map` core and pushes the map. Only flat scalar keys are admitted (a
                // struct/enum key's `hash`/`eq` is user code, so it deopts before any hook runs).
                // No `mutates_heap`: a literal allocates a fresh map and writes nothing reachable,
                // so a deopt never replays it and a pure map-building proto stays direct-callable.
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
            Op::IterableToCursor => {
                self.lower_word_helper(self.helpers.iterable_to_cursor, ip)?;
            }
            Op::IsChannel => {
                self.lower_word_helper(self.helpers.is_channel, ip)?;
            }
            Op::HasNextHook => {
                self.lower_word_helper(self.helpers.has_next_hook, ip)?;
            }
            Op::IsGenerator => {
                self.lower_word_helper(self.helpers.is_generator, ip)?;
            }
            Op::IsCursor => {
                self.lower_word_helper(self.helpers.is_cursor, ip)?;
            }
            Op::ArrLen => {
                self.lower_word_helper(self.helpers.arr_len, ip)?;
            }
            Op::ListClone => {
                // `ListClone` allocates, so its operand is materialised on `vm.stack` and stays
                // rooted across the helper's poll; the helper replaces the top with the snapshot.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.list_clone);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let call = self.bcx.ins().call(f, &[self.vm, line, col, file]);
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
            Op::GetIndex => {
                // A list/str/bytes/bytearray read or a flat-key map read. Every operand is
                // materialised first: a map read may poll and probe, and a struct receiver or key
                // deopts before any user hook runs (`host_get_index`). The helper runs the one
                // `Vm::get_index` core and restores the entry stack on a fault, so the deopt only
                // resumes the interpreter at this op with its identical error.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.get_index);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let out = self.out_slot();
                let call = self.bcx.ins().call(f, &[self.vm, line, col, file, out]);
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
                let word = self
                    .bcx
                    .ins()
                    .load(types::I64, MemFlagsData::trusted(), out, 0);
                self.vst.push(word);
            }
            Op::SetIndex => {
                // Stack-neutral: the helper consumes the receiver/key/value with the one
                // `Vm::set_index` core; on a fault it restores them and deopts so the interpreter
                // re-runs the identical store and raises its own error.
                self.effects.mutates_heap = true;
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.set_index);
                let line = self.bcx.ins().iconst(types::I64, span.line as i64);
                let col = self.bcx.ins().iconst(types::I64, span.col as i64);
                let file = self.bcx.ins().iconst(types::I64, span.file as i64);
                let call = self.bcx.ins().call(f, &[self.vm, line, col, file]);
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
            }
            Op::ConstStr(s) => {
                // The literal's address keys the interpreter's interning table, so a compiled push
                // reuses the same handle the interpreter would.
                self.sync();
                let f = declare(self.module, self.bcx, self.helpers.const_str);
                let key = std::ptr::from_ref(s) as usize as i64;
                let key = self.bcx.ins().iconst(types::I64, key);
                let call = self.bcx.ins().call(f, &[self.vm, key]);
                let status = self.bcx.inst_results(call)[0];
                self.finish_synced_status(status, ip);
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
            Op::Eq => self.lower_eq(false, ip),
            Op::NotEq => self.lower_eq(true, ip),
            Op::AsInt => {
                // Keeps its operand. A boxed int is an int too; the interpreter answers for it.
                let word = self.pop();
                let (_, not_int) = int_of(self.bcx, word);
                self.guard(not_int, ip);
                self.vst.push(word);
            }
            Op::Not => {
                let word = self.pop();
                let (is_false, not_bool) = self.bool_tests(word);
                self.guard(not_bool, ip);
                let word = self.bool_word(is_false);
                self.vst.push(word);
            }
            Op::Neg => {
                let word = self.pop();
                let (x, not_int) = int_of(self.bcx, word);
                let value = self.bcx.ins().ineg(x);
                // `-(-2^62)` does not fit inline.
                let (word, wide) = encode_int_checked(self.bcx, value);
                let bad = self.bcx.ins().bor(not_int, wide);
                self.guard(bad, ip);
                self.vst.push(word);
            }
            Op::BitAnd | Op::BitOr | Op::BitXor | Op::Shr => {
                let r = self.pop();
                let l = self.pop();
                let (rv, br) = int_of(self.bcx, r);
                let (lv, bl) = int_of(self.bcx, l);
                let mut bad = self.bcx.ins().bor(bl, br);
                // Each result of two inline ints is inline, so it needs no range test.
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
                    bad = self.bcx.ins().bor(bad, range);
                    self.bcx.ins().sshr(lv, rv)
                };
                self.guard(bad, ip);
                let word = encode_int(self.bcx, value);
                self.vst.push(word);
            }
            Op::Dup => {
                let word = self.pop();
                self.vst.extend([word, word]);
            }
            Op::Dup2 => {
                let b = self.pop();
                let a = self.pop();
                self.vst.extend([a, b, a, b]);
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
                    let (is_false, not_bool) = self.bool_tests(word);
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
            Op::JumpIfFalseKeep(t) | Op::JumpIfTrueKeep(t) => {
                let (Some(&target), Some(&next)) = (self.blocks.get(t), self.blocks.get(&(ip + 1)))
                else {
                    return Err(());
                };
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
            Op::DefineGlobalSlot(slot) | Op::SetGlobalSlot(slot) => {
                self.effects.mutates_heap = true;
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
                // Allocates, so the operands below it are rooted first.
                self.sync();
                let bits = self.bcx.ins().iconst(types::I64, x.to_bits() as i64);
                self.lower_out_helper(self.helpers.const_float, &[bits], ip);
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
                let Some(&next) = self.blocks.get(&(ip + 1)) else {
                    return Err(());
                };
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
            Op::CallMethod { method, argc, ic } => {
                self.lower_method(*method, *argc, None, *ic, ip, span)?;
            }
            Op::CallHook {
                hook,
                method,
                argc,
                ic,
            } => {
                self.lower_method(*method, *argc, Some(*hook), *ic, ip, span)?;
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
            | Op::Contains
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
            | Op::Try
            | Op::JsonDecode(_)
            | Op::Json(_)
            | Op::ErrorOrigin
            | Op::NewTuple(_)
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
            | Op::SliceRange
            | Op::ToStrFmt(_)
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

    /// Lower one `CallMethod` (`hook: None`) or `CallHook`. The receiver and arguments are
    /// materialised on `vm.stack`, so the helper both roots them across its GC poll and leaves a
    /// deopt this op's entry stack unchanged. A user method's compiled body is admitted by
    /// `run_compiled`'s effects gate; a builtin only through the narrow `jit_native_method` seam.
    fn lower_method(
        &mut self,
        method: crate::base::method_table::MethodId,
        argc: usize,
        hook: Option<crate::base::hooks::Hook>,
        ic: u32,
        ip: usize,
        span: crate::lexer::Span,
    ) -> Result<(), ()> {
        if self.program.methods.name(method) == crate::base::hooks::Hook::Next.method() {
            // The generic `for`'s lazy step. A struct iterator or a cursor needs a frame of its own for
            // `next`, so the interpreter makes the call and the loop body goes on compiled.
            self.plain_bail(ip);
            return Ok(());
        }
        // Inline a small pure body behind the site's per-implementor pid compare when the method
        // has at most four distinct eligible bodies and this is a plain `CallMethod`.
        if hook.is_none()
            && let Some(implementors) = inline_implementors(self.program, method, argc)
        {
            return self.lower_method_inline(method, argc, ic, ip, span, implementors);
        }
        // The one helper-admitted native that changes reachable heap is `push`. A proto whose body
        // may run it is never direct-called: a deopt there would replay the push. Every other
        // admitted shape (a pure compiled body, `len`, `join`) leaves no reachable effect.
        self.effects.mutates_heap |= self.program.methods.name(method) == "push";
        self.sync();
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
        let word = self
            .bcx
            .ins()
            .load(types::I64, MemFlagsData::trusted(), out, 0);
        self.vst.push(word);
        Ok(())
    }

    /// Inline each implementor's body into the caller behind a runtime pid compare. The dispatch
    /// helper resolves the receiver's body (site cache, arity, budget, GC poll) and writes `pid` and
    /// the receiver's stack index `at`; each arm derives the body's slot base from `at`, lowers the
    /// body's ops, and feeds the result to one join block. Any guard inside the body (or a pid
    /// outside the set) truncates the operand stack back to `[recv, args…]` and deopts to the call
    /// op, where the interpreter re-runs it.
    fn lower_method_inline(
        &mut self,
        method: crate::base::method_table::MethodId,
        argc: usize,
        ic: u32,
        ip: usize,
        span: crate::lexer::Span,
        implementors: Vec<(ProtoId, usize)>,
    ) -> Result<(), ()> {
        self.sync();
        let f = declare(self.module, self.bcx, self.helpers.method_dispatch);
        let method_w = self.bcx.ins().iconst(types::I64, method.0 as i64);
        let argc_w = self.bcx.ins().iconst(types::I64, argc as i64);
        let site = self.bcx.ins().iconst(types::I64, ic as i64);
        let hook = self.bcx.ins().iconst(types::I64, 0);
        let line = self.bcx.ins().iconst(types::I64, span.line as i64);
        let col = self.bcx.ins().iconst(types::I64, span.col as i64);
        let file = self.bcx.ins().iconst(types::I64, span.file as i64);
        let ip_w = self.bcx.ins().iconst(types::I64, ip as i64);
        let slot = self.bcx.create_sized_stack_slot(StackSlotData::new(
            StackSlotKind::ExplicitSlot,
            16,
            3,
        ));
        let out = self.bcx.ins().stack_addr(types::I64, slot, 0);
        let call = self.bcx.ins().call(
            f,
            &[
                self.vm, method_w, argc_w, site, hook, line, col, file, ip_w, out,
            ],
        );
        let status = self.bcx.inst_results(call)[0];
        self.finish_synced_status(status, ip);

        let pid_w = self
            .bcx
            .ins()
            .load(types::I64, MemFlagsData::trusted(), out, 0);
        let at = self
            .bcx
            .ins()
            .load(types::I64, MemFlagsData::trusted(), out, 8);
        let saved = self.slot_base;
        let truncate_len = self.bcx.ins().iadd_imm_s(at, (argc + 1) as i64);
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);

        let program = self.program;
        let n = implementors.len();
        for (i, &(pid, end)) in implementors.iter().enumerate() {
            let arm = self.bcx.create_block();
            let eq = self.bcx.ins().icmp_imm_s(IntCC::Equal, pid_w, pid as i64);
            let next = if i + 1 < n {
                let next = self.bcx.create_block();
                self.bcx.ins().brif(eq, arm, &[], next, &[]);
                Some(next)
            } else {
                // No arm matched: the receiver is a shape outside this site's static set. The
                // operand stack is still the call's entry (receiver + arguments), so the
                // interpreter re-runs the call unchanged.
                let miss = self.bcx.create_block();
                self.bcx.ins().brif(eq, arm, &[], miss, &[]);
                self.bcx.switch_to_block(miss);
                self.vst.clear();
                self.bail_now(ip);
                None
            };
            self.bcx.switch_to_block(arm);
            self.vst.clear();
            // The body's slot file is the receiver and arguments at `stack[at..]`: slot 0 = recv.
            let off = self.bcx.ins().isub(at, self.base);
            let off = self.bcx.ins().ishl_imm_s(off, 3);
            self.slot_base = self.bcx.ins().iadd(saved, off);
            self.inline_bail = Some(InlineBail {
                ip,
                len: truncate_len,
            });
            let body = &program.protos[pid];
            let mut completed = true;
            // The terminal `Return` is not lowered: the result is the value left in `vst`.
            for (j, op) in body.code[..end].iter().enumerate() {
                self.begin_op();
                self.lower_op(op, j, body.lines[j])?;
                if self.terminated {
                    completed = false;
                    break;
                }
            }
            self.inline_bail = None;
            self.terminated = false;
            self.slot_base = saved;
            if completed {
                let Some(result) = self.vst.pop() else {
                    return Err(());
                };
                self.vst.clear();
                self.vst.push(result);
                self.bcx.ins().jump(join, &[barg(result)]);
            } else {
                self.vst.clear();
            }
            if let Some(next) = next {
                self.bcx.switch_to_block(next);
            }
        }

        self.bcx.switch_to_block(join);
        // The body's result is the join value; drop the receiver and arguments the call consumed
        // (the interpreter's `run_compiled` does the same before it pushes the result).
        let f = declare(self.module, self.bcx, self.helpers.truncate);
        self.bcx.ins().call(f, &[self.vm, at]);
        self.slot_base = saved;
        self.vst.clear();
        self.vst.push(self.bcx.block_params(join)[0]);
        self.terminated = false;
        self.inline_bail = None;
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

    /// Lower a value-taking helper `(vm, word, out) -> status` that returns one `Value` word. A
    /// non-`OK` status deopts at `ip` with the op's entry stack; the helper never touches
    /// `vm.stack`, so `guard` can restore a popped word or a pending SSA value exactly.
    fn lower_word_helper(&mut self, helper: FuncId, ip: usize) -> Result<(), ()> {
        let word = self.pop();
        self.lower_out_helper(helper, &[word], ip);
        Ok(())
    }

    /// Call `(vm, args…, out) -> status` and push the `Value` word it wrote; a non-`OK` status deopts
    /// at `ip`. The helper never touches `vm.stack`.
    fn lower_out_helper(
        &mut self,
        helper: FuncId,
        args: &[cranelift_codegen::ir::Value],
        ip: usize,
    ) {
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
        let word = self
            .bcx
            .ins()
            .load(types::I64, MemFlagsData::trusted(), out, 0);
        self.vst.push(word);
    }

    /// `==` (`negate`: `!=`). Two inline ints compare natively; any other pair asks `host_eq`, which
    /// answers when no `eq` hook can run and else deopts at `ip` before one does.
    fn lower_eq(&mut self, negate: bool, ip: usize) {
        let r = self.pop();
        let l = self.pop();
        let (rv, br) = int_of(self.bcx, r);
        let (lv, bl) = int_of(self.bcx, l);
        let not_ints = self.bcx.ins().bor(bl, br);
        let ints = self.bcx.create_block();
        let other = self.bcx.create_block();
        let join = self.bcx.create_block();
        self.bcx.append_block_param(join, types::I64);
        self.bcx.ins().brif(not_ints, other, &[], ints, &[]);
        self.bcx.switch_to_block(ints);
        let cc = if negate {
            IntCC::NotEqual
        } else {
            IntCC::Equal
        };
        let cmp = self.bcx.ins().icmp(cc, lv, rv);
        let word = self.bool_word(cmp);
        self.bcx.ins().jump(join, &[barg(word)]);
        self.bcx.switch_to_block(other);
        let negate = self.bcx.ins().iconst(types::I64, negate as i64);
        self.lower_out_helper(self.helpers.eq, &[l, r, negate], ip);
        let word = self.vst.pop().expect("lower_out_helper pushed a word");
        self.bcx.ins().jump(join, &[barg(word)]);
        self.bcx.switch_to_block(join);
        self.vst.push(self.bcx.block_params(join)[0]);
    }

    /// Split a helper's status when the op's entry stack is already materialised on `vm.stack`:
    /// `OK` continues in a fresh block, `HALT` returns the captured fault to the interpreter's
    /// funnel, `CALL_YIELD` (a method body's spent budget) returns straight out like `HALT`, and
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
            let (_, bad) = self.bool_tests(word);
            self.guard(bad, ip);
        }
        Ok(())
    }
}

/// Emit the interpreter's loop back-edge checkpoint (`jump_checked`'s rungs plus the GC
/// safepoint) and leave the builder in the block execution continues in. A non-`OK` status returns
/// straight out of the compiled function: `HALT`/`YIELD` carry their meaning through `Vm::jit_halt`
/// / `Vm::jit_resume_ip`, and a nested frame's exhausted budget returns `CALL_YIELD` (the chain
/// materializes and resumes compiled; see `jit_back_edge`).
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
    fn jit_over_cap(&mut self, span: Span) -> Option<RuntimeError> {
        (mem::take(&mut self.jit_collected) && self.heap.over_cap())
            .then(|| self.quiesce.over_memory_trip(self.heap.mem_cap(), span))
    }

    /// The interpreter's loop back-edge checkpoint for compiled code. Mirrors
    /// [`Vm::jump_checked`]'s backward-jump rungs (sampled deadline, cancel/owned-fault halt,
    /// run-wide exit), then the per-op GC safepoint the dispatch loop runs, then the reduction
    /// budget. A fault is returned via `Vm::jit_halt`; an exhausted budget at the outermost
    /// compiled frame via `Vm::jit_resume_ip` (a nested frame yields its whole call chain there,
    /// materializing at the loop header — see the budget rung below).
    pub(super) fn jit_back_edge(&mut self, span: Span, target: usize, ip: usize) -> u64 {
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
            let cost = (ip - target + 1).clamp(1, u32::MAX as usize) as u32;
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
                // A nested frame has no interpreter resume point of its own, so a deopt here sends
                // the interpreter back to the caller's `Call`, which re-enters this callee as an
                // outer frame — but the caller frame itself deopts then too and never re-enters
                // compiled code mid-loop, so one back-edge bail evicts the whole compiled chain
                // (the `poly_method` regression: `main` deopted at its `CallProto` once and ran
                // interpreted for a million iterations). Yield the chain instead, exactly like a
                // call-charge exhaustion: `run_compiled` materializes this frame parked at the
                // loop header (`target`, where the `Jump` would have landed — operands are synced
                // before the poll), the yield propagates to `try_run_jit`, and the deepest pending
                // frame resumes compiled at its header on the next slice.
                self.jit_resume_ip = target;
                return CALL_YIELD;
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
            // Materialized frames land above this frame in call order (deepest last, on top).
            // Every frame but the deepest completed its pending call into the chain below it,
            // so it parks just past that `Call` (`ip + 1`); the deepest frame's call never ran,
            // so it stays parked AT it and resumes compiled there.
            let mut pending = std::mem::take(&mut self.jit_yield_frames);
            pending.reverse();
            let n_inter = pending.len().saturating_sub(1);
            for f in &mut pending[..n_inter] {
                f.ip += 1;
            }
            self.frames.extend(pending);
            // The budget ran out at a compiled call. Nested frames materialized themselves above
            // `fi`, each parked at its pending call; `jit_resume_ip` is this frame's call ip
            // (the last stash on the way out). With nothing materialized this frame's call is
            // itself pending; otherwise its call is complete into the materialized chain, so it
            // resumes after the `Call`. Stop this iteration: the dispatcher's reduction check
            // yields the fiber, and the next slice runs the deepest pending call, whose callee
            // frame re-enters compiled code at its prologue.
            let top = self.frames.len() - 1;
            if top == fi {
                self.frames[fi].ip = self.jit_resume_ip;
            } else {
                self.frames[fi].ip = self.jit_resume_ip + 1;
            }
            // The deepest materialized frame parks at its pending `Call`. Mark it for compiled
            // re-entry at that ip (not ip 0): the start selector dispatches it to the call's
            // block, which re-runs the call through `host_call` — the callee slot and args are
            // already on the operand stack. `entry_ip > 0` in the `OK` arm then resumes each
            // caller past its call as its callee returns.
            let tip = self.frames[top].ip;
            self.frames[top].jit_resume = tip;
            self.cur_base = self.frames[top].base;
            Ok(true)
        } else {
            // A deopt or a planned exit: the compiled code already put the operand stack back at this op's entry,
            // so the interpreter runs exactly this instruction. Slots keep their values.
            let ip = if status >= BAIL_BASE {
                (status - BAIL_BASE) as usize
            } else {
                entry_ip
            };
            self.frames[fi].ip = ip;
            let op = &self.program.protos[pid].code[ip];
            // The module body is not counted: it runs once, and its call of a printing function exits
            // by design.
            if !matches!(op_class(op), OpClass::Interpreted)
                && !matches!(op, Op::Return)
                && !self.frames[fi].is_toplevel
            {
                #[cfg(test)]
                if let Some(shared) = &self.jit_shared {
                    shared.heat.bails[pid].fetch_add(1, Ordering::Relaxed);
                }
                self.jit_bails
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            // The next compiled block after this op, if it runs to its end.
            self.frames[fi].jit_resume = self
                .jit
                .as_ref()
                .map_or(NO_RESUME, |jit| jit.resume_at(pid, ip + 1));
            match self.jit_over_cap(Span::default()) {
                None => Ok(false),
                Some(e) => self.on_step_fault(base_level, e).map(|()| true),
            }
        }
    }
}

#[cfg(test)]
#[path = "jit_tests.rs"]
mod tests;
