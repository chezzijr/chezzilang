# Design: Value structs + escape analysis (memory/perf milestone)

**Status: stage 0 is counted and its decision is built (§5, 2026-12-28); the rest is a proposal, not started.** Decision support: read it to
decide whether this is worth a milestone. Related: the memory levers in [`backlog.md`](../contributing/backlog.md#performance),
the memory campaign in [`benchmarks.md`](../contributing/benchmarks.md), and the explicit-type
alternative [the packed-storage proposal below](#proposal-packed-data-and-numeric-kernels).

**Summary.** Four merged memory levers (box `Module`, inline `fields`, mark → bitset, drop
`Struct.name`) cut struct-heavy RSS by 55% (327 → 149 MB on `many_struct`); the Go gap is 2.2× (was
4.9×). The remaining ~128 MB is live struct data: 2M structs, each in its own 64 B GC `Slot`,
referenced by a `GcRef`. Go stores `[]P{x,y}` inline (2M × 16 B, no per-element objects). Closing the
gap means letting some structs live **unboxed** (on the stack or inline in their container). That is
sound only where no code observes the struct's reference identity, and **escape/alias analysis**
decides where. So the milestone has two parts: the analysis and the representation it unlocks. It is
soundness-critical (a wrong answer is a use-after-free) and touches the checker, compiler, VM value
model, GC and the task boundary.

## 1. The problem, measured

`benches/chz/many_struct.chz` builds `List[P]` with 2M `P{x:int, y:int}`. At 149 MB RSS (Go: 67 MB):

| component | size | note |
|---|---|---|
| `Slot` array | 2M × 64 B ≈ **128 MB** | one boxed `Obj::Struct` per element: the floor |
| outer `List` `Vec<Value>` | 2M × 8 B ≈ 16 MB | `GcRef`s to the slots |
| GC headroom / allocator | remainder | |

The shipped levers shrank per-object overhead. They cannot remove the object. Only a representation
change (struct bytes inline in the container) removes it.

## 2. Why this is an optimization, not a language change

Chezzi structs are reference types:

```
a := P(1); b := a; b.x = 42        # a.x is now 42   (assignment aliases)
fn bump(q: P): q.x = 99            # bump(c) mutates the caller's c
y := xs[0]; y.x = 7                # xs[0].x is now 7 (list holds shared refs)
```

So an unboxed representation must be transparent. Use it only where the value does not escape and is
not aliased in a way that outlives or shares its storage. Elsewhere the struct stays boxed.

## 3. The two parts

### 3a. Escape analysis

A new pass after the checker has types (`src/checker/`, feeding `src/compiler/`) classifies each
struct-producing site as **non-escaping** (may be unboxed) or **escaping/unknown** (boxed, the
default). A value escapes if it is:

1. returned from the function;
2. stored into a heap object: a `List`/`Map`/`Set`, another struct's field, an escaping tuple, a
   `Channel`, a `Shared` or cell;
3. captured by a closure that escapes (capture is by reference);
4. handed to another task (`spawn`/`Channel`/`Shared`: by handle since the shared heap, so the task
   holds the same object);
5. aliased out: bound to another name, or read out of a container and mutated so that the mutation
   is shared with a longer-lived binding.

**When unsure, escapes.** A false "escapes" only loses an optimization; a false "does not escape" is
a use-after-free. The analysis and the codegen must never disagree about who is boxed (the
checker-superset-of-compiler class in [`lessons.md`](../contributing/lessons.md)).

### 3b. Unboxed representation

- **(i) Frame-local arena** for a struct created and consumed in one function. Bump-allocate per
  frame; drop on return; the GC never sees it. Mostly a perf win (no alloc, trace or free).
- **(ii) Inline-in-container** for `List[P]` (and `Map`/`Set` values) whose elements do not escape
  one by one. The container stores struct bytes in a typed fixed-stride buffer and knows its element
  `tid`. `xs[i]` must return a **view**, not a copy, to keep mutation semantics. This is the memory
  win that closes the Go gap.

A `Value` is an 8 B tagged word (`src/vm/value.rs`); an unboxed struct is `n` words. Options: a fat
handle (base + tid) into an arena or inline store, or a typed container backing (`Vec<u8>` strided by
the field layout). The second mirrors Go's `[]P` and is the target for (ii).

## 4. The soundness surface

- **GC tracing.** An inline struct is not a `GcRef`; the container must trace its fields.
  `children()` (`src/vm/heap.rs`) gets a case for typed containers. A missed trace collects a live
  object. Gate: the `*_gc_stress` tests (`src/vm/gc_tests.rs`).
- **Tasks.** The frame arena is thread-local. Rule 4 forbids unboxing anything another task can
  reach; the analysis must not under-approximate what reaches it.
- **Mutation through a view.** `y := xs[0]; y.x = 7` must mutate `xs[0]`. When `y` escapes, `xs` must
  fall back to boxed, or the view dangles. This is why (ii) is stage 3.
- **Observable behaviour is fixed.** Goldens and `tests/chz` stay byte-identical at both worker
  counts. The representation must not leak into Display, `==`, iteration order or hash.
- **`match` / destructuring** binds fields without a boxed object, or boxes on demand.

## 5. Staged rollout

Each stage lands with failing-then-green tests and gc-stress, and is measured against the
`many_struct`/`many_map` baseline. Each stage can ship alone.

- **Stage 0: analysis only.** Emit the classification as metadata; change nothing. Count how many
  corpus struct sites are non-escaping. If few qualify, stop.
  **Counted at run time (2026-12-28): many enums qualify, fewer structs do.** A counter in the interpreter followed
  every object of 33 benches and 224 examples (`main` a2a38236, `CHEZZI_JIT=0`, one worker):

  | what happens to the object | enum, benches | enum, examples | struct, benches | struct, examples |
  |---|---:|---:|---:|---:|
  | only read where it was made | 31% | 38% | 11% | 18% |
  | passed to a function, never stored | 62% | 4% | 0% | 9% |
  | returned, then only read | 7% | 38% | 0% | 12% |
  | objects | 14.5 M | 4,496 | 3.6 M | 1,018 |

  The rest is stored, compared, printed or given to a native function. These are upper bounds: a compiler must prove
  each case. The examples are small, and two echo servers make about half of their enums; with each program counted
  equally, 63% of the enums and 38% of the structs of the examples fall in the three rows. `examples/concurrency/primes_parallel.chz`
  ran out of time and is not in the table. In compiled code a loop step with one such object took 160-350 cycles
  (620 for `m.get(k)` with a missing key), and 52 or less without it. A `?` or a tuple took 580-760: it also left
  compiled code. The older count (2026-12-27: 29 of 2,652 constructor calls, 1.1%) was a text scan: it left out
  enums, and a call site in a hot loop counted once.
  **Decision (2026-12-28), built the same day:** the JIT makes no object for an enum, struct or tuple that is only
  read near where it was made ([`jit-abi.md`](jit-abi.md) §10). It is fast where it applies, and it applies at few
  places. Sites that need no object now, of all such sites in `std`, `examples` and `benches/chz` (without
  `virtual_obj`, the bench written for this): `m.get(k)` read at once 23 of 23, enum 3 of 1,137, struct 3 of 662,
  tuple 5 of 76. The JIT refuses an object that is stored, passed, returned, or alive across a call or a loop step,
  and most sites do one of these. Since 2026-12-29 the result of an inlined function that returns `T?` or `T!` has no
  object either: 24 call sites (20 in the examples, 4 in the bench written for it, none in `std`). It does not reach the
  38% "returned" enums of the table: 1,162 of those 1,712 come from the two echo servers, whose functions are too big to
  inline. Stages 1-3 below stay unbuilt: they are about structs that live longer or sit in a container.
- **Stage 1: frame arena (3b-i).** Smallest blast radius; perf plus some memory.
- **Stage 2: inline `List[P]`, read-mostly (3b-ii).** Lists whose elements are never aliased out and
  mutated; copy-on-read where safe, boxed `List` otherwise.
- **Stage 3: mutable views + `Map`/`Set` values.** Highest risk; only if stages 1-2 justify it.

## 6. Risks and kill criteria

- **Soundness.** A wrong "non-escaping" corrupts the heap, likely intermittently and only under M:N.
  Gate: `*_gc_stress`, the two-worker-count suite, and an adversarial corpus with one test per escape
  route. Work in small reviewed deltas with an adversarial review per delta, not one autonomous run.
- **Complexity.** Every struct op (field get/set, dispatch, `==`, hash, Display, `match`)
  must handle boxed and unboxed, or box on demand. Kill criterion: stop if Stage 0 shows the analysis
  rarely fires.
- **Determinism.** A behaviour that changes with the worker count is a bug.
- **Effort.** Multi-session. Stage 0 is a checker-grade pass; stages 1-3 each touch the value model
  and the GC.

## 7. Alternatives considered

- **8 B `Value`:** done (int-favoring pointer tag); it does not remove per-struct objects.
- **Compacting/generational GC:** no help; the 128 MB is live data, not garbage or fragmentation.
- **Shrink `Obj` below 64 B** (box `MapData`/`SetData`, narrow inline `Fields` 3 → 2): ~25% off the
  slot array (~32 MB), with map/set indirection and re-spilled 3-field structs. A partial step that
  keeps one object per struct.
- **OS memory return** (`shrink_to_fit` on sweep, `malloc_trim`/mimalloc): returns peak RSS for spiky
  programs; does not shrink live data. Cheap; can land alone.
- **An explicit packed collection:** the packed-storage proposal below proposes
  `PackedList[T]` with copy semantics, which needs no escape analysis.

## 8. Recommendation

Stage 0 is done, and the JIT makes no object for a value that is only read near where it was made (§5). The same
holds for the result of a small function that returns `T?` or `T!`. Both reach few sites, and neither helps structs in a
container, which is what stages 1-3 are about; nothing measured so far asks for them. So keep the 55% already won, land the
OS-return lever, and close the memory track: 2.2× Go on an all-structs benchmark is acceptable, and the single-object
benches sat near 1.0× Go then (an empty program is bigger now: `benchmarks.md`).

## 9. Explicit value and reference structs (owner preference, 2026-10-22)

**Status: idea, not started. The owner prefers this route over escape analysis (§3) as the
long-term model.** It is a language change, so it waits until after the JIT. The `PackedList[T]`
experiment in [the packed-storage proposal below](#proposal-packed-data-and-numeric-kernels) comes first, because it measures the gain
without a language change.

The program states which structs are values and which are references, so the compiler needs no
escape proof:

```chezzi
struct P {
    x: int
    y: int
}

xs: List[P] = []          # value elements: x, y stored inline, 16 B each
rs: List[*P] = []         # reference elements: one GC slot each, today's behaviour

a := P(1, 2)
b := a                    # value: b is a copy
b.x = 42                  # a.x is still 1
r := ref P(1, 2)          # reference (the spelling is open)
s := r
s.x = 42                  # r.x is 42, as today
```

### What it gives

| Gain | Source |
|---|---|
| Inline storage: 2M two-int structs in about 64 MB instead of 150 MB | packed-storage measurement below, Go `[]P` |
| No per-struct allocation or GC trace for value structs | one fewer object per element |
| Value fields in machine registers under the JIT | a value has no identity to keep |
| No unsafe proof: the program states the fact that §3a must prove | a wrong escape answer is a use-after-free |

### What it costs

1. **The meaning of `struct` changes.** Today `b := a; b.x = 42` changes `a`. Under a value
   default it does not, and an old program changes meaning without an error. A migration needs a
   checker pass that finds each aliasing site.
2. **Method receivers.** Go has value and pointer receivers, and the method set of `T` differs from
   that of `*T`. Chezzi needs one rule for which receiver a method takes and when a call copies.
3. **Interior pointers.** Go's `&xs[0]` points into a list buffer. The GC addresses whole slots
   (`GcRef` is a slot index, `src/vm/heap.rs`), and a `push` that grows the buffer leaves Go's
   pointer on the old array. The first version takes no `&` of an element or a field: a reference
   is made only by `ref T(...)` (or the chosen spelling), so it is always a whole slot.
4. **Mutation of an element.** `xs[0].x = 7` on a value list must write the element in place
   (Go allows it, the element is addressable), or the checker rejects it as a write to a
   temporary (the `PackedList` v1 rule). Pick one.
5. **Every struct operation** (field get and set, `==`, hash, Display, `match`) handles an inline value and a slot. The rule "the representation never shows in output"
   stays.
6. **A task shares a reference by handle**, as a struct is today and as Go shares a pointer: every task of a run
   uses one heap ([model](../reference/concurrency/01-model.md)).

### Two spellings to choose from

| Variant | Ancestor | Default | Marked form |
|---|---|---|---|
| A. Value by default, `*T` for a reference | Go | `struct P` is a value | `*P`, made by `ref P(...)` or `new` |
| B. Reference by default, a keyword for a value | Swift and C# `struct` vs `class` | `struct P` stays a reference | `value struct P` |

Variant B breaks no existing program. Variant A follows Go, the concurrency ancestor, but changes
every struct. The owner decides after the `PackedList` measurement.

### Order

1. The JIT ships first: the VM dispatch cost (`packed-storage` below, 0.79 s against Go's 0.04 s for an
   int loop with no structs) is larger than the layout cost.
2. Run the `PackedList[T]` experiment and record RSS, build time and scan time.
3. If the gain holds on scans as well as on builds, pick variant A or B and write its full rules
   (receivers, element mutation, `==`, generic `T` that may be a value or a reference).

## Proposal: packed data and numeric kernels

**Status: proposal, not started.** An additive experiment: it does not change `struct` or `List[T]` semantics. The general escape-analysis alternative is [the value-structs proposal above](#design-value-structs--escape-analysis-memoryperf-milestone). The owner prefers explicit value and reference structs ([§9 above](#9-explicit-value-and-reference-structs-owner-preference-2026-10-22)) as the long-term model; this experiment measures the gain first.

## Goal

Measure whether storing small struct fields inline improves memory use and sequential processing enough to justify a language feature. Today `List[P]` stores 8-byte handles to separately allocated 64-byte GC slots. The existing two-million-point benchmark uses about 149 MB, versus 67 MB for Go's inline slice of points ([`benchmarks.md`](../contributing/benchmarks.md)).

A local three-run probe of the installed release binary (2026-09-28, process startup included) shows why layout alone is not a complete speed plan:

| Workload | Go median | Chezzi median | Go peak RSS | Chezzi peak RSS |
| --- | ---: | ---: | ---: | ---: |
| Build two million two-int structs, print length | 0.070 s | 0.858 s | 64.0 MB | 150.2 MB |
| Push and sum two million ints | 0.040 s | 0.788 s | 44.7 MB | 39.3 MB |

These are small microbenchmarks on one machine, not an application-level ranking. The struct case shows the allocation and live-object cost; the int case has compact storage already and still spends much more time executing the element loop in the VM. Reproduce with `benches/chz/many_struct.chz`, `benches/chz/list.chz`, and their `benches/go/` twins.

## First experiment: `PackedList[T]`

`PackedList[T]` is a growable sequence whose elements are **copies**, not shared struct objects. It is deliberately a distinct type because Chezzi's ordinary structs are references: `p := xs[0]; p.x = 1` must still mutate an ordinary `List` element, but must not mutate a packed element.

For v1, `T` must be a concrete user struct whose fields are all `int`, `float`, or `bool`. Nested structs, `Any`, protocol values, lists, strings, and reference fields are excluded from this experiment. Empty construction names the type: `PackedList[Point]()`. The checker rejects an ineligible layout at construction.

```chezzi
struct Point {
    x: int
    y: int
}

points := PackedList[Point]()
p := Point(1, 2)
points.push(p)                 # copy x and y into packed storage
p.x = 9                       # points[0].x remains 1
q := points[0]                # detached Point copy
q.y = 8                       # points[0].y remains 2
points[0] = q                # replace the packed element
```

V1 operations: `len`, `push`, `pop -> T?`, indexed read and replacement, and iteration. Reads and `pop` materialize a fresh ordinary `T`; insertion and replacement copy its fields. `points[i].x = ...` is rejected by the checker because it would mutate a temporary; read, modify, and assign back instead. An ordinary `List[T]` does not convert implicitly to or from `PackedList[T]`.

The compiler must carry the concrete `T` layout to construction; generic type arguments are currently erased. The VM stores a struct type ID, length, and a growable fixed-stride field buffer. A two-int `Point` takes 16 bytes per element in that buffer, with no per-element GC slot. The v1 scalar-only payload needs no GC child tracing. At a task or channel boundary the sequence crosses by handle, as every value does ([`01-model.md`](../reference/concurrency/01-model.md)).

This first experiment targets **memory and allocation count**. Its indexed reads allocate a detached struct, so a loop that reads every element may be slower. That outcome should be measured honestly rather than hidden by a custom benchmark that only appends and counts.

## Storage by element type: `List` and `Channel` (built 2026-12-30)

A `List` picks how it stores its items from the items themselves, and changes when one does not fit (`src/vm/items.rs`, the layouts
in [`jit-abi.md`](jit-abi.md) §6). A set by index never moves the list: a value that does not fit goes to a side table. The buffer of a channel that got only `()` is a count (`Buffer` in `src/vm/core.rs`).
The compiler passes no type, so generic code gets the same storage. The language does not change.

Peak RSS of the whole process, 10 million items, release build (an empty program takes 23 MB):

| program | before | now | bytes per item |
| --- | ---: | ---: | ---: |
| `List[bool]`, pushed one by one | 156 MB | 49 MB | 1 |
| `List[()]` | 156 MB | 28 MB | 0 |
| `Channel[()]`, sent and not received | 106 MB | 28 MB | 0 |

A `List[int]` loop runs as many instructions as before (18.8 G against 18.9 G), and a sieve on a `List[bool]` takes 0.23 s
against 0.30 s. A push of a `bool` or a `()` takes about 9% longer.

Loops that got slower with the JIT on (accepted by the owner 2026-12-30). The first three call a helper for each item:

| loop | before | now |
| --- | ---: | ---: |
| `xs[i] = ()` in a `List[()]`, 100 million times | 0.70 s | 4.05 s |
| read `xs[i]` in a `List[()]` | 2.63 s | 5.64 s |
| fill a `List[Any]` that started with `false` or `()` by index, then read it | 0.7 s | 2.9 s |
| read and write `xs[i]` in a `List[bool]` | 1.64 s | 1.98 s |
| read `xs[i]` in a `List[bool]` | 0.95 s | 1.08 s |

The third one needs an element type that holds a bare `bool` or `()` and something else: `Any` or a protocol. A `T?` is not
packed. The list leaves the slow state when it grows, or on `remove`, `sort` or `reverse`.

A value with no data (`None`, `?()`, a variant with no payload, a struct with no fields) is one object per run, unless its type has
an `error()` method or writes its own `eq`: 3 million of them in a list take 60 MB, before 190 MB. Go does the same with `runtime.zerobase`.

Not built: `Map[K, ()]` with no value word. `Set[K]` is that table already (`src/vm/map_data.rs`), and 2 million int keys would save
about 16 MB for a second entry layout in the VM and in compiled code. A local, an argument, a return value and a struct field stay
one 8-byte word.

## Benchmarks and decision gate

Compare `List[Point]`, `PackedList[Point]`, and Go's `[]Point` at the same element count. Measure peak RSS, build time, sequential field sum, indexed updates, and mixed reads and writes. Check identical outputs before timing. Include a small input and a two-million-element input; run repeated release builds on the same machine. Add correctness tests for copy behavior, list growth, replacement, bounds, iteration, task crossing, and GC pressure.

If packed storage helps only the append-and-count case while slowing common scans, stop or redesign the read path. If it helps representative workloads, then decide whether to keep the explicit collection or consider Go-like value semantics for `struct`. Do not change the default meaning of `struct` solely on an RSS result.

## Where arena allocation fits

A frame arena can reduce allocation and GC work for temporary structs whose references never escape a call. It does not remove the per-element slots in `many_struct`: those objects live in a list after their constructors return. Measure a temporary-struct workload separately; do not credit an arena with the packed-list benchmark's expected memory gain. The more general escape-analysis and inline-container design is in [the value-structs proposal above](#design-value-structs--escape-analysis-memoryperf-milestone).

## SIMD comes after dense numeric storage

The interpreter executes Chezzi loops one value at a time. A SIMD syntax or vector lane type would not make boxed, indirect data contiguous. First provide dense numeric storage and a few whole-buffer operations such as elementwise addition, dot product, and reduction. Implement scalar kernels first; benchmark optimized Rust kernels and platform-specific dispatch only where measurements justify it.

As a small control, replacing the user loop in `benches/chz/list.chz` with the existing `xs.sum()` while keeping construction identical cut the local three-run median from 0.779 s to 0.381 s. This is a whole-buffer operation without a new SIMD language feature; it shows that avoiding per-element interpreter dispatch already matters.

Keep observable behavior stable: integer overflow must still fault, and floating-point reductions must keep a defined order unless an explicitly named fast operation permits reassociation. Keep a scalar fallback for unsupported CPUs and short buffers. Revisit a user-facing SIMD type only if users need operations that whole-buffer APIs cannot express.
