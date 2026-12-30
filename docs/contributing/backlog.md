# Backlog: the one list of open work

Bugs, missing surface, open levers and declined ideas. [`PROGRESS.md`](../../PROGRESS.md) says what is scheduled next and
has the known bugs of the current work; nothing here is scheduled. Finished work is in git. Delete a line in the commit
that closes it, and update the reference chapter that owns the topic in the same commit.

Priority: **P1** first, **P2** next, **P3** later, **P4** nice to have. More open items, each in its own design:
[concurrency runtime](../design/concurrency-runtime.md), [std over `Fd`](../design/runtime-interface.md),
[value structs](../design/value-structs.md), [FFI and packages](../design/ffi-and-packaging.md).

## Open bugs

A closed `W<n>-<m>` id, here or in a code comment, is in git: `git log -S '<id>'`. `R1` to `R5` and `D1` to `D6` in a
comment on generics or carriers are the rules of a finished design: `git log -- docs/design/generics-and-carriers.md`.

- **W25-1 (P2, checker):** a protocol's default body cannot call a static requirement through `Self` (`Self.make()`: `no
  hidden type witness for 'Self'`). One default body is compiled for all types, so it does not know the type. Rust allows it.
- **W23-1 (P3, scheduler):** a wait with no sender hangs, where Go reports a deadlock, in two places: a `hash`/`eq` that runs in
  a map or set lookup, and an FFI callback. Pinned by the `Residual` kind of `tests/callback_park_grid.rs`.
- **W17-1 (P2, scheduler):** `benches/sched/rendezvous_pingpong.chz` has two speeds when it is not pinned to cores: 16% (T=0) and
  25% (T=4) slower than before TICKET-185. Accepted by the owner 2026-09-30; cause unknown.
- **W15-10 (P3, scheduler):** a seeded run at one worker does not always replay byte for byte: a nursery join or a `Shared` guard
  wait in a native callback, a job start, and a `recv` or `wait` in a callback on a busy box. The fixtures are in
  `tests/sched_seed/open/`. A fix ships only if unseeded runs pay nothing for it (owner, 2026-10-05).
- **W15-5 (P3, tests):** `regex_test.chz` and `nested_nursery_open_outer_body_test.chz` assert a wall-clock limit and can fail on a busy
  box. Fix: count the work.
- **W15-4 (P3, tests):** six examples print in an order that is free by contract, so `schedfuzz` skips them (`KNOWN_TARGETS`,
  `src/schedfuzz/mod.rs`). Nothing to fix.
- **W13-28 (P2, tests):** debug binary only: a rendezvous ping-pong started inside a spawned task has two speeds at
  `CHEZZI_THREADS=8`. Not re-measured since 2026-09.
- **W12-23 (P3, scheduler):** debug binary only: the 10k-fiber D3 program runs past 120 s at `CHEZZI_THREADS` = nproc while other
  builds use the box (0.3 s at 8 workers). The release binary takes 0.17 s beside 20 CPU hogs, and a 4-core `CPUQuota` did not
  stall it, so the trigger is contention on the whole box. Probable cause, not measured: a wait that spins instead of parking.
- **An outer `recover` misses a child's fault (P1, scheduler):** when a child of a `parallel` faults while the block's owner is
  inside another `recover`, the `recover` around the block is skipped and the program ends with the child's fault, at any worker
  count. Repro: `r := recover { parallel { spawn { time.sleep_ms(50); panic("child") }; q := recover { time.sleep_ms(500) } } }`
  (one statement per line). Without the inner `recover`, `r` is `!child`, as the [rule](../reference/concurrency/04-cancel.md) says.
- **`chezzi test`, daemons (P2):** a panic in a `defer` of a daemon that the end of its test cancels is lost, and the test passes. The
  same `defer` in a `parallel` child is reported. Repro: `fn bad() { defer panic("x") … time.sleep_ms(5000) }`, and a test that does
  `spawn bad()`, then `time.sleep_ms(50)`.
- **Wrong protocol in an overload error (P3, checker):** a `from` overload that returns `R!str` says `a fallible conversion is read`,
  not `is try_from`. `src/checker/from_overload.rs` takes the first protocol by name whose method returns a `T!`.
- **A default blamed on a parameter that nobody passed (P3, checker):** with `fn f[T](a: T, xs: List[T] = mkq(), k: int = 9)`,
  `f(1)` is `the default for 'xs' … but 'k' is supplied after it`. The literal default of `k` is filled at the call site, so it
  counts as supplied (`src/checker/expr.rs`).
- **W8-19 (P2, std):** no `path.abs` and no `path.rel`. Helpers for `T?` are declined.
- **`std.http` (P2):** `serve` has no limit on open connections.
- **`CHEZZI_GC_STRESS=1` (tests):** some files of `tests/chz` ran into the time limit in 2026-10. Not re-measured.
- **Raw key in an error (P3, checker):** a struct in an `extern` signature that is not C-marshallable is printed as
  `struct 'main::RR' is recursively defined`, not `struct 'RR'` (`src/checker/hoist.rs`); a few other defensive errors print the
  key too. Fix: wrap each in `bare_display(...)` (`crate::base::words`).

From the special-case audit, run again on 2026-12-29 ([rules](special-cases.md)):

- **U5 (P2):** `[1] < [1.5]` is `cannot compare List[int] and List[float]`, while `[1] == [1.0]` works (CPython: `True`).
- **U5 (P3):** `int? < int?` and `int!str < int!str` are type errors. Rust orders both.
- **U6 (P2):** `xs.extend({2})` and `",".join({"a"})` take only a `List`. CPython takes any iterable.
- **U6 (P3):** `for x in c` over a `ConcurrentList`, `ConcurrentMap` or `ConcurrentSet` is `cannot iterate over`.
- **U9 (P2):** a pattern cannot be `Self.A` (`found reserved keyword 'Self'`). Rust accepts it.
- **U9 (P3):** a `match` has no `bytes` literal pattern (`b"a": …` is a parse error). CPython has it.
- **U9 (P3):** a struct does not unpack outside `match` (`x, y := P(1, 2)` is `tuple pattern cannot match a value of type P`),
  although the owner allowed struct fields there.
- **U10 (P3):** a nested `fn` declared twice is accepted and the last one wins; at top level it is an error.
- **U10 (P3):** function kinds differ. A closure and a protocol signature take no default and no variadic; a nested `fn` takes no
  type parameters; an enum variant takes no named argument.
- **U13 (owner question):** `std := 1` beside `import std.math` is accepted, while `math := 1` is `'math' is already imported`.
  Intended?
- **Grammar (P3):** the parser accepts `enum E { A() }`, and `grammar.bnf` does not.
- **U16 (P3):** `remove` gives `V?` on a `Map`, `bool` on a `Set` and nothing on the concurrent collections. No collection has
  `clear`. `count` takes a function on a `List`, a text on a `str` and an item on a `Counter`.
- **Errors (P3):** each parse error is labelled `resolve error`. An unknown method called with a named argument gives a second,
  false error: `named arguments are only supported on functions, struct constructors, and struct methods`.

## Language

- `Set.map` and `Set.filter`.
- No `byte`/`u8` scalar and no `int32` or unsigned scalar: FFI widens at the boundary.
- No `tuple()` constructor, no `type()`/`typeof`.
- Docs: say in the operators chapter, where a reader sees it first, that int `/` and `%` truncate toward zero (`-7 / 2` is `-3`).
- Two-argument `min`, `max` and `clamp` stay free functions (`std/cmp.chz`).

## Tools

- No `chezzi repl` (large value for scripting), `chezzi fmt`, debugger or package registry (packages come from git).
- LSP: document symbols, code actions, and definition, references and rename for a field or method reached through a
  value receiver.
- Editor test support: a list of the tests in a file and a "run this test" action.

## Tests and oracles

- **Tests that must fail** (pytest `xfail`), tags, a random order of the tests in a file, a benchmark helper.
- **A watchdog thread for `--timeout`.** The deadline is checked at loop back-edges, the M:N checkpoint and each wait. A task in
  a blocking native call or in loop-free infinite recursion is not caught.
- `--max-heap` takes no k/m/g suffix, and `chezzi run` has neither `--max-heap` nor `--timeout`.
- **Move fault-path tests from Rust to Chezzi**: `r := recover: <expr>` gives `!e`. What stays in Rust: GC-stress rooting,
  checker `rejects`/`ok`, parser, lexer and bytecode internals, concurrency timing.
- **A Go paired-program oracle** for channels, `select`, close and backpressure. The other four oracles are built
  ([`bug-discovery.md`](bug-discovery.md)). Write each Go twin so that its outcome does not depend on the schedule; sort the
  lines where only the order can vary. Do not use it for nurseries, which Go does not have. Compare raw bytes, never decoded
  text: `from_utf8_lossy` turns `ff` and `fe` into the same text, so two different outputs would agree.
- **Gates against a missed site:** grid tests that loop over the enum's variants, not a written list; a count of tests on a
  user-facing name by string, and one of "mirrors" and "keep in sync" comments, which may only fall; a tree differential for the grammar (today `cargo test conformance`
  compares accept and reject only).
- **Ticket pipeline** (the owner fixes outside it for now): a gate that triage lists, by grep, each site that decides the fact; let the review and plan stages run `chezzi`; probe the neighbours of a
  fix on the merged release binary; let a stage that has not seen the fix write the family test.

## Standard library

Binary data follows the [binary-carrier standard](code-conventions.md#the-binary-carrier-standard). To add an item: write
the failing test in `tests/chz/stdlib/`, make the smallest change that passes it, and add a row to `owners.md` if a new
fact appears. A free function comes first; a method needs a `native struct` declaration and a VM arm.

| area | missing | priority |
|---|---|---|
| `std.fs` | `lock`/`try_lock`, `mmap` (both need handles) | P1 |
| `std.os` | `users`/`groups`, `umask`, `getrlimit` | P1 |
| `std.os` | raw argv and env bytes (the current map is lossy on purpose) | P2 |
| `std.net` | reverse DNS | P1 |
| `std.http` | TLS, keep-alive, chunked bodies; graceful stop of an accept loop, with a signal from a connection's handler to the acceptor | P1 |
| `std.compression` | zip, tar, streaming gzip | P1 |
| `std.crypto` | bcrypt, scrypt, HKDF, AES-GCM | P1 |
| `std.crypto`, `std.encoding` | an `md5` over bytes, URL-safe base64 over bytes; `BytesLike` in place of a function per type, also in `std.compression` | P3 |
| `std.datetime` | local wall clock to a zone, embedded tzdata for systems other than Linux | P1 |
| formats | TOML (first), YAML, MessagePack, CBOR: `std.codec`'s `Schema` types work with any `Source` and `Sink` | P2 |
| `std.json` | a streaming parser, JSON pointer and patch | P2 |
| checksums | `crc32`, `adler32`, `fnv` | P2 |
| `std.regex` | a compiled `Regex` handle, named groups | P2 |
| `std.log` | structured fields, handlers | P2 |
| `std.flag` | subcommands, required flags, a check for a flag declared twice | P2 |
| `std.collections` | `BitSet`, `RingBuffer[T]` (last N; `Channel(cap)` blocks instead of dropping), `SortedList[T]` | P2 |
| `std.collections` | `LRU[K, V]` (`memoize` has no limit), `Trie[K, V]`, `UnionFind` | P3 |
| `std.binary` | endian `to_int`/`from_int` | P2 |
| `std.binary` | `varint`/`zigzag`, `read_u8` to `read_u64`, `write_*` | P3 |
| `std.concurrency` | a `Task` arm in `wait`, `Task.run(f)` | P2 |
| `std.concurrency` | a bare `Lock`/`RwLock` for several values. Open owner question; recommendation: use `Shared` as the mutex, add `Lock` only when a program needs it | P3 |
| `std.concurrency.collection` | a stack, a deque, a priority queue, a bounded queue that drops | P3 |
| text | Unicode normalization, grapheme clusters, latin1 and utf16 codecs | P3 |
| numeric | statistics, decimals, `rand.choice`/`shuffle`/`uniform`/`gauss` | P3 |
| `std.collections` | `Matrix[T]` | P4 |
| terminal | colours, progress bars, TTY width | P4 |

**FFI** ([design](../design/ffi-and-packaging.md)): `str` struct fields, callbacks from another thread and VM re-entry, a Rust
`Box<dyn Any>` handle, a deallocator named by the user.

## Performance

Numbers: [`benchmarks.md`](benchmarks.md). The JIT contract: [`jit-abi.md`](../design/jit-abi.md).

### Rules for every lever

- A test that fails first and then passes; the suite green at both worker counts; a parity cell when an opcode's shape
  changes; a measurement in `benchmarks.md`.
- Keep the guards: budget charge, depth, GC safepoint. A skipped guard evicts a caller from compiled code or lets one
  fiber starve another.
- A deopt lands on the same op with the same entry stack, and both engines give the same bytes.
- An inlined body has no frame, so its deopt runs the whole call again. So it holds at most one field write, as the last op
  that can fail. A direct call has no such limit: its deopt keeps the callee's frame.
- **`lzcnt` on Haswell and Broadwell:** `lzcnt a, b` also waits for the old value of `b`, so the speed of
  `Lower::slot_addr` (`vm/jit_access.rs`) depends on the registers it gets. With the same instruction count, `struct` took
  277M or 362M cycles. Compare cycles too. The top bit from a float exponent does not wait, but costs `enum` 5.6% and
  `small_fn` 3.8%. Not tried: compute the address once for the reads of one local.

### JIT and VM

| lever | verdict |
|---|---|
| A loop over a `Range` value | 5M steps take 1.76 s, against 0.05 s for the literal `a..b` (2026-12-29): the literal is a counter loop, the value steps an iterator |
| Memory and time of an empty program | 23.5 MB, against 8.9 MB in 2026-07 and in Go; 21 ms on one CPU. Cause not measured. For std imports see `PROGRESS.md` |
| Arena for short-lived objects (Go, V8) | good fit: `str` builds many short strings; an arena per safepoint window removes the free of each object |
| Inline get and set for a `List[()]` and for a packed list's side table | open: each item calls the helper, 2 to 6 times slower than a word list. Numbers: [value structs](../design/value-structs.md) |
| Find a `str` map key inline | open: the string object has no fixed layout, so it calls the helper; its hash is cached |
| Loop optimizations: hoisting, unrolling | later. Writing a slot only on the way out of a loop would save about 8 points more on `loop` and 11 on `float`, with the risk of a stale slot |
| Tiered recompilation (HotSpot, V8) | maybe; no measurement |
| More superinstructions: `GetLocal+GetField`, compare + `AsBool`, load-store accumulator | candidates, interpreter only |
| A type-guard cache per op; load `lines[ip]` only on a fault; split the no-scheduler back-edge | candidates, interpreter only; only if a profile shows them |
| Shrink the code of `step` and `run_until` | candidate: +1.0% to +1.2% instructions on `fib`, `loop` and `primes` came from code placement alone (2026-11-20) |
| Control of code layout (alignment flags, PGO) | candidate: on Broadwell the hot VM code flips between two speeds after unrelated edits (`list` 2345M or 2450M cycles, tracked by `idq.mite_uops`) |
| `Obj` below 64 bytes | needs `MapData` and `SetData` boxed; measure first |
| `+` on strings, `split` | not benched; `join` already buffers |
| `CONTEXT_REDS`, and a budget per op or per back-edge | not tuned |
| Generational or incremental GC | low value: GC is at most about 11% of a bench. It needs write barriers in compiled code, so fix that contract first |
| Register VM | low value: dispatch is near its floor |

### Shared heap

- **Concurrent mark**: Go's hybrid write barrier (`src/runtime/mbarrier.go`: on `*slot = ptr`, shade the old `*slot`; if the
  current stack is grey, shade `ptr` too), mark workers and mark assists. The barrier goes in `Heap::write`, the sole write door
  (`src/vm/heap.rs`), and in each store to a channel queue, a `Shared` box or an `Atomic` cell. The core walk drops its guard
  between cores, so it needs a new proof or one lock across the walk. Done when the pause on a 1 GB heap is below a target the
  owner sets. Until then the limit is 100 ms on `benches/chz/many_list.chz` (`heap_stats_report_stw_pause`).
- **Race detection**: a `--race` mode with a vector clock per slot, as in TSan. Done when it finds the races in a seeded corpus.

## Declined

| idea | why |
|---|---|
| Tracing JIT (PyPy, LuaJIT) | its deopt points do not map to our per-op contract, and the same-bytes gate makes it expensive to test |
| Reference counting (CPython) | a write barrier on each slot write, beside a tracing GC that is cheap already |
| Frame pooling | frames already live in a `Vec` that keeps its capacity |
| A wait-for graph that reports a partial deadlock | a partial deadlock hangs, as in Go; `chezzi test --timeout` is the backstop (owner, 2026-11-17) |
| `ref T` / `Ref[T]` | a one-field `struct` in a task, `Shared[T]` across tasks |
| `cast[T](v: Any) -> T?` | no use case (owner: do not lean on `Any`). Only scalars, `str`, bare containers and named types would be sound |
| A blanket `into` from a `from`; free overloading of plain methods | one `from` per source type is picked by the argument's type; `x.into[T]()` names its target |
| Monomorphization, lifetimes, `::<>` | generics stay erased, with hidden witnesses |
| Implicit wrap of a plain value, a force-unwrap operator, `if v := x`, a `fail` keyword, `void`, a return type inferred from `return`s | `?x`, `else` that leaves, `return !e`, `()` |
| Defaults and named arguments on built-in methods | user functions, methods and constructors have them |
| `bignum`, `**`, `//` | non-goals |
| `WaitGroup`, `Cond`, `Barrier`, `Latch`, `sync.Pool`, `ConcurrentQueue` | `parallel` joins; `Channel`, `wait` and `Broadcast` cover the rest; no benchmark shows allocation pressure |
| Priority classes, restart and supervision, inline-body blocking `recv`, eager wake across nurseries | out of scope (BEAM) |
| A split of `Shared.update` | `update(f)` holds the guard while `f` runs, so do not wait there for a value that needs the same box (Go #13759). It stays: it is the only atomic read-modify-write. A `share` binding modifier with a lint is possible |
| `tee`, `LinkedList[T]`, `removeprefix`, a second name for `index_of` | iterate the list twice, or use the name that exists |
| A raw `syscall(number, …)` module | a number depends on the platform and is unsafe; std has typed wrappers, and `std.ffi` covers the rest |
| A module named `std.bytes` | it would hide the builtin type; the module is `std.binary` |
| `SIGCHLD` and `SIGPIPE` in `std.signal` | std uses them itself |
