//! Bytecode instruction set + compiled program shapes (M5).
//!
//! A `Program` is the output of the compiler: a pool of function prototypes (`Proto`) plus the
//! program-global struct / enum-variant tables (type names are program-global in M4.5) and the
//! per-module metadata the run driver needs (toplevel proto, resolved imports, identity).
//!
//! Instructions are a `Vec<Op>` of typed operands (not packed bytes) — a flat instruction array
//! addressed by an instruction pointer, with jumps as absolute indices. Each instruction has a
//! parallel `Span` in `Proto::lines` so a runtime error can recover the source location the
//! opcode lost.

use crate::ast::Span;
use crate::base::module_id::{ModuleId, ResolvedImport};
use crate::native::cffi::CType;
use std::collections::HashMap;

/// Index of a `Proto` in `Program::protos`.
pub type ProtoId = usize;

/// Where one captured name's value comes from in the *enclosing* frame, at the moment a closure
/// is created. A closure captures only the names its body actually references (its free-variable
/// set — Finding D), by reference (uniform cell model: a boxed name indirects through a heap cell).
#[derive(Debug, Clone, Copy)]
pub enum CapSrc {
    /// Read the enclosing frame's local slot.
    Slot(usize),
    /// Read the enclosing closure's captured value at the given positional slot (closure nested in
    /// closure). The slot is the index of this same name in the *enclosing* proto's `capture_names`,
    /// stamped at compile time so `MakeClosure`/`do_spawn_block` read `captured[parent_slot]` with no
    /// string hash. (M19 lever #3: positional captures.)
    Captured(u32),
}

/// One entry of a closure's captured environment: a name + where to snapshot its value from.
#[derive(Debug, Clone)]
pub struct CapEntry {
    pub name: String,
    pub src: CapSrc,
}

/// The binary operator carried by a superinstruction (`BinLocalLocal` / `BinLocalConst`). Covers
/// arithmetic and *ordered* comparison — the ops that route through `Vm::arith` / `Vm::compare_op`.
/// `Eq`/`NotEq` are excluded (they use `values_equal_guarded`, a separate path).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinKind {
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Lt,
    LtEq,
    Gt,
    GtEq,
}

/// Sentinel `ic` id meaning "no inline cache for this field op" (tuple/numeric element access).
/// See [`Op::GetField`]. Real ids are dense `0..Program::field_ic_sites`.
pub const NO_IC: u32 = u32::MAX;

/// Sentinel struct type id (`StructDef::tid` / `Obj::Struct.tid`) for a struct whose name is not a
/// registered type. The field IC never treats it as a cache hit (distinct unregistered layouts would
/// otherwise share it), so such a struct always falls to the name-probe. Real tids are dense `0..n`.
pub const TID_NONE: u32 = u32::MAX;

/// M19 memory-layout lever #2 — sentinel enum variant id (`VariantDef::variant_id` /
/// `Obj::Enum.variant_id`) for an enum whose variant is not a registered variant. `match_arm` never
/// matches it (no real arm id equals it) and the cold-path name resolver falls back to a placeholder.
/// The language cannot construct an unregistered variant (enums are program-global, compiler- /
/// native-registered), so this is a defensive fallback. Real ids are dense `0..n`.
pub const VID_NONE: u32 = u32::MAX;

/// M19 lever #2 — the FIXED low variant ids of the built-in `Result`/`Option` variants, assigned
/// first in `Compiler::new()` so `?` (`do_try`) and top-level-error gating compare against these
/// compile-time constants (the constant / jump-table dispatch the future Cranelift codegen + match-
/// on-enum reuse). User variants follow at `4..` in declaration order.
pub const VID_OK: u32 = 0;
pub const VID_ERR: u32 = 1;
pub const VID_SOME: u32 = 2;
pub const VID_NONE_VARIANT: u32 = 3;

/// The comparison operator an `Op::Assert { cmp: Some(_), .. }` renders between its two operands.
/// `In` is excluded — its right operand is a whole collection, so rendering it would turn a
/// one-line fault into an unbounded dump — and `And`/`Or` never reach this carrier at all (they
/// take the short-circuit path in the compiler, never `binary_op`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssertCmp {
    Lt,
    LtEq,
    Gt,
    GtEq,
    Eq,
    NotEq,
}

impl AssertCmp {
    pub fn symbol(self) -> &'static str {
        match self {
            AssertCmp::Lt => "<",
            AssertCmp::LtEq => "<=",
            AssertCmp::Gt => ">",
            AssertCmp::GtEq => ">=",
            AssertCmp::Eq => "==",
            AssertCmp::NotEq => "!=",
        }
    }
}

/// The steps of the defer-drain trampoline proto, in its code order: `Call` calls the loaded
/// `defer` record (its callee or receiver and args are on the stack) as `Op::Call` /
/// `Op::CallMethod` would, so a wait parks and rewinds to `Call`; `Next` drops its result and the
/// record, then loads the next record and jumps back to `Call`, or ends the drain and runs its
/// continuation. The drain's start loads its first record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainStep {
    Call,
    Next,
}

/// What `Op::Json` does with its operand: the runtime half of the `std.json` fn of the same name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonOp {
    /// `[str] → [Json!]`
    Parse,
    /// `[Json] → [str]`
    Stringify,
    /// `[str] → [str]`, a JSON string literal
    Escape,
    /// `[any value, fill] → [str]`. A value whose type lists `std.codec`'s `Schema` writes its own
    /// text, so with one inside, this ends as a call of `fill`: `std.json`'s fn that takes the text up
    /// to the first such value, and each one with the text after it.
    Encode,
    /// `[JSON text] → [it]`, or `json.encode`'s depth fault: a `Schema` value's own text counts its
    /// nesting from zero, so only the joined text shows how deep it is.
    Nested,
}

/// The opcode a bodyless `native fn` of a compiled std module lowers to: such a decl names an engine
/// operation, not a native member. `None` for every other name (a prelude builtin, say).
pub fn native_decl_op(name: &str) -> Option<Op> {
    match name {
        "_parse" => Some(Op::Json(JsonOp::Parse)),
        "_stringify" => Some(Op::Json(JsonOp::Stringify)),
        "_escape" => Some(Op::Json(JsonOp::Escape)),
        "_encode" => Some(Op::Json(JsonOp::Encode)),
        "_nested" => Some(Op::Json(JsonOp::Nested)),
        "_origin_of" => Some(Op::ErrorOrigin),
        _ => None,
    }
}

/// Where a `spawn` site starts its task. The compiler decides it from the `parallel` blocks open
/// around the site in its own body (`compile_spawn`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpawnWhere {
    /// Directly in a `parallel`: the block's end joins the task.
    Nursery,
    /// Anywhere else: nothing joins the task (Go's `go f()`).
    Daemon,
}

