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
| A local of a known type in a loop: no tag test, its plain number in a register | `facts` (`vm/jit_facts.rs`), `vm/jit_plain.rs` | cycles: `float` -55%, `loop` -26%, `primes` -18% (2026-12-27) |
| Superinstructions (`GetLocal+GetLocal+binop`, `local⊕const`, `IncLocal`) | `peephole::try_fuse_tail` (`compiler/peephole.rs`) | fewer dispatches per source op |
| Adaptive specialization (per-site quicksand cell) | `q_arith`/`q_eq` (`vm/arith.rs`) | int fast path after the first run |
| Struct field inline cache (`tid` + index) | `get_field_value` (`vm/field_index.rs:37`) | one int compare replaces the name probe |
| 4-way method IC (shape + method id) | `MethodWay`, `METHOD_WAYS` (`vm/jit.rs:200`) | skips `method_entry`, arity, entry, effects |
| Resolved-callee cache per `Op::Call` site | `CallCache` (`vm/jit.rs:189`) | skips the heap walk and arity check |
| Static-callee opcode (`CallProto`) | `Op::CallProto` (`base/op.rs`) | no callee value, no `GetGlobal` load |
| Resumable call chains (spent budget, nested loop back-edge, nest cap, nested deopt) | `run_compiled` (`vm/jit_host.rs`), `jit_back_edge` (`vm/jit_poll.rs`), `try_run_jit` (`vm/jit.rs`) | no replay, no deopt storm |
| Compiled list callbacks without a frame (`map`, `filter`, `fold`, ...) | `Vm::run_callback` (`vm/jit_host.rs`), `hof_step` (`vm/list_hof.rs`) | `hof` 1.9x fewer instructions |
| One shared object per ASCII character | `CharTable` (`vm/char_table.rs`) | `for c in s`, `s[i]` and `chr` allocate nothing for ASCII |
| Cached string hash, sized strings | `ChzStr` (`vm/rvec.rs`) | map and interpolation cost |
| Run an op without a lowering in the interpreter, then go back into compiled code | `op_class`, `resume_points` (`vm/jit_ops.rs`) | one op no longer keeps a whole body interpreted |
| Compile only a hot proto; enter compiled code from a running loop | `Heat`, `jit_heat_loop` (`vm/jit_heat.rs`) | a start pays no compile for code that runs once |
| A call of a small function or method runs as its body | `inline_body` (`vm/jit_inline.rs`) | a call of `a + b`: 185 to 39 cycles per loop step, 29 written by hand (2026-12-27); a call that returns `T?`, read by `?`: 299 to 39 (2026-12-29) |
| Loop check without a call | `back_edge_poll` (`vm/jit_poll.rs`) | an empty loop step: 40 to 17 cycles |
| Struct fields, list items, module globals and enum payloads read with plain loads | `vm/jit_access.rs`, `vm/jit_layout.rs` | a field read adds 8 to 12 cycles (28 before), a list read 12 (95 before) |
| No heap object for an enum, struct or tuple that is only read near where it is made; `?` in compiled code | `virtual_objects` (`vm/jit_virtual.rs`) | cycles per loop step: `m.get(k) ?? 0` 258 to 116, a local struct 350 to 28, a tuple taken apart 636 to 41 (2026-12-28) |
| One JIT module per run, shared by every `Vm` | `SharedJit` (`vm/jit.rs`) | no per-task compile |

## 2. What other engines do that Chezzi does not

"Fit" is judged against our constraints: one engine (the interpreter is the implementation of
record), byte-identical output on both engines, deopt = resume at the failing op with its entry
stack, and a frozen ABI.

| Technique | Who uses it | Fit here | Why |
|---|---|---|---|
| **Inlining of small functions and methods** | HotSpot C2, V8, PyPy | **landed 2026-12-09 (methods), 2026-12-27 (functions, branches, one write), 2026-12-29 (bodies that return `T?` or `T!`)** | a function's callee is known at compile time, and a method's implementors are fixed per program (§3.1). |
| **Shape-specialized field loads inside compiled code** | V8 hidden classes, SpiderMonkey | **landed 2026-12-26** | a load behind a compare with the struct type id. The candidate types come from the program, not from a profile (§3.2). |
| **Direct module-global load behind a generation guard** | CPython 3.11 `LOAD_GLOBAL` specialization | **landed 2026-12-26** | the slot index is in the op, so it needs no generation guard, only a test for an uninitialised slot (§3.3). |
| **Map probe / hash inlining** | PyPy | **landed 2026-12-26 for `int` keys** | `vm/jit_map.rs`: a read, an overwrite and a membership test search the table inline. A `str` key still calls the helper: the string object has no fixed layout, and its hash is cached. |
| **Arena allocation for short-lived objects** | Go, V8 | **now (listed)** | `str` builds many short-lived strings. An arena per safepoint window removes per-object free. |
| **Escape analysis: no object for a value that never leaves** | PyPy, HotSpot, V8, Go | **landed 2026-12-28 for a value read near where it is made** | only while no safepoint can run, because the GC does not see a register; a deopt builds the object (`vm/jit_virtual.rs`). It takes each `m.get(k)` read at once, but few other sites ([`value-structs.md`](value-structs.md) §5). The result of an inlined function that returns `T?` or `T!` has no object since 2026-12-29. |
| **Unboxed float arithmetic** | V8 unboxed doubles, HotSpot | **landed 2026-12-27** | a float result has no word until something stores it, and a local that is always a float keeps its double in a register across a loop (`vm/jit_plain.rs`). Each write still encodes the word for the slot. |
| **Loop optimizations (LICM, unrolling, strength reduction)** | HotSpot, V8 | **later** | known number types cross blocks since 2026-12-27 (`vm/jit_facts.rs`); loads, checks and unrolling do not. Writing a slot only on the way out of a loop would save about 8 points more on `loop` and 11 on `float` (hand-made twins), for the risk of a stale slot. |
| **Tiered recompilation** | HotSpot, V8 | **maybe** | a proto compiles once, when it is hot (entering a running loop is done: `jit_heat.rs`). No measurement yet. |
| **Tracing JIT** | PyPy, LuaJIT | **no** | conflicts with the per-proto Cranelift module and the byte-identical-output gate; high cost and unpredictable deopt points. |
| **Reference counting** | CPython | **no** | we use a tracing GC with safepoints. RC would add a write barrier to every slot write. |
| **Generational GC** | HotSpot, V8 | **no (measured)** | full-heap STW fits the benches once the live bytes pace it (2026-12-26, `live_list`; roadmap §4). |

