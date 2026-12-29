# Chezzi: open design ideas (not scheduled)

> **Status:** open ideas only. Nothing here is committed work.
> [`PROGRESS.md`](../../PROGRESS.md) is the source of truth for what is scheduled and done.
> Shipped sections are deleted; git keeps them. Section numbers below match the old `future.md`
> numbers, so old `future.md §N` references still find their topic.

| § | topic | state |
|---|---|---|
| [2b](#2b-oracle-layer-the-go-paired-programs-differential-not-built) | Go paired-programs differential | not built |
| [2d](#2d-deadlock-detection-closed) | deadlock detection | one global check shipped; wait-for graph declined |
| [3](#3-language-and-tooling-gaps) | REPL, formatter, closed ideas | open / closed |
| [3b](#3b-test-system-follow-ups) | subtests, skip/xfail, timeout watchdog | open |
| [4](#4-optimizations-open-levers) | perf levers not yet landed | open |
| [5](#5-shared-heap-open-work) | concurrent mark, race detection | open |

---

## 2b. Oracle layer: the Go paired-programs differential (not built)

Chezzi has one engine, so every oracle compares it against a reference or a literal golden. Four oracle kinds exist and one is missing:

| bug class | oracle | state |
|---|---|---|
| sequential wrong result | CPython differential (`src/difftest/`, `tests/difftest.rs`, `src/bin/difffuzz`) | built |
| accidental schedule divergence | two worker counts over `tests/chz` (`tests/chezzi_threads_cli.rs`) | built |
| scheduler races, lost wakeups | seeded M:N (`CHEZZI_SCHED_SEED`, `src/bin/schedfuzz`) | built; limits in [`bug-discovery.md`](../contributing/bug-discovery.md) |
| task sharing and nursery semantics | hand-written known-answer tests (Go goldens in `tests/chz/spec/*_handle_test.chz` headers) | built |
| channel / `select` semantics | **Go paired programs** | **not built** |

**The open item.** Write each Go twin so that its outcome is deterministic under a nondeterministic
schedule. Sort the output lines where only the order can vary. Go's channels, `select`, close and
backpressure map almost 1:1 to `Channel[T]` and `wait`. Use this oracle only in that range: Go has
no equivalent for structured nurseries. Nothing in the repo generates or runs Go
programs today.

**Rule for the new oracle: compare raw bytes.** `String::from_utf8_lossy` is not injective (`ff` and
`fe` both decode to U+FFFD). A decoded compare can report agreement for two runs that wrote different
bytes to fd 1. Chezzi (`io.stdout().write_bytes`) and Go (`os.Stdout.Write`) can both emit non-UTF-8.
Capture `Vec<u8>`. Use the decoded text for display and text heuristics only, never for a verdict.

The seeded oracle does not replay byte-for-byte at T>=2, and at T=1 some wait kinds replay only at a
measured rate. The waits are listed in [`backlog.md`](../contributing/backlog.md) (W15-10).

---

## 2d. Deadlock detection (closed)

Shipped 2026-11-18 (plan `2026-11-17-checkdead`): one global check, Go's `checkdead`. A run-wide
count of the tasks that are not asleep reaches 0 while tasks are alive, and the run ends with
`deadlock: every task is blocked`, every task listed at its wait
([`concurrency-runtime.md`](concurrency-runtime.md#the-deadlock-check)). The per-nursery and
process-wide quiescence judges it replaced are deleted.

The wait-for graph proposed here (AND-OR knot detection, to report a **partial** deadlock) is
declined (owner, 2026-11-17): a partial deadlock hangs, as in Go, and `chezzi test --timeout` is
the backstop. Git keeps the proposal (`git log -S 'AND-OR'`).

---

## 3. Language and tooling gaps

The §3 scripting features all shipped (comprehensions, `Range` slicing, the iterator protocol,
generators, concat/merge, radix literals, `?.`/`??`, tuple `for`, by-reference capture, match guards
and range patterns, `std.os.exit`, stack traces, static protocol requirements, `From[S]`), plus
bodied protocol defaults: a type that lists the protocol inherits them, an override must keep the
signature, `Error.origin` is one, and the std set is `Sized.is_empty` and `Eq.ne`.

**Open:**

- **REPL.** Large value for scripting iteration. No `chezzi repl` subcommand exists.
- **Formatter.** No `chezzi fmt` subcommand exists.
- **Editor tooling** (`chezzi-lsp`; 2026-12-14: diagnostics, semantic tokens, hover, completion
  (members, import paths, `std.*`, bare names, auto-import), go-to-definition, document highlight, signature
  help, parameter-name inlay hints, find references, and rename). Still open: document symbols,
  code actions, and definition/references/rename for a field or method reached through
  a value receiver.

**Closed or declined (one line each; the reasoning is in the history record):**

| idea | verdict |
|---|---|
| `ref T` / `Ref[T]` | removed: scalar aliasing only; use a one-field `struct` in a task, `Shared[T]` across tasks |
| `cast[T](val: Any) -> T?` | no consumer: the owner ruled against leaning on `Any`. If it returns, only `cast[Scalar]`, `cast[str]`, a bare container kind and a named struct/enum are sound; a parameterized target needs runtime type tags |
| `Into` | done (2026-11-06): an instance `into(self) -> T` / `try_into(self) -> T!` per target, picked by `x.into[T]()` (bottom-up inference, so the target is written); no blanket `into` from a `from`; several owners of one conversion pair are allowed (no blanket impl). `Into[T]`/`TryInto[T]` are bounds too: the type lists the target it provides ([`03-semantics-and-conversions.md`](../reference/spec/03-semantics-and-conversions.md)) |
| `TryFrom` | done (2026-11-05): `try_from(x: S) -> Self!`, the fallible twin of `from`, as a bound `[T: TryFrom[S]]`; a `Self!` `from` cannot meet `From[S]`. `int`/`float` witness `From[bool]` and `TryFrom[str]` ([`03-semantics-and-conversions.md`](../reference/spec/03-semantics-and-conversions.md)) |
| multi-source `From` | done (2026-11-05): one static `from` overload per source type, picked by the argument's type ([`03-semantics-and-conversions.md`](../reference/spec/03-semantics-and-conversions.md)); since 2026-11-06 any parameterized protocol the declaring module sees keys overloads ([`08-protocol-hooks.md`](../reference/syntax/08-protocol-hooks.md#a-parameterized-protocol-keys-overloads)); free overloading of plain methods stays banned |

---

## 3b. Test system follow-ups

Shipped: nested and parallel tests, `skip` and `cleanup` (2026-12-29), FAIL vs ERROR, `--max-heap`, `--timeout`, `-k`/`--filter`, `--show-output`, `-q`/`-v`,
`--errors=json`, `--color`, `--fail-fast`. The user surface is in `chezzi test --help` and the
reference docs.

**Open:**

1. **Tests that must fail** (pytest `xfail`), tags, and a random order of the tests in a file.
2. **Editor support**: a list of the tests in a file and a "run this test" action.
3. **A watchdog thread for `--timeout`.** The deadline is checked only at loop back-edges and the M:N
   reds checkpoint. A test blocked in a native call (a blocking syscall, `Channel.recv` with no
   traffic) or in loop-free infinite recursion is not caught.
4. **Out of scope today:** k/m/g suffixes for `--max-heap`, and `chezzi run --max-heap` /
   `chezzi run --timeout`.
5. **Fault-path tests in Chezzi.** `r := recover: <expr>` yields `!e`, and
   `assert e.error().contains(...)` tests a fault without Rust. The Rust-only set for the
   `tests/chz/` migration is: GC-stress rooting, checker `rejects`/`ok`, parser/lexer/bytecode
   internals, and concurrency timing. Fault-path tests are a future migration cluster.

---

## 4. Optimizations: open levers

Live numbers are in [`benchmarks.md`](../contributing/benchmarks.md) (reproduce with
`benches/run.chz`). The landed M19 levers are listed in [`PROGRESS.md`](../../PROGRESS.md). The fit
verdict per unlanded lever (escape analysis,
floats kept in registers across ops, tracing JIT and why not; method inlining landed 2026-12-09, compiled field, list, global and
enum loads 2026-12-26) is [`jit-optimizations.md`](jit-optimizations.md).

**Discipline for every lever:** a failing-then-green correctness test, the suite green at both worker
counts, a measurement on `benches/run.chz`, and the delta recorded in `benchmarks.md`.

### Big (separate milestones)

| lever | notes |
|---|---|
| **Cranelift method-JIT** | the only path to match or beat CPython 3.14 on compute. Counter-triggered; JIT the hot protos. The gate is the **ABI** freeze, not a language freeze: opcode set, `Value`/`Obj` layout, calling convention and GC safepoints (DEC-301), frozen 2026-12-05 in [`jit-abi.md`](jit-abi.md) (revision 1). The spike (2026-12-05) is in `src/vm/jit.rs` behind `chezzi-vm`'s `jit` feature; the parity gate is `tests/jit_parity.rs`. **Owner decision 2026-12-07 (D3 reopened): the JIT is the CLI's default engine since 2026-12-08.** The parity gate is green; a default build pays +6.4 MB (17.6 → 24.0 MB) and the Cranelift build time, accepted for the 2.8× `fib` default (`204` against `577` ms). `--no-default-features` is the small interpreter build and `CHEZZI_JIT=0` the runtime escape. 6 of 11 benches compiled in wave 1 (`fib`, `loop`, `primes`, `struct`, `list`, `str`; 1.2-5.4×); wave 2 (2026-12-08) added maps (`map` 273→173 ms, `map_str` 440→281 ms), general method calls (`poly_method` 2490→1162 ms) and a per-call-site resolved-callee cache (`fib` ~8%, under its 10% target; `unique` 164→111 ms through its compiled push loop). The 2026-12-08 method path added one resolution per native method, a per-shape method-entry cache at each `CallMethod` site (`poly_method` 878→805 ms), a direct compiled map get (`map_str` 242→226 ms) and sized strings (`str` 187→177 ms); re-entering a deopted outer loop measured no gain. The 2026-12-09 compiled-call plan then made a spent one-runner budget yield the call chain in place (`CALL_YIELD`, materialized frames, no replay) and added the static-callee opcode `CallProto` (ABI revision 2): `fib` 294→134 ms pinned. One JIT module per run serves every `Vm` of the run (release: old JIT on 2.524±0.046 s, new JIT on 2.268±0.029 s, `CHEZZI_JIT=0` 2.252±0.031 s, 200k daemons at `CHEZZI_THREADS=1`). Small pure method bodies then inlined at the call site behind a pid compare (≤4 implementors, ≤8 ops, no call/jump/store; a dispatch helper keeps the arity, budget and GC guards, and any in-body guard truncates to the call and deopts there): `poly_method` 813→710 ms pinned, `fib` unchanged. Since 2026-12-25 only hot code is compiled, a running loop enters compiled code, and the interpreter runs an op without a lowering before the frame goes back in (only a generator is refused): `for_range` 1373→553 ms, `toplevel` 2036→588 ms, `str_scan` 1251→630 ms, `mixed_ops` 919→521 ms. Most floats now live in the value word (ABI revision 3) and float arithmetic is native: `float` 2095→231 ms. The interpreter remains the engine of record. Adaptive quickening (M19) already landed |
| **Register VM** | fewer ops, less stack traffic; a VM rewrite. Low ROI: dispatch is near the match floor |
| **Generational / incremental GC** | the GC is stop-the-world full-heap (goal: twice the live objects or the live bytes without string text, `HeapCore::record_live`). Cuts pause and rescan cost on allocation-heavy scripts. Low ROI: since 2026-12-26 a big live list is no longer rescanned per 256 objects (`live_list` 1142→173 ms), and GC is at most about 11% of the other benches |

### Interpreter (smaller)

| lever | state |
|---|---|
| more superinstructions: `GetLocal+GetField`, compare+`AsBool`, the load-store accumulator | candidates |
| general per-op type-guard cache | the only unlanded slice of arithmetic specialization; overlaps superinstructions |
| lazy `span` (load `proto_ref.lines[ip]` only on fault) | unshipped; revisit only if a profile shows it |
| split the `mn.is_some()` reduction-count branch and the cancel check off the no-scheduler back-edge | unshipped; same |
| call-site specialization for `Op::Call` | the resolved-callee cache landed 2026-12-08 (heap walk/arity/entry/effects skipped; `fib` ~8%, under its 10% target). A ceiling spike then removed the hit path's whole re-validation: **0.4%**, so the residual is the virtual frame (`gc_poll`, depth guard, slot fill, prologue) and the callee's `GetGlobal` load (`fib` 11.7%), not resolution. **Landed 2026-12-09:** the resumable call-chain yield (`fib` 294→153 ms, the budget deopt was ~48%) and `CallProto`, which drops the `GetGlobal` and the callee value (`fib` 153→134 ms; ABI revision 2) |
| frame pooling | rejected: frames already live in a capacity-reusing `Vec`; no per-call frame allocation |
| shrink the `step` / `run_until` codegen | candidate: `fib`, `loop`, `primes` +1.0% to +1.2% instructions since plan `2026-11-18-every-wait-parks` with no feature on their path; `step`'s frame 0x328 -> 0x348 bytes ([`benchmarks.md`](../contributing/benchmarks.md#every-wait-parks-2026-11-20)) |
| build-level code layout control (loop/function alignment flags, PGO) | candidate: on Broadwell the hot VM code flips between two speeds after unrelated edits (`list.chz` 2345M/2450M cycles, tracked by `idq.mite_uops`), so benches flip with it |

### Memory layout

| lever | state |
|---|---|
| **Shrink `Obj` below 64 B** | `Module` is boxed (88 → 64 B). Below 64 B needs `MapData`/`SetData` boxed too, but SSO sized strings to fill the inline `Obj`. A trade-off: measure first |
| value structs, packed storage | see [`value-structs.md`](value-structs.md) and [`value-structs.md`](value-structs.md) |

### Leads

- **Debug-build M:N stall when the pool covers every free core** (from W12-23). The 10k-fiber D3 program on the debug
  CLI finishes in 0.3 s at `CHEZZI_THREADS=8` and 1.0 s at 24, but runs past 120 s at 27/28 (= nproc)
  while other cargo builds share the box. The release binary takes 0.17 s at 28 beside 20 CPU hogs.
  Under a 4-core `CPUQuota` with 28 hogs the debug CLI did not stall (11.6-13.6 s), so the trigger is
  whole-box contention, not the quota. The probable cause is a wait that spins instead of parking
  (not measured). The test moved to a fixed pool of 8 in its own process; the engine is unchanged.

---

## 5. Shared heap: open work

Tasks share one heap since 2026-10-31 ([model](../reference/concurrency/01-model.md)). Two optional parts are not built.

| work | what | exit check |
|---|---|---|
| Concurrent mark | Go's hybrid write barrier in the VM's store paths, mark workers, mark assists | GC pause on a 1 GB heap below a target that the owner sets. Until then the stop limit is 100 ms on `benches/chz/many_list.chz` (`heap_stats_report_stw_pause`) |
| Race detection | a `--race` mode: a vector clock per slot, as in TSan | finds the races in a seeded test corpus |

Go's barrier (`src/runtime/mbarrier.go`): on `*slot = ptr`, shade the old `*slot`; if the current stack is grey, shade `ptr` too.
Two places need it: `Heap::write`, the sole write door (`src/vm/heap.rs`), and each store into a channel queue, a `Shared` box or
an `Atomic` cell. The core walk drops its guard between cores, so a concurrent mark needs a new proof for that walk, or one lock
across it.