/// A single VM instruction. Operands are inline (typed), so there is no separate constant pool —
/// strings and numbers live in the op. Jump targets are absolute indices into the proto's `code`.
#[derive(Debug, Clone)]
pub enum Op {
    // ----- literals / stack -----
    ConstInt(i64),
    ConstFloat(f64),
    ConstStr(String),
    /// Push a fresh `bytes` heap object from a `b"..."` literal's raw bytes. Parallel to
    /// `ConstStr`; not interned in v1 (allocates per execution, like a list literal).
    ConstBytes(Box<[u8]>),
    True,
    False,
    Nil,
    Pop,
    /// The failing tail of `assert cond[, msg]`. The compiler tests `cond` with a preceding
    /// `JumpIfFalse` and only reaches this op when `cond` was false, so it *always* faults: pop
    /// `msg` (a str, if `has_msg`) and fault at this op's span with that message (or
    /// `"assertion failed"`). `msg` is evaluated lazily on the failing path only. When `cmp` is
    /// `Some`, the comparison's two operand VALUES sit on the stack UNDER `msg` (duplicated before
    /// the comparison consumed the originals), and the fault message renders both around `cmp`'s
    /// symbol (`"assertion failed: 3 == 4"`, or with a `msg`, `"assertion failed: <msg> (3 == 4)"`).
    Assert {
        has_msg: bool,
        cmp: Option<AssertCmp>,
    },

    /// Push a first-class UNIVERSE builtin FUNCTION value (`print`/`ord`/`chr`/`panic`) by id —
    /// allocates an `Obj::Builtin` and pushes its handle. Emitted only for a VALUE-position use of
    /// the name (`f := ord`, HOF arg, bare `defer print(...)`); direct calls stay on the specialized
    /// `CallPrint`/`CallBuiltin` opcodes (intercepted in `compile_call` before the value fallthrough).
    LoadBuiltin(crate::base::builtin::Builtin),

    // ----- variables -----
    GetLocal(usize),
    SetLocal(usize),
    /// Read the current frame's home-module global at compile-time `slot` (M19 Phase 2b: a
    /// bounds-checked `Vec` index, no name hash). Slots are assigned per module by the compiler and
    /// recorded in [`ModuleProto::global_slots`].
    GetGlobalSlot(u32),
    /// Declare (`:=` at top level / `fn` hoist) into the current module's global `slot`.
    DefineGlobalSlot(u32),
    /// Assign (`=`/`+=`/`-=`) the current module's global `slot` (checker guarantees it is defined).
    SetGlobalSlot(u32),
    /// Read the current closure's captured value at compile-time `slot` (M19 lever #3: positional
    /// captures — `captured[slot]`, no string hash on the hot path). The slot indexes the closure's
    /// `captured` Vec, which is populated in the same snapshot order as the proto's `capture_names`.
    /// On the cold path (a missing/Nil slot, e.g. the home-global fallback) the name is recovered
    /// from `Proto::capture_names[slot]`.
    GetCaptured(u32),

    // ----- arithmetic / logic (dispatch on runtime types) -----
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Neg,
    Not,
    Lt,
    LtEq,
    Gt,
    GtEq,
    Eq,
    NotEq,
    // Bitwise / shift (int-only) — gap #13.
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    /// `x in xs` — membership test. Pops `[x, container]`, pushes a `Bool`. Dispatches on the
    /// container: list/set element, map KEY, str substring.
    Contains,
    /// Require the top of stack to be a bool (operand of `and`/`or`/`not`, `if`/`while` condition).
    AsBool,
    /// Require the top of stack to be an int (range bounds, list index).
    AsInt,

    // ----- superinstructions (M19 perf): peephole-fused windows of the hot numeric paths.
    // Each carries a `BinKind` (arith + ordered-compare; not `Eq`/`NotEq`, which use a different
    // VM path). The fast path is `Int`-only and inlined; any other operand type falls back to the
    // exact unfused behaviour (`arith`/`compare_op`), so struct overloading / string concat / float
    // promotion / fiber parking all stay identical. -----
    /// `GetLocal(a), GetLocal(b), <binop>` fused — push `local[a] <op> local[b]`.
    BinLocalLocal {
        a: usize,
        b: usize,
        kind: BinKind,
    },
    /// `GetLocal(slot), ConstInt(val), <binop>` fused — push `local[slot] <op> val`.
    BinLocalConst {
        slot: usize,
        val: i64,
        kind: BinKind,
    },
    /// `GetLocal(s), ConstInt(d), Add, SetLocal(s)` fused — in-place `local[s] += d` with no stack
    /// traffic. (Only `Add`; `-=` keeps the two-op `BinLocalConst{Sub} + SetLocal` form to avoid
    /// negating the immediate and to preserve `Sub`'s error message for non-numeric operands.)
    IncLocal {
        slot: usize,
        delta: i64,
    },

    // ----- control flow (absolute jump targets) -----
    Jump(usize),
    /// Pop; jump if the popped value is `false`.
    JumpIfFalse(usize),
    /// Peek; jump if top is `false`, leaving it on the stack (`and` short-circuit).
    JumpIfFalseKeep(usize),
    /// Peek; jump if top is `true`, leaving it on the stack (`or` short-circuit).
    JumpIfTrueKeep(usize),

    // ----- panic recovery (`recover` boundary) -----
    /// Install a handler covering the following region. On a runtime fault before the matching
    /// `PopHandler`, the VM unwinds the operand stack / call frames / call-depth to this point,
    /// pushes the `Err(message)` carrier (the message is a stamped `str`) as the operand, and
    /// jumps to the given catch target.
    PushHandler(usize),
    /// Remove the most-recently installed handler (the protected region completed without faulting).
    PopHandler,

