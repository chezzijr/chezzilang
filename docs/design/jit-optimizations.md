# JIT and VM optimization survey: what other engines do, what fits Chezzi

Analysis, 2026-12-09. The backlog that these levers feed is [roadmap.md §4](roadmap.md#4-optimizations-open-levers);
this page is the comparison and the fit verdict per lever. Live numbers are in
[benchmarks.md](../contributing/benchmarks.md). The JIT contract every lever must keep is
[jit-abi.md](jit-abi.md).

## 1. What Chezzi already does

| Technique | Where | Effect |
|---|---|---|
| 8-byte tagged `Value`, inline ints (63-bit), boxed floats | [jit-abi.md](jit-abi.md) §3 | no pointer chase for int arithmetic |
| Superinstructions (`GetLocal+GetLocal+binop`, `local⊕const`, `IncLocal`) | `peephole::try_fuse_tail` (`compiler/peephole.rs`) | fewer dispatches per source op |
| Adaptive specialization (per-site quicksand cell) | `q_arith`/`q_eq` (`vm/arith.rs`) | int fast path after the first run |
| Struct field inline cache (`tid` + index) | `get_field_value` (`vm/field_index.rs:37`) | one int compare replaces the name probe |
| 4-way method IC (shape + method id) | `MethodWay`, `METHOD_WAYS` (`vm/jit.rs:200`) | skips `method_entry`, arity, entry, effects |
| Resolved-callee cache per `Op::Call` site | `CallCache` (`vm/jit.rs:189`) | skips the heap walk and arity check |
| Static-callee opcode (`CallProto`) | `Op::CallProto` (`base/op.rs`) | no callee value, no `GetGlobal` load |
| Resumable budget yields (call chain, nested loop back-edge) | `jit_back_edge`, `try_run_jit` (`vm/jit.rs`) | no replay, no deopt storm |
| Cached string hash, sized strings | `ChzStr` (`vm/rvec.rs`) | map and interpolation cost |
| One JIT module per run, shared by every `Vm` | `SharedJit` (`vm/jit.rs`) | no per-task compile |

## 2. What other engines do that Chezzi does not

"Fit" is judged against our constraints: one engine (the interpreter is the implementation of
record), byte-identical output on both engines, deopt = resume at the failing op with its entry
stack, and a frozen ABI.

| Technique | Who uses it | Fit here | Why |
|---|---|---|---|
| **Method inlining / devirtualization behind a shape guard** | HotSpot C2, V8, PyPy | **now, measurement first** | receiver `tid` is stable, the method table is immutable per program, bodies are small and the effects gate already refuses printing or mutating callees. Today 4M method calls in `poly_method` each cross `host_method` + a Rust frame. How much of the ~150 ns is the frame, versus the guards, is unmeasured; the guards read `Vm` fields no compiled function can address today (no `Vm` offset is pinned), so a real win may need a narrow pinned guard-state struct. |
| **Shape-specialized field loads inside compiled code** | V8 hidden classes, SpiderMonkey | **later (ABI rev 3)** | the interpreter's field IC already computes `(tid, index)`, and heap slots never move (`vm/heap_slab.rs:1`), so a cached field address is viable. But `Obj` is `repr(Rust)` and `Struct`'s `Fields` is an inline-or-spill enum (`vm/heap.rs:34`), so no offset is guaranteed and no compiled load reads heap bytes today. Needs pinned offsets in the ABI first. |
| **Direct module-global load behind a generation guard** | CPython 3.11 `LOAD_GLOBAL` specialization | **later (ABI rev 3)** | `CallProto` removed 11.7% of `fib` by deleting a `GetGlobal` helper call, so the family pays. But `read_slot` walks `Obj::Module` into a boxed `ModuleData` (`vm/globals.rs:58`), the same repr problem as fields. |
| **Map probe / hash inlining** | PyPy | **now (listed)** | `map_str`/`map` still call a helper per get or set. Hash is already cached; the probe loop is the remaining cost. |
| **Arena allocation for short-lived objects** | Go, V8 | **now (listed)** | `str` builds many short-lived strings. An arena per safepoint window removes per-object free. |
| **Escape analysis + stack allocation** | HotSpot, V8, Go | **later** | every struct and list is heap-allocated. Real but needs dataflow plus GC-root awareness; a fresh, mutable, non-escaping struct is the only safe case. |
| **Unboxed float arithmetic** | V8 unboxed doubles, HotSpot | **later** | floats are always boxed (`jit-abi.md` §3). Needs an unboxed SSA double path and boxing on escape; touches the value representation. |
| **Loop optimizations (LICM, unrolling, strength reduction)** | HotSpot, V8 | **later** | our lowering is one block per straight-line run. Cranelift does local ones; cross-block needs loop IR we do not build. |
| **OSR / tiered recompilation** | HotSpot, V8 | **maybe** | a proto compiles once, all or nothing, on first call. Matters only for a long interpreted loop that turns hot mid-run. No measurement yet. |
| **Tracing JIT** | PyPy, LuaJIT | **no** | conflicts with the per-proto Cranelift module and the byte-identical-output gate; high cost and unpredictable deopt points. |
| **Reference counting** | CPython | **no** | we use a tracing GC with safepoints. RC would add a write barrier to every slot write. |
| **Generational GC** | HotSpot, V8 | **no (measured)** | full-heap STW already fits the benches; no bench moves on GC time (roadmap §4). |

## 3. The fits, in order

### 3.1 Method inlining (first)

Today one `CallMethod` site compiles to a call to `host_method` (`vm/jit.rs:1646`), which resolves
the shape, looks up the 4-way cache and enters `run_compiled` (Rust frame, budget charge, depth
guard, GC poll, slot fill) before the compiled body runs. For a two-op body (`self.s * self.s`)
that boundary is most of the cost.

Two levels:

1. **Guarded direct call.** At the site, load the receiver `tid`, compare it against each cached
   way, and call the body's compiled entry directly on a match. Miss deopts to `host_method`.
   Removes the helper and its frame, keeps the body a Cranelift function.
2. **True inline (splice).** Copy the body's IR into the caller. Cheaper still, but every op in the
   copied body needs a deopt map back to the callee frame, which our per-op "stack at op entry"
   contract makes real work.

Start with 1. It is the same shape as `CallProto` (already landed): a static target plus a guard.
The guards in `run_compiled` must still run (budget charge, depth, GC): the 2026-12-09
`poly_method` regression was exactly a guard being skipped on a path that stays compiled.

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
- **Speculative inlining that drops the effects gate.** A callee that prints or mutates reachable
  heap must never run inside a virtual frame: a deopt would replay it. That gate is not a
  performance knob.

## 5. Rules for every new lever

- Keep the guards: budget charge, depth, GC safepoint. Skipping one reintroduces the 2026-12-09
  class of bug (a caller evicted from compiled code, or a fiber starving a sibling).
- A deopt still lands on the same op with the same entry stack; both engines stay byte-identical.
- One failing-then-green test per lever, plus a parity cell when an opcode's shape changes.
- Measure pinned (`taskset -c 2`, `hyperfine -N --warmup 3 -r 10`), record in `benchmarks.md`.