**A trap: `lzcnt` on Haswell and Broadwell.** The address of an object needs the top bit of its slot number
(`Lower::slot_addr`, `vm/jit_access.rs`). On these CPUs `lzcnt a, b` also waits for the old value of `b`, so the speed
depends on whether the register allocator gives it one register or two. Measured 2026-12-28 on `struct`, with the same
number of instructions: 15 of 16 with one register, 277M cycles; 2 of 16, 362M. So a JIT change that adds no instruction
can still cost 30%: compare cycles too. The top bit from a float exponent has no such wait, but costs `enum` 5.6% and
`small_fn` 3.8%. Not tried: compute the address once for reads of one local, which leaves fewer `lzcnt`.

## 3. The fits, in order

### 3.1 Inlining small functions and methods (landed 2026-12-09, 2026-12-27 and 2026-12-29)

A call to compiled code enters `run_compiled`: a Rust frame, the budget charge, the depth guard, the GC poll and the
slot fill. For a body of a few ops that is most of the cost. So a small body is lowered at the call, with no frame.
Which bodies qualify and what stays checked is in [jit-abi.md](jit-abi.md) §10 (`vm/jit_inline.rs`).

A failed check in the body runs the whole call again in the interpreter. That keeps every fault and stack trace
right with no frame to build, and it is why no op that can fail may follow a write.

Static call sites that qualify, over `std`, `examples`, `tests/chz` and `benches/chz` (each once; 4,744 calls of a
function, 14,223 of a method, most of them on built-in types; 33 files
of `tests/chz` that do not check as a program of their own are left out):

| the body has | function | method |
|---|---:|---:|
| a straight line | 320 | 115 |
| a branch, a `match` or a local | 284 | 79 |
| a last field write | 6 | 20 |

80% of the function calls that do not qualify have a call in their body. `the_inline_table`
(`vm/jit_inline_report.rs`) prints the count and the reasons.
The rule for `x.len()` (no struct or enum of the program has a `len`) refuses 54 sites more, 26 of them outside
`tests/chz` (2026-12-29).

### 3.2 Field, list and enum loads (landed 2026-12-26)

The layout was the only thing in the way: `Obj` had no fixed offsets. `#[repr(u8)]` on `Obj` and `Fields`
fixes them and keeps `Obj` at 40 bytes (`#[repr(C, u8)]` would make it 56). The offsets are measured
from real values when the module is made, so no number is copied from the Rust types.

The guard is a compare with the struct type id. The compiler takes every struct type that declares the field
name, as method inlining takes every implementor, so it needs no profile. More than 4 types keep the
helper. An enum payload of up to 3 values now lives in the object, so `Some(x)` is one allocation, not two.

Contract: [`jit-abi.md`](jit-abi.md) §6 and §10.

### 3.3 Module global loads (landed 2026-12-26)

The same loads through `Obj::Module` to the globals' block. An uninitialised global goes to the helper.

## 4. What not to copy, and why

- **Tracing JIT (PyPy, LuaJIT).** Trades the predictable per-proto module for traces that span
  calls, with deopt points we cannot map to our per-op contract without a second ABI. The
  byte-identical-output gate makes an unpredictable deopt model expensive to test.
- **Reference counting (CPython).** A write barrier on every slot write, against a tracing GC that
  already keeps pause off the benches.
- **Inlining a body that prints or changes data.** An inlined body has no frame, so its deopt goes back
  to the call op and runs the body again: only one field write, as the last op that can fail, is inlined. A direct call has no such
  limit (2026-12-25): its deopt keeps the callee's frame.

## 5. Rules for every new lever

- Keep the guards: budget charge, depth, GC safepoint. Skipping one reintroduces the 2026-12-09
  class of bug (a caller evicted from compiled code, or a fiber starving a sibling).
- A deopt still lands on the same op with the same entry stack; both engines stay byte-identical.
- One failing-then-green test per lever, plus a parity cell when an opcode's shape changes.
- Measure pinned (`taskset -c 2`, `hyperfine -N --warmup 3 -r 10`), record in `benchmarks.md`.