    // ----- calls -----
    /// Stack: `[callee, arg0, …]`; pops `argc + 1`, pushes the result.
    Call(usize),
    /// A call to a statically resolved module `fn` — stack `[arg0, …]` (NO callee word: exactly
    /// `argc` values). `proto` is the callee's id, reserved before its body was compiled (see the
    /// compiler's `compile_module_fn`), so a body can call itself and a sibling declared earlier.
    /// The compiler emits it only for a bare `Ident` callee the checker resolved as
    /// `Resolution::Fn`, with positional arguments and no M24 witness arguments; every callee
    /// reached as a VALUE (a local, a closure, a field, an index, a provider) stays [`Op::Call`].
    /// A function name is immutable (`f = g` is a type error), so the site needs no runtime
    /// validation of the callee.
    CallProto {
        proto: ProtoId,
        argc: usize,
    },
    /// `obj.method(args)` — stack `[recv, arg0, …]`. `method` is the name's id in
    /// `Program::methods`; the receiver's row of that table says what runs (a method binds `self`,
    /// a module member is a plain call). `ic`: per-call-site method inline-cache id (dense
    /// `0..Program::method_ic_sites`). Every compiler-emitted `CallMethod` gets a real `ic` (including
    /// the synthetic iterator-protocol `next`/`values` sites), and so does every `DeferMethod` site.
    CallMethod {
        method: crate::base::method_table::MethodId,
        argc: usize,
        ic: u32,
    },
    /// TICKET-250 — `obj.method(args)` typed through a reserved protocol's requirement (`s.iter()`
    /// in a `[S: Iterable[T]]` body or on an `Iterable[T]` slot). Same stack as `CallMethod`. A
    /// struct or enum receiver runs its method only when the hook table says it is the hook;
    /// otherwise the builtin grant answers (`Vm::call_hook`).
    CallHook {
        hook: crate::base::hooks::Hook,
        method: crate::base::method_table::MethodId,
        argc: usize,
        ic: u32,
    },
    /// `Type.method(args)` — a STATIC (associated) method call (the "no self ⇒ static" rule). Stack:
    /// `[arg0, …]` (NO receiver — `argc` values, never `argc + 1`). Resolves `method` in the named
    /// struct's or enum's method table by `type_key` (the type's runtime key), pushes a frame with
    /// just the args, and runs the body. The static site is monomorphic by construction (the type is
    /// named, not a value), so no inline cache. Mirrors the enum-method dispatch minus the receiver.
    CallStatic {
        type_key: String,
        method: String,
        argc: usize,
    },
    /// M24 — `T.method(args)` through a generic bound's STATIC requirement: [`Op::CallStatic`] whose
    /// `type_key` AND method arrive as a VALUE instead of being baked in. Stack: `[arg0, …,
    /// witness]` — the `argc` args, then `<type key>\u{1}<method>` as a `str` on top (loaded from the
    /// callee's hidden `$w:` local; the caller picked the method, a `from` overload). Pops it,
    /// leaving the args exactly as `CallStatic` expects, and runs the same
    /// `vm::Vm::do_static_call`. `method` is the requirement's name as written. The site is
    /// polymorphic by construction, so no inline cache.
    CallStaticDyn {
        method: String,
        argc: usize,
    },
    CallBuiltin(crate::base::builtin::Builtin, usize),
    /// A builtin type's static method (`List.from_iter(xs)`): pops `argc` args, pushes the result.
    CallNativeStatic(crate::base::builtin_method::NativeStatic, usize),
    CallPrint(usize),
    /// `print(..., sep=, end=)` — stack `[arg0, …, argN-1, sep, end]`: the positional args, then the
    /// `sep` and `end` strings (user exprs or their `" "` / `"\n"` defaults), pushed last. Pops
    /// `argc + 2`, joins the positional args with `sep`, appends `end`, writes to stdout. Plain
    /// `print(...)` (no kwargs) stays on `CallPrint` and is byte-identical to before.
    CallPrintSep {
        argc: usize,
    },
    Return,
    /// `yield <expr>` (experimental generators) — stack top holds the yielded value. Suspends the
    /// running generator: returns control out of the generator's private `run_until` to the host's
    /// `.next()` call, leaving the frames/stack intact to resume on the next `.next()`. Only emitted
    /// inside a generator proto (`Proto::is_generator`); never reached on the host stack.
    Yield,
    /// `defer f(args)` — stack `[callee, arg0, …]`; pops `argc + 1` and records a deferred call on
    /// the current frame. Drained LIFO when the frame exits (return / `?` / panic).
    DeferCall(usize),
    /// `defer recv.name(args)` — stack `[recv, arg0, …]`; pops `argc + 1` and records a deferred
    /// method call on the current frame. The third field is the site's own method-IC id (the
    /// `CallMethod` allocator), carried in the record so the drain dispatches through this site.
    DeferMethod(crate::base::method_table::MethodId, usize, u32),
    /// Enter a lexical block that contains a `defer`: push a scope marker (the current count of
    /// pending defers) on the frame. Emitted by the compiler only for blocks that statically hold a
    /// `defer`, so defer-free code is unchanged.
    EnterDeferScope,
    /// Leave such a block: run (LIFO) and discard the defers registered since the matching
    /// `EnterDeferScope`, then pop the marker.
    LeaveDeferScope,
    /// Drain (LIFO) the defers a `recover` block registered, down to the live handler's snapshot.
    /// Emitted on the recover Ok path (before wrapping the value in `Ok`) so the block's cleanup
    /// runs at the recover boundary, like the fault and `?`-short-circuit paths. Keyed off the
    /// top handler's marker, so it touches no `EnterDeferScope` bookkeeping.
    DrainHandlerDefers,
    /// One step of the defer-drain trampoline (`vm/defer_drain.rs`). The VM builds the one proto
    /// that holds these; the compiler never emits them.
    Drain(DrainStep),
    /// `?` — unwrap `Ok`/`Some`, else propagate `Err`/`None` out of the enclosing function.
    Try,
    /// `json.decode[T](s)` coercion step. Stack: `[result_json]` where `result_json` is the
    /// `Result[Json]` produced by `json.parse(s)`. Pops it and pushes `Result[T]`: if the parse
    /// errored, the `Err` passes through; otherwise the inner `Json` is coerced against the
    /// descriptor (→ `Ok(value)` or `Err(msg)`).
    JsonDecode(
        crate::base::json_desc::TypeDescriptor<
            crate::base::json_desc::DecodeThunk,
            crate::base::json_desc::DecodeThunk,
        >,
    ),
    /// A `std/json.chz` bodyless `native fn` (`_parse`, `_stringify`, `_escape`, `_encode`,
    /// `_nested`): pops its arguments, pushes its result (`vm/json_text.rs`). Runs to its end with no safepoint;
    /// [`JsonOp::Encode`] can then push a frame, as `Call` does.
    Json(JsonOp),
    /// `Error.origin`'s engine seam (`std/prelude.chz`'s bodyless `native fn _origin_of`). Pops the
    /// receiver and pushes its stored first-error stamp as `Location?` — `Some(Location(line, col,
    /// file))`, or `None` when it was never made an error (or was made inside the stdlib).
    ErrorOrigin,

