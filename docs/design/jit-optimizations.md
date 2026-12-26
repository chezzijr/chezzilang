# JIT and VM optimization survey: what other engines do, what fits Chezzi

Analysis, 2026-12-09. The backlog that these levers feed is [roadmap.md §4](roadmap.md#4-optimizations-open-levers);
this page is the comparison and the fit verdict per lever. Live numbers are in
[benchmarks.md](../contributing/benchmarks.md). The JIT contract every lever must keep is
[jit-abi.md](jit-abi.md).

## 1. What Chezzi already does

| Technique | Where | Effect |
|---|---|---|
| 8-byte tagged `Value`, inline ints (63-bit) and most floats | [jit-abi.md](jit-abi.md) §5 | no heap object and no pointer chase for arithmetic |
| Native float `+ - * /`, unary `-` and compares | `lower_bin_words` (`vm/jit_float.rs`) | `float` 2095 to 231 ms (2026-12-25) |
| Superinstructions (`GetLocal+GetLocal+binop`, `local⊕const`, `IncLocal`) | `peephole::try_fuse_tail` (`compiler/peephole.rs`) | fewer dispatches per source op |
| Adaptive specialization (per-site quicksand cell) | `q_arith`/`q_eq` (`vm/arith.rs`) | int fast path after the first run |
| Struct field inline cache (`tid` + index) | `get_field_value` (`vm/field_index.rs:37`) | one int compare replaces the name probe |
| 4-way method IC (shape + method id) | `MethodWay`, `METHOD_WAYS` (`vm/jit.rs:200`) | skips `method_entry`, arity, entry, effects |
| Resolved-callee cache per `Op::Call` site | `CallCache` (`vm/jit.rs:189`) | skips the heap walk and arity check |
| Static-callee opcode (`CallProto`) | `Op::CallProto` (`base/op.rs`) | no callee value, no `GetGlobal` load |
| Resumable call chains (spent budget, nested loop back-edge, nest cap, nested deopt) | `run_compiled` (`vm/jit_host.rs`), `jit_back_edge`, `try_run_jit` (`vm/jit.rs`) | no replay, no deopt storm |
| Compiled list callbacks without a frame (`map`, `filter`, `fold`, ...) | `Vm::run_callback` (`vm/jit_host.rs`), `hof_step` (`vm/list_hof.rs`) | `hof` 1.9x fewer instructions |
| One shared object per ASCII character | `CharTable` (`vm/char_table.rs`) | `for c in s`, `s[i]` and `chr` allocate nothing for ASCII |
| Cached string hash, sized strings | `ChzStr` (`vm/rvec.rs`) | map and interpolation cost |
| Run an op without a lowering in the interpreter, then go back into compiled code | `op_class`, `resume_points` (`vm/jit_ops.rs`) | one op no longer keeps a whole body interpreted |
| Compile only a hot proto; enter compiled code from a running loop | `Heat`, `jit_heat_loop` (`vm/jit_heat.rs`) | a start pays no compile for code that runs once |
| One JIT module per run, shared by every `Vm` | `SharedJit` (`vm/jit.rs`) | no per-task compile |

## 2. What other engines do that Chezzi does not

"Fit" is judged against our constraints: one engine (the interpreter is the implementation of
record), byte-identical output on both engines, deopt = resume at the failing op with its entry
stack, and a frozen ABI.

| Technique | Who uses it | Fit here | Why |
|---|---|---|---|
| **Method inlining / devirtualization behind a shape guard** | HotSpot C2, V8, PyPy | **landed 2026-12-09** | receiver `tid` is stable, the method table is immutable per program, and an inlined body is small and pure. Spike first (pinned, 400k calls): guards 16 ns/call, dispatch work 7.5 ns, body entry/exit + result round-trip ≈35 ns removable (gate was 20 ns). Landed as true inline behind a pid compare: a lean dispatch helper keeps the arity, one-runner budget and GC guards; the body ops splice with a slot base derived from the receiver's stack index; any in-body guard truncates to the call's entry stack and deopts to the call op. `poly_method` 813 → 710 ms pinned (−13%). |
| **Shape-specialized field loads inside compiled code** | V8 hidden classes, SpiderMonkey | **later (ABI revision)** | the interpreter's field IC already computes `(tid, index)`, and heap slots never move (`vm/heap_slab.rs:1`), so a cached field address is viable. But `Obj` is `repr(Rust)` and `Struct`'s `Fields` is an inline-or-spill enum (`vm/heap.rs:34`), so no offset is guaranteed and no compiled load reads heap bytes today. Needs pinned offsets in the ABI first. |
| **Direct module-global load behind a generation guard** | CPython 3.11 `LOAD_GLOBAL` specialization | **later (ABI revision)** | `CallProto` removed 11.7% of `fib` by deleting a `GetGlobal` helper call, so the family pays. But `read_slot` walks `Obj::Module` into a boxed `ModuleData` (`vm/globals.rs:58`), the same repr problem as fields. |
| **Map probe / hash inlining** | PyPy | **now (listed)** | `map_str`/`map` still call a helper per get or set. Hash is already cached; the probe loop is the remaining cost. |
| **Arena allocation for short-lived objects** | Go, V8 | **now (listed)** | `str` builds many short-lived strings. An arena per safepoint window removes per-object free. |
| **Escape analysis + stack allocation** | HotSpot, V8, Go | **later** | every struct and list is heap-allocated. Real but needs dataflow plus GC-root awareness; a fresh, mutable, non-escaping struct is the only safe case. |
| **Unboxed float arithmetic** | V8 unboxed doubles, HotSpot | **later** | each op decodes and encodes the value word (`vm/jit_float.rs`, 2026-12-25). Keeping a double in SSA across ops would remove that. Measure first. |
| **Loop optimizations (LICM, unrolling, strength reduction)** | HotSpot, V8 | **later** | our lowering is one block per straight-line run. Cranelift does local ones; cross-block needs loop IR we do not build. |
| **Tiered recompilation** | HotSpot, V8 | **maybe** | a proto compiles once, when it is hot (entering a running loop is done: `jit_heat.rs`). No measurement yet. |
| **Tracing JIT** | PyPy, LuaJIT | **no** | conflicts with the per-proto Cranelift module and the byte-identical-output gate; high cost and unpredictable deopt points. |
| **Reference counting** | CPython | **no** | we use a tracing GC with safepoints. RC would add a write barrier to every slot write. |
| **Generational GC** | HotSpot, V8 | **no (measured)** | full-heap STW fits the benches once the live bytes pace it (2026-12-26, `live_list`; roadmap §4). |

## 3. The fits, in order

### 3.1 Method inlining (first, landed 2026-12-09)

A `CallMethod` site used to compile to a call to `host_method`, which resolves the shape, looks up
the 4-way cache and enters `run_compiled` (Rust frame, budget charge, depth guard, GC poll, slot
fill) before the compiled body runs. For a two-op body (`self.s * self.s`) that boundary is most
of the cost.

Landed as **true inline (splice)**, skipping the guarded-direct-call level: the measurement said
a direct call keeps a second finish-the-result helper, while splicing needs no frame at all —
any failure deopts to the `CallMethod` op, which the interpreter re-runs. The implementor set is
static (the method table is immutable per program): every distinct proto behind the method id
over the struct/enum rows, capped at four, behind a runtime pid compare. Eligibility is strict
(no larger than eight ops through the first `Return`, `n_slots == arity`, no call, jump, store or
print), so recursion cannot bypass the depth guard and no callee frame is charged.

The observable guards still run once per call, in a lean dispatch helper: exact arity, the
one-runner budget charge (a spent budget yields parked at the call ip, and the caller re-enters
compiled there), and the GC poll. The guards in `run_compiled` that belong to a callee frame
(`jit_nest`, `call_depth`) do not run, because no frame exists. The 2026-12-09 `poly_method`
regression was exactly a guard being skipped on a path that stays compiled; the budget test
(`a_spent_budget_yields_at_an_inlined_call`) pins this one.

### 3.2 Field loads in compiled code (needs an ABI revision)

`Op::GetField`/`Op::SetField` call a helper that reaches the interpreter's `get_field_value`, which
already caches `(tid, index)` per site (`vm/field_index.rs:37`). Heap slots never move once
allocated (`vm/heap_slab.rs:1`), so the address of a field cell is stable while the object lives.

What blocks a compiled direct load is layout, not stability: `Obj` is `repr(Rust)` and
`Struct.fields` is an inline-or-spill enum (`vm/heap.rs:34`), so the `tid` word and the field cell
have no machine-guaranteed offset. `Obj` (or at least the struct payload) must get a pinned layout
in the ABI, with a static assert per variant, before compiled code may read it. That is a revision,
not a micro-optimization.

### 3.3 Module global loads (same prerequisite)

`Op::GetGlobalSlot` calls `host_get_global` → `read_slot` → `Obj::Module` → boxed `ModuleData`
(`vm/globals.rs:58`). The slot index already rides in the op, so the missing piece is again a pinned
`Obj::Module`/`ModuleData` layout and a guard that the namespace has not moved.

## 4. What not to copy, and why

- **Tracing JIT (PyPy, LuaJIT).** Trades the predictable per-proto module for traces that span
  calls, with deopt points we cannot map to our per-op contract without a second ABI. The
  byte-identical-output gate makes an unpredictable deopt model expensive to test.
- **Reference counting (CPython).** A write barrier on every slot write, against a tracing GC that
  already keeps pause off the benches.
- **Inlining a body that prints or changes data.** An inlined body has no frame, so its deopt goes back
  to the call op and runs the body again: only a pure body is inlined. A direct call has no such
  limit (2026-12-25): its deopt keeps the callee's frame.

## 5. Rules for every new lever

- Keep the guards: budget charge, depth, GC safepoint. Skipping one reintroduces the 2026-12-09
  class of bug (a caller evicted from compiled code, or a fiber starving a sibling).
- A deopt still lands on the same op with the same entry stack; both engines stay byte-identical.
- One failing-then-green test per lever, plus a parity cell when an opcode's shape changes.
- Measure pinned (`taskset -c 2`, `hyperfine -N --warmup 3 -r 10`), record in `benchmarks.md`.
