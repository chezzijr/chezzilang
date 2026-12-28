# Chezzi progress tracker

Chezzi is a fast, statically typed scripting language with a Python feel, built by hand in Rust.

This file is the single source of truth for "what is next". It holds the current state only.
Finished work is in git (`git log`) and in this month's dated log.

## How to update this file

- Write each new dated entry at the top of `docs/history/progress/<YYYY-MM>.md` for the current
  month. Create the month file when the month starts. Newest entries go first.
- Change this file only when the phase, the focus, the next steps or the ledger count change.
- Keep this file at 300 lines or fewer. Delete a finished item; git keeps it.
- Re-derive the open-row count after every merge (see [Ledger](#ledger)).

## Where things stand

The language, the standard library, the scheduler and the JIT are in daily use, and all of them still
change. What each part does is in its own document:

| part | state | read |
|---|---|---|
| language | complete through M24: `{ }` blocks, `T?` / `T!E`, nominal protocols with default methods, a protocol that a built-in lists is a method of it (`xs.index(0)`), an override of a default runs through the protocol too, a protocol's type arguments inferred from the type's list in every position (2026-12-27), loops and list callbacks that read a collection live (2026-12-26), generics with local inference, `match`, closures, generators, macros and derives, packages | [`docs/reference/`](docs/reference/) |
| std | files, processes, signals, TCP/UDP/Unix sockets, HTTP client and server, JSON and `Schema`, crypto, compression, time zones, logging; every byte stream is an `io.Reader` or an `io.Writer` (2026-12-26) | `chezzi docs std`, `chezzi docs std.<module>` |
| concurrency | Go's model: one shared heap, an M:N scheduler, every wait parks its task, a deadlock ends the run, a cancel is a wake; `spawn` outside `parallel` is a daemon; `Executor` is plain Chezzi | [`docs/reference/concurrency/`](docs/reference/concurrency/) |
| engine | one bytecode VM, the engine of record. The JIT (Cranelift) is on by default since 2026-12-08; ABI revision 5 | [`docs/design/jit-abi.md`](docs/design/jit-abi.md) |
| tools | `chezzi check`, `test` and `docs`; an LSP with completion, rename and auto-import; Neovim files | [`docs/README.md`](docs/README.md) |

Test totals change with each ticket. Read the live counts from `cargo test` and
`chezzi test tests/chz`, not from prose.

**Rule: derive, don't mirror.** Each fact has one owner, and other code reads it. A fix deletes a
duplicate or adds a single source. See [`docs/contributing/lessons.md`](docs/contributing/lessons.md) §1. The
owner index is [`docs/contributing/owners.md`](docs/contributing/owners.md): it names the one owner of each
fact and lists each remaining copy as DUPLICATE.

## The JIT

The interpreter is the oracle: `tests/jit_parity.rs` runs both engines over `tests/chz` and the CPython
corpus, at the default worker count and at `CHEZZI_THREADS=2`, and the output must be the same bytes.
A JIT bug is fixed in the JIT, an interpreter bug in the interpreter. `CHEZZI_JIT=0` runs the interpreter on
a default build, and `--no-default-features` builds without the JIT.

- A proto is compiled when it is hot, and a running loop enters compiled code. An op with no lowering runs in the
  interpreter, then the frame goes back to compiled code. Only a generator is never compiled.
- On x86-64 a struct field, a list item, a module global, an enum payload and an `int` key of a map or a set are
  found with plain loads.
- A call of a small function or method runs as its body, with no frame (at most 24 ops, no call, no loop).
- In a loop, an `int` or `float` local of a known type keeps its plain number in a register, with no tag test.
- A new opcode ships with its JIT arm and a parity cell (`jit-abi.md` §10 and §11).
- Levers, landed and open: [`jit-optimizations.md`](docs/design/jit-optimizations.md). Numbers:
  [`benchmarks-jit.md`](docs/contributing/benchmarks-jit.md).

## What is next

Plans live in `~/.claude/plans/<name>/plan.md`, outside the repo.

1. **A public module for `Fd`** (no plan yet), with fds that a program brings from a C library; after it, stdin as an
   `Fd`. `File`, the sockets and `Child` are Chezzi code over `Fd` since 2026-12-27. The order of all moves:
   [`runtime-interface.md`](docs/design/runtime-interface.md) §5.
2. **Startup cost of std imports** (no plan yet). Every struct and protocol default of an imported native std module
   is checked and compiled, used or not: the skip rule (`resolver::unreached_std_fns`) covers functions of plain
   std modules only. The stream types made it worse. Instructions of a small program, 2026-12-26:

   | import | before the streams | now |
   |---|---:|---:|
   | none | 53 M | 54 M |
   | `std.io` | 63 M | 84 M |
   | `std.log` | 71 M | 91 M |
   | `std.net` | 83 M | 117 M |
   | `std.process` | 89 M | 126 M |
   | `std.http` | 110 M | 146 M |

   First step: let the rule cover structs, protocol defaults and native std modules. After that: cache the
   check and the compile of std (parsing is already done at build time, `crates/chezzi-native/build.rs`).
3. **Byte streams, the next parts** ([`stdlib-gaps.md`](docs/design/stdlib-gaps.md) §1.1): HTTP client upload and
   download bodies, gzip and hash streams, CSV rows, tar. Known limits of part 1:
   - `io.read_line()` hands its worker over on each call, 70 us at 28 workers. `io.stdin().lines()` takes a line that is
     in the buffer without that (`_buffered_line`); `read_line` can do the same.
   - `b.copy_to(b)` on one `Buffer`, and a file appended to itself, never end.
   - `limit(n)` trusts a user `Reader` that gives more than `n` bytes.
   - A broken stdout ends the program; `copy_to(io.stdout())` cannot give it as an error.
   - A line that is not UTF-8 in `BufReader.lines()` gives an error position inside `std.io` first.
4. **Grammar vs parser** (`owners.md` DUPLICATE): `cargo test conformance` compares accept and reject only.
5. **Wave 24 leftovers.** F3 Q4: a full module path hidden by a binder is judged in the checker alone. F8, the numeral
   grammar, waits for the owner's answers below. Report: `~/.claude/plans/2026-11-09-bug-hunt-w24/report.md`.
6. **U5 sibling gaps** (the rest of TICKET-265, builtin types and protocols).

### Known bugs

- **Two open `--max-heap` / `--timeout` bugs** (2026-12-26, both older than `7d335749`).
  - A child task's prints are missing from an `OVER-MEMORY` or `TIMED-OUT` report when the task that owns the
    `parallel` meets the halt. With `panic("boom")` in its place, the report shows them.
  - The run hangs when `--max-heap` trips while a `parallel` inside a `hash` method waits. The ignored test
    `a_halted_defer_join_never_runs_children_on_a_handed_over_stack` (`src/vm/tests/sched_wake.rs`) shows it.
- A job parked in a stuck `defer` after a nursery child fault, with a cut sleeping body, is not reported as a deadlock.
- A cancelled task whose `defer` waits on a socket that never fires hangs: a socket wait counts as awake (Go never
  reports a netpoll waiter as deadlocked either).
- `io.read_line` faults on invalid UTF-8 at EOF; it should give an error, as `b.decode()` does.
- `io.read_line` and `io.stdin().lines()` lose a stdin line that is not UTF-8: after the fault, `io.stdin().read_bytes(n)`
  gives the bytes after that line. `io.File` and `io.BufReader` keep it (2026-12-27).
- The native fn-value cache key `FnKey::Native(name, ptr)` (`src/vm/exec.rs`) has no module; `native_decl_defaults`
  (`src/base/builtin_method.rs`) returns `DeclDefaults::NONE` when a defaulted decl finds no row, where it should
  fail; `print(1, sep=1)` names "argument 2", not `sep`.
- `std.http`: a client that is slower than the read timeout can get "Connection reset by peer" and not the 408
  (2026-12-27). `_handle` (`std/http.chz`) closes the socket while client bytes are unread. The flaky test
  `a_silent_connection_times_out_and_the_loop_survives` below shows it.
- Nested closures in a generic constructor take 2^depth check time (2026-12-27, no protocol needed). With
  `struct D[T] { v: T }` and `fn f[T](p: D[fn(int) -> T]) -> int`, a nest of `f(D(fn(x: int): ...))` checks in 0.9 s at
  depth 12 and 3.3 s at depth 14 (debug build). A closure argument is read twice: a prepass, then at its slot
  (`infer_generic_arg_tys` and `check_generic_arg`, `src/checker/args.rs`). A `fn(int) -> P[T]` slot does not have it.

### Flaky tests

Rerun a test that fails on a busy box alone before you blame a branch, then add it here with its rate.
- `the_chz_suite_matches_at_the_default_worker_count` (`tests/jit_parity.rs`): one Chezzi test failed on the JIT side in
  1 of 15 runs (2026-12-27, debug build, load 15-25), on the branch that added `vm/birth.rs`. The gate did not print
  which one; it does now. Not known if the branch caused it: `main` was not sampled.
- `a_silent_connection_times_out_and_the_loop_survives` (`tests/chz/stdlib/http_server_test.chz`): "Connection reset by
  peer" in 1 `jit_parity` run (2026-12-27, two workers), 0 of 190 runs alone. The client's bytes arrive after the 50 ms
  budget ends and before the server closes, so the close resets the connection and the 408 is lost. A client that writes at
  50 ms gets the reset in about 93% of 600 requests, also on `cca0c2bb`.
- `listen_tries_every_resolved_address` (`tests/chz/stdlib/net_extended_test.chz`): "Address already in use" in 2 of 35
  rounds under load (2026-12-27), the same on `6173dbd6`. It frees a port and binds it again, and another process may
  take the port in between.

- `owner_fault_grid_every_op_owner_and_context` (`tests/owner_fault_grid.rs`): the cell `Wait+deadline/executor_job/plain`
  printed `after` in 1 gate run (2026-12-28, two more suites on the box). The fault comes at 50 ms and the timer at
  600 ms, so a stall of the process past both gives this: a `SIGSTOP` of 1 s does it in 25 of 25 runs, on `30323660`
  too. 0 of 900 runs without one.
- `read_timeout_returns_err` (`src/vm/golden_tests/net.rs`): `GOT:` where it wants `ERR:timeout`, in 117 of 140 runs, 2 or
  20 at a time (2026-12-28, `bb6a6b35`). `Socket.read` is Chezzi code now, and a unit test compiles each function at its
  first call, in a debug build. The 100 ms timer then comes after the server's close at 400 ms. 0 of 40 with
  `CHEZZI_JIT_HOT=1000`.
- `fresh_graph_cells_run` (`tests/crossing_fresh_graph_grid.rs`): the `GenFrame` program at one worker still ran after 60 s
  in 1 gate run (2026-12-28, load about 20). It takes 0.2 s, so this looks like a hang; the cause is not known. 0 of about
  7,000 runs of the program and 0 of 25 of the test since. It compiles nothing, so the JIT is not in it.

### Open questions for the owner

- `fn f(o: int?) -> int? { return o ?? None }` is a type error. Rust accepts `o.or(None)`. Accept it?
- `a: Any = 5` and `o: int? = ?5`: `a == o` is `false`. Keep it?
- Numerals (F8): accept `1e1_0`, as CPython, Rust and Go do (recommended)? Reject `json.decode[int]("1.0")`, as Go and
  serde do (recommended; it gives `1` now)? Keep `1.e5` a field access, as Rust does (recommended)?

### Owner decisions not yet implemented

- **U16: the `Extend` protocol is not declared yet** (2026-10-16). It goes in a std module, not the global namespace.

Standing owner decision (2026-11-02): `benches/sched/extern_abs` may run slower than base (5-14% measured, accepted for
that cell only); every other bench cell keeps the 10% gate.

## Ledger

[`docs/contributing/gaps.md`](docs/contributing/gaps.md) is a short ledger of open rows. Each row is
re-verified on the release binary. **13 open rows** today: W8-19, W13-28, W15-4, W15-5, W15-10,
W17-1, W23-1, W24-1, W24-2, W25-1, W25-2, W25-4, W25-5. All are P2/P3 or tracking rows.
`tests/gaps_ledger_count.rs` checks this count.
After each merge, re-derive it with `grep -c '^| \*\*W' docs/contributing/gaps.md`: a merge can
produce a wrong counter with no conflict marker. Closed rows are in git: `git log -S '<row id>'`.

Standing lessons from past waves:

- The mechanical oracles (panic-fuzz, CPython differential) find almost nothing. Findings come from
  hand-built programs, judged against a Go, Rust or CPython reference that you run.
- Sample a flaky rate (n >= 5 per side) before you make a causal claim.
- Read a closed row's prescription before you implement it again. Some filed fixes (W8-2, W8-7, W9-5)
  were measured wrong.

## Correctness bar

There is one engine. A test compares against a literal golden, never against a second run. Correctness
is judged against the owning ancestor: Go for concurrency, Python for scripting feel and the `Executor`
family, Rust for enums and errors. Run the reference program and cite its output. The standing detectors
of accidental divergence are the CPython differential (`src/difftest/`) and the two-worker-count run of
`tests/chz` (`tests/chezzi_threads_cli.rs`).

## Perf

Each perf change must preserve behaviour: a VM speedup that changes output, or that holds at one worker count
only, is a bug. Figures against CPython are in [`docs/contributing/benchmarks.md`](docs/contributing/benchmarks.md).

- **Landed in the interpreter (M19):** peephole and constant folding, superinstructions, the `invoke_value` clone kill,
  in-place call args, stringify into a buffer, global slots, `ConstStr` interning, the struct-field
  inline cache, FxHash, call-loop flattening, small-string optimization, the 8-byte pointer-tagged
  `Value`, the method-call inline cache, hot opcodes inlined in `run_until`, binop quickening and the
  4-way adaptive `CallMethod` cache.
- **Open:** the longest stop-the-world pause is bounded at 100 ms until concurrent mark (`heap_stats_report_stw_pause`,
  design: [`docs/design/go-shared-heap.md`](docs/design/go-shared-heap.md)).
- Ranked levers are in [`docs/design/roadmap.md`](docs/design/roadmap.md) §4.

To do a perf task:

1. Measure first: `cargo run --release -- run benches/run.chz`.
2. Land the change behind a correctness test that fails first and then passes.
3. Keep the suite green at both worker counts.
4. Measure again. Record the delta in `docs/contributing/benchmarks.md`.

Do not trust the expected payoff of a lever before you measure it. Several levers moved a different
bench than predicted.

## Later

- **M25, killable subprocesses** (design written 2026-08-12, not implemented). Cancellation is
  cooperative, so a task inside `process.cmd("sleep 5")` ignores a sibling fault, `os.exit` and
  `chezzi test --timeout=500` for about 5 s. The change applies to `std.process` only. Design:
  [`docs/design/killable-subprocess.md`](docs/design/killable-subprocess.md).
- **Bug discovery:** a cargo-fuzz parser target, Miri and sanitizers, proptest, metamorphic tests.
  Plan: [`docs/contributing/bug-discovery.md`](docs/contributing/bug-discovery.md).
- **Stdlib gaps:** the binary-carrier standard and the open surface list (sync primitives, data
  structures, compression, servers, serialization) are in
  [`docs/design/stdlib-gaps.md`](docs/design/stdlib-gaps.md), with suggested batches.
- **FFI:** callback trampolines are cached per closure identity/signature/thread (repeated calls
  reuse one; closures and captures stay rooted for the run); same-thread stored callbacks use
  `ffi.pin`/`ffi.unpin` (the pin table roots the closure; `unpin` poisons its process-lifetime
  trampoline; invoking after unpin or without an active same-thread extern door aborts loudly);
  callback params accept borrowed `str` (`const char*` copied into an owned Chezzi str for the call;
  NULL/non-UTF-8 is a callback fault), while callback returns stay scalar/`ptr`/void. The
  remaining surface is `str` struct fields, cross-thread callbacks / VM re-entry, pointer-deref
  builtins and a Rust userdata handle.
- Design and ergonomics backlog: [`docs/contributing/backlog.md`](docs/contributing/backlog.md).
- **Go `test/chan` ports:** 17 of 20 files are in `tests/chz/go/`; select3 has 15 of its 24 cases. Not ported: select5
  (a generator), perm (directional channels), select2's heap check.
- **`Set.map` / `Set.filter`.**

## Key links

| what | where |
|---|---|
| index of all docs | [`docs/README.md`](docs/README.md) |
| open-row ledger | [`docs/contributing/gaps.md`](docs/contributing/gaps.md) |
| owner of each fact | [`docs/contributing/owners.md`](docs/contributing/owners.md) |
| engineering lessons | [`docs/contributing/lessons.md`](docs/contributing/lessons.md) |
| roadmap and design proposals | [`docs/design/roadmap.md`](docs/design/roadmap.md) |
| this month's dated log | [`docs/history/progress/2026-12.md`](docs/history/progress/2026-12.md) |