    // ----- construction -----
    NewList(usize),
    /// Build a tuple from the top `n` values (`n` ≥ 2). Mirrors `NewList`.
    NewTuple(usize),
    /// Build a map from `n` entries. Stack layout `[k0, v0, k1, v1, …]` (2n values); last key wins.
    NewMap(usize),
    /// Build a set from the top `n` values (deduped, insertion order kept). Mirrors `NewList`.
    NewSet(usize),
    NewStruct(String, usize),
    // ----- cells (uniform by-reference capture, Task A — unwired) -----
    /// Pop a value, allocate an `Obj::Cell(v)` heap box, push the cell handle. The box-at-decl op for
    /// a by-reference-captured local (emit wired in a later task).
    NewCell,
    /// Pop a cell handle, push its inner value (`Obj::Cell(v) => v`). The boxed-local read.
    CellLoad,
    /// Pop the cell HANDLE first, then the value (operands left on the stack as `[val, handle]`),
    /// write the value into the cell in place. The boxed-local write. The handle-first pop-order is a
    /// HARD contract mirroring `set_index` (val, key, obj).
    CellStore,
    /// Construct an enum variant from the top `argc` stack values. `variant_id` (M19 lever #2) is the
    /// dense, compile-time id stamped onto the instance — the enum analogue of `NewStruct`'s `tid`;
    /// `variant` is kept only for the cold arity-mismatch error message. `VID_NONE` for an
    /// unregistered variant (never constructible from source). `origin` is set on the `Err` an
    /// `!x` builds: the payload records the op's span as where it was first made an error
    /// (`Vm::stamp_err_span`, first stamp wins).
    NewEnum {
        variant: String,
        variant_id: u32,
        argc: usize,
        origin: bool,
    },
    /// Push the heap's one `Func` for `ProtoId` (`vm::Vm::fn_value`, TICKET-215), homed in
    /// the current frame's module on first build.
    MakeFunc(ProtoId),
    /// Build a `Func` for a **default-argument provider declared in ANOTHER module**, resolving its
    /// home at CALL time rather than at the caller's module-load time. The operand indexes
    /// [`Program::providers`].
    ///
    /// `desugar` compiles every non-literal default once, as a hidden zero-arg provider `fn` in the
    /// module that declares it, and an omitting call site calls it. When the definer is in the
    /// caller's transitive import closure a synthetic `from` import binds the name and the ordinary
    /// global path is used. When it is NOT — the name-keyed METHOD lookup can reach a definer the
    /// caller has no relation to, which is the ordinary protocol/implementation split — no import may
    /// be synthesized, because `vm::Vm::bind_import` resolves its target when the CALLER's
    /// module loads and a non-dependency can load later. Resolving lazily, here, has no such
    /// constraint: reaching the method at all requires a VALUE of the implementor's type, so the
    /// definer's module has necessarily run by the time this executes.
    ///
    /// This is the same coordinate every cross-module struct/enum method and operator overload
    /// already resolves its home by (`module_objs[def.module_idx]`); the indirection through
    /// `providers` exists because the caller's module is compiled BEFORE the definer's, so the
    /// definer's `ProtoId` does not exist yet at emit time.
    MakeFuncIn(u32),
    /// Build a `Func` over a struct or enum method named through its type (`Bx[int].make`,
    /// `Pt.getx`, TICKET-204), resolving its proto and home module at run time exactly as
    /// `CallStatic` does (`Vm::type_method_proto`). An instance method's receiver is the fn's first
    /// argument.
    /// The value is the heap's one `Func` for that proto (`vm::Vm::fn_value`).
    MakeMethodFunc {
        type_key: String,
        method: String,
    },
    /// `if frame.argc > slot { ip = target }` — the callee-side default prologue's only branch.
    ///
    /// A caller that omits trailing defaulted arguments pushes fewer values, so slot `i` was
    /// supplied iff `i < argc`. When it was NOT, control falls through to the compiled default
    /// expression and a `SetLocal(slot)`; when it was, this jumps past both. Emitted only for
    /// parameters that carry a default, so a function without defaults is byte-identical.
    ///
    /// The `usize` is the TARGET (a jump destination the peephole pass must relocate); the `u32` is
    /// a SLOT index and must not be. Mirrors `MatchArm`, whose `next` is a target while its
    /// `scrut`/`bind_start` are slots.
    JumpIfProvided(u32, usize),
    /// Build a `Cffi` value from `Program.cffi_defs[id]`: `dlopen` the library + resolve the symbol
    /// at module init (eager — a missing library/symbol fails here). Pushed onto the stack, then
    /// bound to its global slot by the following `DefineGlobalSlot`.
    /// The value is the heap's one `Cffi` for that core (`vm::Vm::fn_value`).
    MakeCffi(u32),
    /// Build a `Closure`: snapshot each `CapEntry`'s value from the enclosing frame into the new
    /// closure's captured env, and capture the current frame's home module.
    MakeClosure(ProtoId, Vec<CapEntry>),

    // ----- access -----
    /// Read field `name`. `ic` is a per-call-site inline-cache id into the VM's `field_ic` vector
    /// (M19 Phase 4): a monomorphic, name-verified cache of the field's index, collapsing the
    /// struct name-probe to one verify-compare on a hit. `ic == NO_IC` ⇒ no cache (tuple `.0`/`.1`
    /// element access, which dispatches to the tuple arm and never touches the IC).
    GetField {
        name: String,
        ic: u32,
    },
    /// Stack `[obj, index]`. The index is a `Value`: a list/str arm requires an int, a map accepts
    /// str/bool keys.
    GetIndex,
    /// Stack `[obj, range]` → `[slice]` — the slice of a list/str/bytes/bytearray the `Range` value
    /// selects (`crate::slice::range_indices`), or a struct's `slice` hook. The compiler emits it
    /// where the checker chose the `Slice` reading of `obj[range]` (TICKET-253); every other
    /// subscript is `GetIndex`.
    SliceRange,
    /// Stack `[obj, value]` → `[]` — mutate a struct field in place. `ic`: see [`Op::GetField`].
    SetField {
        name: String,
        ic: u32,
    },
    /// Stack `[obj, index, value]` → `[]` — mutate a list element. The index is a `Value`, validated
    /// per object kind as for [`Op::GetIndex`].
    SetIndex,
    /// `[a]` → `[a, a]` — duplicate the top (compound field assignment).
    Dup,
    /// `[a, b]` → `[a, b, a, b]` — duplicate the top two (compound index assignment).
    Dup2,

    // ----- strings -----
    /// Pop a value, push its `Display` form as a `Str` (interpolation chunk).
    ToStr,
    /// Pop a value, push it formatted per the parsed format spec as a `Str` (`{expr:spec}` chunk).
    /// The spec was parsed at compile time; type/value mismatches surface as runtime errors. A
    /// nested width/precision field (`dyn_width`/`dyn_precision`) is popped first: the operands are
    /// value, width, precision (top).
    ToStrFmt(Box<crate::fmtspec::FormatSpec>),
    /// Concatenate the top `n` `Str` values into one.
    BuildStr(usize),

    // ----- iteration helpers -----
    /// Pop an iterable; push a *clone* of its list contents, erroring if not a list.
    ListClone,
    /// Pop a list; push its length as an int.
    ArrLen,
    /// Pop a value; push `true` if it is a struct or enum that has the `next` hook, else `false`.
    /// Used by `for` to pick the iterator path (`next(self) -> T?`) vs the sequence path at
    /// runtime, since the compiler is type-erased and can't decide statically.
    HasNextHook,
    /// Pop a value; push `true` if it is a generator (experimental), else `false`. Used by `for x in
    /// g():` to route a generator result into the same lazy `next()` step as a struct iterator
    /// (type-erased: the compiler can't tell a generator result from a struct statically).
    IsGenerator,
    /// Pop a value; push `true` if it is a builtin cursor (`Obj::Iter`, the `.iter()` result), else
    /// `false`. Used by `for x in it` to route a NAMED/converted cursor into the same lazy `next()`
    /// step as a struct iterator, so `for` DRIVES the shared cursor in place (advancing the original)
    /// instead of snapshotting a private copy — keeping `for`/`List()`/`Set()` consistent with
    /// `.next()`. Emitted right after `IsGenerator` (so it runs post-`IterableToCursor` conversion).
    IsCursor,
    /// `for`-loop one-time conversion of a value with the `iter` hook. Pop a value: if it has the
    /// `iter` hook, call `iter()` once and push the resulting cursor (`iter` wins over `next`,
    /// DEC-250); the cursor then takes the lazy `next()` step (`IsCursor`). Every other value is
    /// pushed back UNCHANGED, so a generator and a collection stay on their existing fast paths
    /// byte-for-byte (this op is a no-op for them).
    IterableToCursor,
    /// Pop a value; push `true` if it is a `Channel`, else `false`. Used by `for v in ch` to pick
    /// the blocking channel-iteration path vs the struct/sequence paths at runtime (type-erased).
    IsChannel,
    /// Pop a `Channel` handle; push `Option[T]`: `Some(v)` once a value is available (parking the
    /// fiber on an empty-open channel exactly like `recv`), or `None` when the channel is
    /// closed-and-drained. The lazy step driving `for v in ch` — `None` ends the loop cleanly.
    ChanRecvOrClosed,

    // ----- match -----
    /// Require the scrutinee in `slot` to be an enum, else "cannot match on …".
    EnsureEnum(usize),
    /// If the enum in `scrut` matches `variant`: bind its payload into locals
    /// `bind_start..bind_start+nbind` and fall through; else jump to `next`. A matching variant
    /// with the wrong payload arity is a runtime error.
    MatchArm {
        scrut: usize,
        variant: String,
        /// M19 lever #2 — the dense, compile-time id of `variant`. Match dispatch compares the
        /// scrutinee's stamped `Obj::Enum.variant_id` against this u32 (no per-arm variant-name string
        /// compare — the JIT jump-table groundwork). `variant` is kept only for the cold error message
        /// ("pattern '…' binds …"). `VID_NONE` for an unregistered variant (never matches).
        variant_id: u32,
        /// SCRUTINEE-DRIVEN fallback key: the BARE written enum qualifier of a user pattern
        /// (`Color` from `Color.Red`), or `None` for a built-in/nullary arm (`Some`/`None`). On an
        /// id-compare MISS, the VM checks the scrutinee's own qualified enum key's bare form against
        /// this name — so two whole-imported same-named enums resolve from the value, not from a
        /// nondeterministic import-map guess. `None` ⇒ pure-int dispatch only (zero behavior change).
        enum_name: Option<String>,
        nbind: usize,
        bind_start: usize,
        next: usize,
    },
    /// No arm matched the enum in `slot` — runtime error.
    MatchNoArm(usize),

    // ----- concurrency (the M:N OS-thread engine — the sole engine) -----
    /// `parallel` entry — open a nursery scope.
    ///
    /// On the M:N engine (§2c1) this ACTIVATES a live scheduler for the scope, so a `spawn` in the
    /// body injects a running fiber immediately — Go's `go f()`. On the LAZY fallback (taken when the
    /// OS refuses the scope's drainer thread) it pushes a fresh, empty task list on the VM's nursery
    /// stack instead, and the matching `JoinNursery` drains it.
    EnterNursery,
    /// `parallel` `}` (the join BARRIER) — wait for every task of the innermost nursery to
    /// finish, then reduce their buffered output in spawn order. It guarantees COMPLETION by this
    /// point, never that a task could not have started earlier. On the lazy path it also RUNS the
    /// queued tasks here (results discarded). The first task to fault aborts the remaining siblings
    /// and propagates (composing with `recover` / `defer`).
    JoinNursery,
    /// TASK B — emitted on the `break`/`continue` jump path for each `parallel` scope the jump leaves
    /// before its `JoinNursery` runs (mirrors the `LeaveDeferScope` drain `break`/`continue` emit for
    /// defer scopes). Pops the innermost nursery and CANCELS its tasks via `drain_escaped_nursery`
    /// — the block-scoped reclaim for the net-new in-frame escape site (`do_return` covers the
    /// whole-frame return; this covers in-frame loop exits). Reclaims exactly one level so nested
    /// parallels are each torn down in their own right. §2c1 — the cancel is SILENT; the
    /// `"{n} pending task(s) cancelled…"` line it used to write is deleted.
    ReclaimNursery,
    /// `spawn f(args)` — stack `[callee, arg0, …]`; pops `argc + 1` and starts the task where its
    /// [`SpawnWhere`] says. The task gets the parent's values by handle (M3.4, Go `go f(x)`). Mirrors
    /// `DeferCall`.
    ///
    /// TICKET-235: the `ProtoId` is the site's entry thunk. The head is a callee and enters through
    /// the thunk only when `Vm::enters_frame` says the callee pushes no frame (a native fn value, a
    /// builtin, a ctor, a generator fn). `None` = the head is the receiverless wrapper closure,
    /// which always pushes its own.
    SpawnCall(usize, Option<ProtoId>, SpawnWhere),
    /// `spawn recv.name(args)` — stack `[recv, arg0, …]`; pops `argc + 1` and registers the task.
    /// The receiver and the args pass by handle (M3.4).
    ///
    /// TICKET-235: the head is a receiver and always enters through the site's entry thunk (the
    /// `ProtoId`), whose body is the `Op::CallMethod` the block form runs.
    SpawnRecv(usize, ProtoId, SpawnWhere),
    /// `spawn` block — snapshot each `CapEntry`'s value from the enclosing frame (like
    /// `MakeClosure`), build a zero-arg closure over `ProtoId` that holds the same captured cells
    /// (one binding, shared with the parent, M3.4), and register it as a `Call` task. (Form 2; the block was compiled to a
    /// synthetic zero-arg proto.)
    SpawnBlock(ProtoId, Vec<CapEntry>, SpawnWhere),
    /// `wait` — Chezzi's `select` (§6d). The N arm channel handles are on the operand stack
    /// (source order; arm 0 deepest). Poll source order: the first channel with a queued value (or a
    /// fired timer) wins → pop the N handles, push `?value`, and jump to that arm's body target. A
    /// closed+empty recv arm is ready too and pushes `!RecvError` (D2). Nothing ready → jump to
    /// `else_target` if present; else inline-sleep to the soonest live timer and take it; else block (the
    /// multi-channel park/block-in-place path: keep the handles, rewind to re-poll on wake). An arm
    /// switched off by its false guard holds an off sentinel (a non-object `Value`) in each of its
    /// slots: it is never ready, never closed, never published; with every arm off and no `else`
    /// the poll faults. See `Vm::op_wait_poll`.
    WaitPoll(Box<WaitMeta>),
    /// `Channel[T]()` / `Channel[T](cap)` — push a fresh empty mailbox (`Obj::Channel`). The bool is
    /// `has_cap`: when `true`, a capacity int is on the operand stack (pop it; `<= 0` faults, else the
    /// channel is bounded to that many queued messages). When `false`, the channel is unbounded.
    NewChannel(bool),
    /// `Shared(v)` — stack `[init]`; pop it, push `Obj::Shared(init)` (the box holds `init` itself).
    NewShared,
    /// `RwShared(v)` — stack `[init]`; pop it, push `Obj::RwShared(init)`.
    NewRwShared,
    /// `Atomic(v)` — stack `[init]`; pop it, push `Obj::Atomic(init)`.
    NewAtomic,
    /// `AtomicInt(v)` — stack `[init]`; pop the int, push a fresh lock-free `Obj::AtomicInt(AtomicI64)`.
    NewAtomicInt,
}

impl Op {
    /// Every absolute jump target of this op, `WaitPoll`'s arms included. The next instruction is not
    /// one. The peephole pass and the JIT read the control flow from here.
    pub fn jump_targets(&self, mut visit: impl FnMut(usize)) {
        match self {
            Op::Jump(t)
            | Op::JumpIfFalse(t)
            | Op::JumpIfFalseKeep(t)
            | Op::JumpIfTrueKeep(t)
            | Op::PushHandler(t)
            // The other `usize`/`u32` fields of these two are SLOT indices.
            | Op::MatchArm { next: t, .. }
            | Op::JumpIfProvided(_, t) => visit(*t),
            Op::WaitPoll(meta) => {
                for &t in meta.arm_targets.iter().chain(&meta.else_target) {
                    visit(t);
                }
            }
            Op::ConstInt(_)
            | Op::ConstFloat(_)
            | Op::ConstStr(_)
            | Op::ConstBytes(_)
            | Op::True
            | Op::False
            | Op::Nil
            | Op::Pop
            | Op::Assert { .. }
            | Op::LoadBuiltin(_)
            | Op::GetLocal(_)
            | Op::SetLocal(_)
            | Op::GetGlobalSlot(_)
            | Op::DefineGlobalSlot(_)
            | Op::SetGlobalSlot(_)
            | Op::GetCaptured(_)
            | Op::Add
            | Op::Sub
            | Op::Mul
            | Op::Div
            | Op::Mod
            | Op::Neg
            | Op::Not
            | Op::Lt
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
            | Op::AsBool
            | Op::AsInt
            | Op::BinLocalLocal { .. }
            | Op::BinLocalConst { .. }
            | Op::IncLocal { .. }
            | Op::PopHandler
            | Op::Call(_)
            | Op::CallProto { .. }
            | Op::CallMethod { .. }
            | Op::CallHook { .. }
            | Op::CallStatic { .. }
            | Op::CallStaticDyn { .. }
            | Op::CallBuiltin(..)
            | Op::CallNativeStatic(..)
            | Op::CallPrint(_)
            | Op::CallPrintSep { .. }
            | Op::Return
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
            | Op::MatchNoArm(_)
            | Op::EnterNursery
            | Op::JoinNursery
            | Op::ReclaimNursery
            | Op::SpawnCall(..)
            | Op::SpawnRecv(..)
            | Op::SpawnBlock(..)
            | Op::NewChannel(_)
            | Op::NewShared
            | Op::NewRwShared
            | Op::NewAtomic
            | Op::NewAtomicInt => {}
        }
    }
}

/// Static layout for an [`Op::WaitPoll`]: the arm count `n`, each arm's body target ip (the
/// bind/assign/discard prologue for recv, or the bare body for send), the optional `else` block
/// target, and `is_send` per arm. A recv arm leaves ONE handle on the stack (the channel); a SEND arm
/// leaves TWO (channel THEN value), so the poll walks a per-arm slot cursor (`is_send` → width 2).
/// An off arm (false guard) keeps the same width, with an off sentinel in each slot.
#[derive(Debug, Clone)]
pub struct WaitMeta {
    pub n: usize,
    pub arm_targets: Vec<usize>,
    pub else_target: Option<usize>,
    /// `true` for a send arm (2 stack slots: chan, value), `false` for a recv arm (1 slot: chan).
    pub is_send: Vec<bool>,
}

/// A compiled function (or the synthetic module-toplevel) — its code, parallel spans, arity, and
/// local-slot high-water mark (the operand stack reserves `n_slots` slots for the frame).
#[derive(Debug, Clone)]
pub struct Proto {
    pub name: String,
    pub arity: usize,
    /// The FEWEST arguments this proto may be entered with. Equals `arity` for everything that
    /// cannot be short-called; smaller when trailing parameters carry defaults the callee fills
    /// itself (`Op::JumpIfProvided`). The runtime arity checks accept `min_arity..=arity`.
    ///
    /// Deliberately `arity` whenever short entry would misplace a value: a proto carrying M24's
    /// hidden trailing WITNESS parameters (they sit after the declared ones, so a short declared
    /// count would land a witness in a defaulted slot) or a VARIADIC parameter (whose surplus
    /// collapse is a call-site rewrite, not something the callee can reconstruct).
    pub min_arity: usize,
    pub n_slots: usize,
    pub code: Vec<Op>,
    pub lines: Vec<Span>,
    /// True if this proto is a generator body (its source fn uses `yield`). Calling it does not run
    /// the body — the VM allocates a suspendable `Obj::Generator` instead. Experimental, VM-only.
    pub is_generator: bool,
    /// True if this proto is a `test fn` body (free test or suite method). `chezzi test` discovers
    /// runnable tests by this tag (set by the compiler from `FnDecl::is_test`); ordinary `run` never
    /// inspects it.
    pub is_test: bool,
    /// W13-21 — the span of this proto's declaration NAME (`FnDecl::name_span`), or `Span::RUNTIME`
    /// for a proto with no user declaration: a module top level, a closure, a `spawn`/`defer`
    /// block, a suite thunk. Read by `Vm::entry_decl_span` so a manifest entrypoint's synthetic
    /// call site can report a true coordinate instead of a bare `line 1, col 1`.
    pub decl_span: Span,
    /// M19 lever #3 — for a closure proto, the names of its captured environment in slot order
    /// (`capture_names[i]` is the name read by `Op::GetCaptured(i)`). Cold-path metadata only (the
    /// `GetCaptured` home-global fallback + closure error messages); the hot read is a pure
    /// `captured[slot]` index. Empty for non-closure protos. Mirrors [`StructDef::fields`].
    pub capture_names: Vec<String>,
}

impl Proto {
    /// The argument counts a call may enter this proto with: the callee fills the trailing defaults
    /// it leaves out.
    pub fn arg_counts(&self) -> std::ops::RangeInclusive<usize> {
        self.min_arity..=self.arity
    }

    /// Whether a call with `argc` arguments may enter this proto ([`Proto::arg_counts`]).
    pub fn accepts(&self, argc: usize) -> bool {
        self.arg_counts().contains(&argc)
    }
}

/// A struct type's runtime shape (program-global). `module_idx` identifies the module that defined
/// it, so a method resolves its top-level names against that module's globals (home-globals).
#[derive(Debug, Clone)]
pub struct StructDef {
    pub fields: Vec<String>,
    /// The names in [`Self::fields`] whose declared type is a function. Only these occupy a
    /// method-table slot ([`super::method_table`]): `d.f()` calls the value, while a data field
    /// named after an inherited protocol default leaves the default's slot alone. Set from the AST
    /// field type in the compiler's hoist.
    pub fn_fields: std::collections::HashSet<String>,
    pub methods: HashMap<String, ProtoId>,
    pub module_idx: usize,
    /// ROOT REDESIGN — the BARE user-facing name (`Point`), separate from the program-global IDENTITY
    /// KEY (`<module-key>::Point`) this def is stored under. Display/print/stringify/error/json-encode
    /// render this, so output stays byte-identical regardless of module (and two colliding `Point`s
    /// both print `Point`). The key is identity; this is display.
    pub display_name: String,
    /// M19 Phase 5b — a dense, declaration-order numeric id (unique per struct type, hence per field
    /// layout). Stamped onto every `Obj::Struct` instance so the field inline cache can guard on a
    /// pure-int `tid` compare instead of re-verifying the field-name string. See [`super::mod`]'s
    /// `field_ic` / `IcCell`.
    pub tid: u32,
    /// Names of this struct's `test fn` methods (declaration order). Non-empty ⇒ this struct is a
    /// test suite (`chezzi test`); empty for ordinary structs. Set by the compiler from
    /// `FnDecl::is_test`.
    pub test_methods: Vec<String>,
}

/// An enum variant's runtime shape: which enum it belongs to and how many payload values it holds.
#[derive(Debug, Clone)]
pub struct VariantDef {
    pub enum_name: String,
    /// This variant's own name (also the `Program::variants` map key — kept here so the cold path can
    /// recover it from a `variant_id` via `Program::variants_by_id` without re-scanning the map).
    pub name: String,
    pub arity: usize,
    /// M19 memory-layout lever #2 — a dense, global variant id (`0..n`, one namespace across all
    /// enums) stamped onto every `Obj::Enum` instance so match dispatch / equality / `?` are pure-int
    /// compares (the JIT jump-table groundwork). Unique per `(enum-type, variant)` pair — `Program::
    /// variants` is keyed by that pair, so two enums may share a variant name yet still get distinct
    /// ids. Native `Result`/`Option` variants get the fixed ids `VID_OK`/`VID_ERR`/`VID_SOME`/
    /// `VID_NONE_VARIANT`; user variants follow in declaration order.
    pub variant_id: u32,
}

/// Per-module metadata the run driver consumes: its label, toplevel proto, resolved imports, and
/// stable id (for the run-once namespace cache + import target resolution).
#[derive(Debug, Clone)]
pub struct ModuleProto {
    pub id: ModuleId,
    pub label: String,
    pub toplevel: ProtoId,
    pub imports: Vec<ResolvedImport>,
    /// `Some(name)` for a native std module (`std.math` etc., M6c): its globals are Rust
    /// `NativeFn`s injected at run time, and its (empty) `toplevel` is never executed.
    pub native: Option<&'static str>,
    /// Whether this module is stdlib source. A fault raised inside the stdlib itself carries a
    /// coordinate the user cannot act on, so the `recover` boundaries do not stamp it.
    pub std: bool,
    /// M19 Phase 2b — global names in compile-time slot order (slot `i` ⇒ `global_slots[i]`). The
    /// run driver pre-sizes the module's `slots` vector to this length and builds its name→slot
    /// index from it. Empty for native modules (their members are populated by name at run time).
    pub global_slots: Vec<String>,
    /// TICKET-183 — slot `i` ⇒ the source line of the top-level let that created slot `i`; `0` when
    /// an import, fn, extern or native created it. `run_module` starts a let slot as
    /// `Value::uninit(line)`, so a read before the let runs faults instead of reading `nil`.
    pub let_lines: Vec<u32>,
    /// The module's [`crate::lexer::Span::file`] id (`1..n`, never 0 for a graph-compiled module),
    /// copied from `resolver::LoadedModule::file`. This is what lets a runtime diagnostic map a
    /// `Span` back to the file it came from. `0` for the synthetic single-module compile path.
    pub file: u32,
}

/// A compile-time failure (e.g. a malformed string interpolation): the error that stops a
/// [`Program`] being built. Carries a span so the CLI can report it like any other error. Most user
/// errors are caught earlier by the type checker; this covers what only the compiler can see.
#[derive(Debug, Clone, PartialEq)]
pub struct CompileError {
    pub message: String,
    pub span: Span,
}

/// The whole compiled program.
#[derive(Debug, Clone)]
pub struct Program {
    pub protos: Vec<Proto>,
    /// Every proto's HOME module, dense by proto id: the module whose globals its body resolves
    /// against. A method table row reads this before the type's own module, because a shared
    /// protocol DEFAULT is compiled once in the protocol's module but points from every listing
    /// type's row. Dense (`Vec`, not a map): a `CallProto` reads it per call.
    pub proto_home: Vec<usize>,
    pub structs: HashMap<String, StructDef>,
    /// The runtime key of the prelude's `Range` struct (TICKET-253): what a slice site reads a
    /// `Range` value by. Module 0 of a graph is the prelude.
    pub range_key: String,
    /// The runtime key of the prelude's `RecvError` struct: what `Channel.recv` builds on a closed,
    /// drained channel.
    pub recv_error_key: String,
    /// The variant ids of the prelude's `TrySendError.Full` and `TrySendError.Closed`: what
    /// `Channel.try_send` builds.
    pub try_send_error_vids: [u32; 2],
    /// The runtime key of the prelude's `Location` struct: what `Error.origin` builds.
    pub location_key: String,
    /// `print`'s `sep` and `end` defaults, read from the prelude's `native fn print` declaration (the
    /// one owner): what `Op::CallPrint` and a `print` fn value without those args join with.
    pub print_defaults: [String; 2],
    /// Every compiled bodied protocol default, as `(protocol, method, shared proto)`. The checker's
    /// bound lookup (`Checker::protocol_method_sig`) serves a protocol's defaults, so the runtime
    /// must too: [`crate::base::method_table::MethodTable::build`] installs each on the intrinsic
    /// rows its protocol grants (`Eq.ne` on a free-Eq struct/tuple/carrier/fn/handle, say), not
    /// only on a listing type's row. The prototype's home is in [`Self::proto_home`].
    pub protocol_defaults: Vec<(String, String, ProtoId)>,
    /// Enum methods, keyed by the enum's module-scoped runtime key → (method name → its proto). The
    /// enum analogue of `StructDef::methods` (enums are type-erased — no `StructDef`/`tid`). Read by
    /// `MethodTable::build` (each enum's row) and the arith/compare overload paths.
    pub enum_methods: HashMap<String, HashMap<String, ProtoId>>,
    /// Enum runtime key → the index of the module that declared it, so an enum method resolves its
    /// top-level names against that module's globals (home-globals), mirroring `StructDef::module_idx`.
    pub enum_home: HashMap<String, usize>,
    /// Default-argument providers reachable by [`Op::MakeFuncIn`], indexed by the operand:
    /// `(the provider's proto, the index of the module that declares it)`. Built once every module is
    /// compiled — see `Compiler::build_provider_table`, which errors rather than shipping a hole.
    pub providers: Vec<(ProtoId, usize)>,
    /// Native-struct BODIED methods, keyed by the reserved handle's bare name (`"Reader"`) → (method
    /// name → its proto). The native-handle analogue of `enum_methods`: a `native struct` (a reserved
    /// opaque VM handle — no `StructDef`/`tid`) may carry a pure-Chezzi `fn` (e.g. `Reader.lines`)
    /// alongside its Rust-backed `native fn` sigs. `MethodTable::build` puts each in its type's row
    /// (`base/method_table.rs`), over the bodyless native of the name. Reserved handle names are
    /// unique + import-gated → no user collision. Empty when no native struct carries a bodied method.
    pub native_methods: HashMap<String, HashMap<String, ProtoId>>,
    /// Native-struct bare name → the index of the module that declared it (home-globals for its bodied
    /// methods), mirroring `enum_home`.
    pub native_home: HashMap<String, usize>,
    pub variants: HashMap<(String, String), VariantDef>,
    /// M19 lever #2 — variants indexed by their dense `variant_id` (`variants_by_id[id]` ⇒ that
    /// variant's `VariantDef`, carrying its `enum_name` + `name`). The reverse of `variants`: O(1)
    /// cold-path id→names resolution for Display / stringify / error, where the instance
    /// no longer carries the strings. Dense and gap-free (ids are assigned `0..n`).
    pub variants_by_id: Vec<VariantDef>,
    /// M19 memory-layout lever — struct type IDENTITY KEYS indexed by their dense `tid`
    /// (`struct_names[tid]` ⇒ the `structs` map key, e.g. `<main>::Point`). The reverse of `structs`:
    /// O(1) cold-path tid→name resolution for method dispatch / Display / arith / hash,
    /// where `Obj::Struct` no longer carries a per-instance `name: Box<str>` (the struct analogue of
    /// `variants_by_id`). Dense and gap-free (tids are assigned `structs.len()` at each insert).
    pub struct_names: Vec<Box<str>>,
    /// TICKET-262 — the C width of each field of each struct, indexed by `tid` then field index; a
    /// struct with no width field holds an empty `Vec`. Read only by `Vm::field_fits`.
    pub struct_widths: Vec<Vec<Option<CType>>>,
    /// Modules in dependency order (deps first, entry last) — the run order.
    pub modules: Vec<ModuleProto>,
    /// Does any declared type have the `Eq` hook? `false` for most programs; lets the hot
    /// equality paths skip rooting for a re-entry that cannot happen.
    pub any_eq_hook: bool,
    /// TICKET-250 — the hooks each struct type has, as `checker::HookSet` bits, indexed by `tid`.
    /// The checker decided every bit (`Checker::hook_method`); `Vm::hook_of` is the only reader.
    pub hooks_struct: Vec<u32>,
    /// The enum twin of [`Self::hooks_struct`], indexed by `variant_id`.
    pub hooks_enum: Vec<u32>,
    /// The runtime keys of the types that list `std.codec`'s `Schema`
    /// ([`crate::base::json_desc::lists_schema`]): `json.encode` leaves their text to `to_json`.
    pub schema_types: std::collections::HashSet<String>,
    /// M19 Phase 4 — number of struct-field inline-cache sites (dense ids `0..field_ic_sites`
    /// baked into `GetField`/`SetField` ops). The VM pre-sizes its per-`Vm` `field_ic` vector to
    /// this length. Carries no heap state, so it is never snapshotted or swapped.
    pub field_ic_sites: u32,
    /// M19 Phase 6 — number of method-call inline-cache sites (dense ids `0..method_ic_sites` baked
    /// into `CallMethod` ops). The VM pre-sizes its per-`Vm` `method_ic` vector to this length. Holds
    /// proto ids + module indices, not `GcRef`s, so it carries no heap state (never snapshotted/swapped).
    pub method_ic_sites: u32,
    /// The method names the call sites intern and what each (receiver row, method) runs: the one
    /// table `Vm::do_method_call` reads (`base::method_table`).
    pub methods: crate::base::method_table::MethodTable,
    /// TICKET-235 — the program-wide entry thunk (`<task entry>`, one parameter, body `Call(0)`)
    /// behind a task whose callable head pushes no frame by itself (a native fn value). See
    /// `Vm::task_entry`.
    pub task_entry: ProtoId,
    /// C-ABI FFI — one entry per `extern "lib"` function, referenced by `Op::MakeCffi(id)`. The
    /// resolved symbol address is *not* stored here (it is per-process, resolved at `MakeCffi` via
    /// `dlopen`+`dlsym`); only the library path, name, and marshalling signature are.
    pub cffi_defs: Vec<CffiDef>,
    /// `chezzi test` discovery — free (top-level) `test fn`s in the entry module, as `(name, proto)`
    /// in declaration order. Empty for an ordinary `run`. Populated only for the entry module.
    pub tests: Vec<(String, ProtoId)>,
    /// `chezzi test` discovery — every test suite (a struct with ≥1 `test fn` method) in the entry
    /// module, with its zero-arg constructor thunk + test methods + present lifecycle hooks.
    pub suites: Vec<SuiteInfo>,
}

/// Discovery metadata for one test suite (a struct containing `test fn` methods). The runner builds
/// the instance once via `new_thunk`, then drives each test method with the present lifecycle hooks.
#[derive(Debug, Clone)]
pub struct SuiteInfo {
    /// The suite struct's name (for the report).
    pub name: String,
    /// A synthetic zero-arg constructor proto that returns `Suite()` (default field exprs applied),
    /// so the runner builds the instance without Rust knowing the field values.
    pub new_thunk: ProtoId,
    /// Test methods, as `(method_name, proto)` in declaration order.
    pub tests: Vec<(String, ProtoId)>,
    /// Present lifecycle hooks, by canonical name → its proto (subset of `LIFECYCLE_HOOKS`).
    pub hooks: HashMap<String, ProtoId>,
}

/// The four recognized suite lifecycle hook names (detected by exact name on a suite struct). A
/// name-matched method is signature-validated by the checker (`fn name(self)` returning nothing).
pub const LIFECYCLE_HOOKS: [&str; 4] = ["before_all", "after_all", "before_each", "after_each"];

/// A compile-time description of one `extern` C function: enough to `dlopen`+`dlsym` and build the
/// runtime [`crate::native::cffi::Cffi`] at module init. The symbol address is resolved at runtime
/// (per-process), so it is deliberately absent here.
#[derive(Debug, Clone, PartialEq)]
pub struct CffiDef {
    pub lib: String,
    pub name: String,
    pub params: Vec<crate::native::cffi::CType>,
    pub ret: Option<crate::native::cffi::CType>,
    /// Declared with a trailing bare `...` (C varargs).
    pub c_variadic: bool,
}

impl Program {
    /// Map a module's stable id to its index in `modules` (for resolving import targets).
    pub fn module_index(&self, id: &ModuleId) -> Option<usize> {
        self.modules.iter().position(|m| &m.id == id)
    }

    /// Whether a [`crate::lexer::Span::file`] id belongs to a stdlib module. Scans for the same
    /// reason `file_path` does: `file` ids are DFS pre-order, `modules` is deps-first post-order.
    pub fn file_is_std(&self, file: u32) -> bool {
        file != 0 && self.modules.iter().any(|m| m.file == file && m.std)
    }

    /// The source path a [`crate::lexer::Span::file`] id came from, or `None` for `0`
    /// (synthesized / standalone / not found).
    ///
    /// `file` ids are assigned in DFS pre-order (the resolver's one lex seam) while `modules` is
    /// deps-first post-order — the two orders disagree in any graph with more than one import — so
    /// this MUST scan rather than index by `file - 1`.
    pub fn file_path(&self, file: u32) -> Option<&std::path::Path> {
        if file == 0 {
            return None;
        }
        self.modules
            .iter()
            .find(|m| m.file == file)
            .map(|m| m.id.0.as_path())
    }

    /// Snapshot every `Span::file` id to its source path — the same table
    /// `vm::RunError::files` and `chezzi test`'s fault rendering both consume.
    pub fn file_table(&self) -> Vec<(u32, std::path::PathBuf)> {
        self.modules
            .iter()
            .map(|m| (m.file, m.id.0.clone()))
            .collect()
    }

    /// M19 memory-layout lever — (re)build `struct_names` (the dense `tid`→identity-key reverse index)
    /// from `structs`. Called once at program construction, AFTER every struct type is hoisted (tids
    /// are dense `0..structs.len()`, so a flat `Vec` placing each key at `def.tid` is gap-free).
    ///
    /// TICKET-262: `widths` is the checker's field-width table keyed by the same identity key;
    /// `struct_widths` is its `tid`-indexed copy, so the field-store check pays one vector index.
    pub fn rebuild_struct_names(&mut self, widths: &HashMap<String, Vec<Option<CType>>>) {
        let mut names: Vec<Box<str>> = vec![Box::from(""); self.structs.len()];
        let mut by_tid: Vec<Vec<Option<CType>>> = vec![Vec::new(); self.structs.len()];
        for (key, def) in &self.structs {
            if let Some(slot) = names.get_mut(def.tid as usize) {
                *slot = Box::from(key.as_str());
            }
            if let (Some(w), Some(slot)) = (widths.get(key), by_tid.get_mut(def.tid as usize)) {
                slot.clone_from(w);
            }
        }
        self.struct_names = names;
        self.struct_widths = by_tid;
    }
}
