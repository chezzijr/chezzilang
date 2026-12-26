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

The core language is implemented through M24 and still evolves:

- scalars, `List`/`Map`/`Set`/`tuple`, generic structs and enums;
- `T!E` / `T?` with `?`, `!e`, `?x`; a plain `T` is never wrapped, at any slot; a fn with no result
  returns `()`, a value and a type; `None` means only "absent" (2026-12-25, breaking); a fn that never
  returns is declared `-> never`, and a call of it leaves its block (TICKET-266); ranges take a
  step with `.by(n)`; `x.unwrap()`/`x.expect(msg)` are the two force forms;
- generics with nominal protocols (a type lists what it conforms to), user `==` and display through
  an unlisted exact-shape `eq`/`str` hook, static protocol requirements through witness passing,
  UFCS `Protocol.method(value, …)`, and a field-wise derived `hash`/`compare` for a listed struct;
- local type inference (2026-12-15): an unannotated fn/block local binding keeps open `Ty::Var`
  slots across statements and later uses unify them through the solver until its scope ends;
  module globals and closure parameters still need a written type;
- exhaustive `match` with guards, closures and higher-order functions; a closure body is one
  expression or a `{ }` block of statements (the block requires `-> T` and has no implicit return);
- text helpers as `str` methods and eager list helpers as `List` methods, written in Chezzi in
  `std/prelude.chz`; `std.iter` takes any `Iterable` and its adapters are lazy (2026-12-24, breaking:
  `std.string` holds only `Stringable`; `imap`/`ifilter`/`islice` are `map`/`filter`/`take`);
- a form that does not fault for the core operations (`xs.get(i)`, `n.checked_add(x)`, `s.to_ord()`), and
  `ch.try_send(v)` that gives `Full` or `Closed` (2026-12-25, breaking);
- `std.json`, `duration`, `datetime`, `flag` and `log` use methods, protocols and generics (2026-12-24,
  breaking): `j["a"].as_int()`, `dt.add(d)`, `a < b`, `count := fs.int(...)`, `log.Level.Warn`;
- modules, including Python full paths (`a.b.X`), `_` names private to their module, and imported
  names as members of the importing module (2026-12-24);
- attribute macros: every `@name` is a macro call (the import is the gate), a declaration-position
  macro returns `std.meta.Attr`, and `std.codec`'s `rename`/`rename_all` set Schema wire names;
  derives and macro calls work in every user module (2026-12-23), not only in the entry; a `@quote`
  and a macro argument hold any expression or statement, a local of a quote cannot clash, and a name
  in a quote is the macro module's own, `_` names included, and macro calls nest (2026-12-23);
- a list or string repeat/pad larger than the memory available to the run (host free memory or a
  smaller cgroup limit) is a recoverable fault (`src/vm/alloc_budget.rs`);
- generated stdlib docs and macro-visible docs (2026-12-20): `chezzi docs std` and `chezzi docs std.<module>` render from `std/**/*.chz`; the hand-written `docs/reference/stdlib/` chapters are gone, `std.meta` exposes `doc` on `Struct`/`Enum`/`Field`/`Variant`/`Member` plus `Item.doc()`, and `std.doc` renders those views as Markdown for a derive.
- `std.json` text in Rust (2026-12-22): `parse`, `stringify`, `escape` and `encode` lower to
  `Op::Json` (`src/vm/json_text.rs`), 26x to 45x faster on a small object; the module's parser
  internals (`Parser`, `num_str`, `stringify_depth`, `is_digit`, `hex_val`, `MAX_NEST_DEPTH`) are gone;
- `std.codec`'s `Schema` as `read`/`write` over any format (2026-12-22, breaking): nested types,
  lists, maps, optionals, field defaults and error paths; a format implements `Source` and `Sink`.
  `build`, `dump`, `Value`, `value_of`, `json_of_value`, `decode` and `encode` are gone, `shape()`
  moved to the protocol `Shaped`, and a `Schema` type now has `to_json(self) -> str`, so its own
  `to_json` must have that signature. `json.decode[T]` and `json.encode` use a `Schema` type's own
  members at any depth, so `@rename` counts there too. `std.meta.Field.default` gives a macro the field's default;
- the P1 system surface (2026-12-12, plan `2026-12-12-stdlib-p1`): `std.fs` mutations, symlinks,
  temp files/dirs, `truncate`/`utime`, `File.seek`/`tell`, and the full `FileInfo`; `std.process`
  one-shot `stdin`/`env`/`cwd`/`timeout_ms` and a live `Child` handle with streaming pipes; `std.os`
  `cpu_count`/`which`/`getppid`/`uid`/`gid`/`username`/`unsetenv`;
- byte streams (2026-12-26, breaking): `io.Reader` and `io.Writer` are protocols; `io.File` replaces the two
  file types; sockets, child pipes, stdin and `io.Buffer` are streams too, so `src.copy_to(dst)` joins any two.
  `Socket.set_timeout(ms)` replaces the `timeout_ms` argument, `Child.stdin()`/`stdout()`/`stderr()` replace
  `write_stdin`/`read_stdout`/..., and `log.new` takes `out: io.Writer`;
- `{ }` blocks (2026-12-24, breaking): `{ … }` holds statements, `:` takes one expression, `{}` is the empty body,
  indentation has no meaning, `pass` is an ordinary name;
- files and processes for scripts (2026-12-24, breaking): `Path` methods, `**` in `fs.glob`, `fs.copy_dir`,
  a `fs.walk` that skips unreadable directories, `process.call` on the user's terminal, `extra_env`, and
  children that see `os.setenv`;
- OS signals (2026-12-24, plan `2026-12-24-signals`): `std.signal` (`notify` on a channel, `ignore`, `reset`, `send`),
  `Child.signal`, and a `process.call` that leaves Ctrl-C to the child, as bash does;
- the P2 `std.net` breadth (2026-12-12, plan `2026-12-12-stdlib-p2`): `UdpSocket`/`udp_bind` with a
  netpoller-parked `recv_from`, `resolve`, Unix-domain `connect_unix`/`listen_unix` over the same
  `Socket`/`Listener` (TCP or Unix via one stream core), `listen(reuseaddr)`, and
  `Socket.set_nodelay`/`set_keepalive`/`local_addr`/`peer_addr`; a hostname `send_to` resolves off
  the worker and picks the bound socket's family, and `listen` tries every resolved address;
- the P2 `std.http` server (2026-12-12, plan `2026-12-12-stdlib-p2`): `serve(listener, handler,
  read_timeout_ms = 30000)` with `Request`/`Response` and `text`/`bytes`/`json`, pure Chezzi over
  `std.net` — one request per connection, `Content-Length` + `Connection: close`, strict RFC 9110
  parsing (digit-only single `Content-Length`, token header names, `identity`-only TE), 64 KiB head
  and 64 MiB body caps, response header CR/LF neutralised, a 400 before the handler, a 500 for a
  handler fault and a 408 for a silent peer; the `std.request` client type is now `ClientResponse`
  (the server owns `Response`);
- the P2 `std.crypto` password/KDF/AEAD surface (2026-12-13, plan `2026-12-12-stdlib-p2`):
  `pbkdf2_sha256`, `argon2id`/`argon2id_verify` (raw 32-byte tag, Go `IDKey` shape),
  `aead_seal`/`aead_open` (ChaCha20-Poly1305) and constant-time `ct_eq`, on the owner-approved
  RustCrypto crates pinned in `crates/chezzi-native/Cargo.toml`; every invalid parameter is a
  recoverable `!e` (PBKDF2 ≤ 10M iters / 1 MiB / 2M total work, Argon2 m ≤ 256 MiB / t ≤ 1024 / p ≤ 256 / m*t ≤ 2^20);
- the P2 `std.compression` one-shot codecs (2026-12-13, plan `2026-12-12-stdlib-p2`):
  `gzip`/`gunzip`, `zlib`/`unzlib` and `deflate`/`inflate` on the pinned `flate2`; compression is
  infallible, decompression is `!e` on corrupt/truncated input (gzip CRC-32, zlib Adler-32, raw
  DEFLATE truncation only), `gunzip` decodes every concatenated member and rejects trailing garbage,
  and every decoder caps output at 256 MiB per call so a bomb is `!e`;
- stdlib module cleanup (2026-12-17): `std.experiment` merged into `std.codec`, `std.concurrency.pmap` into `std.concurrency`, `std.bisect` into `std.collections`, `std.memoize` into `std.concurrency.sync`; the module index is the generated `chezzi docs std` page. Docs subdirs were also consolidated the same day (69 -> 56 files; see `docs/README.md`).
- the P2 `std.datetime` timezones (2026-12-13, plan `2026-12-12-stdlib-p2`): a pure-Chezzi TZif
  reader (v1/v2+ transition tables and the POSIX footer rule) over `/usr/share/zoneinfo`;
  `zone(name)`, `Zone.offset_at(epoch)` (seconds east of UTC), `DateTime.in_zone` returning a
  `Zoned` local view (fields + offset + abbreviation), and `strftime`/`strptime` over the numeric
  directive set; Linux-only (`!e` on another platform), no new dependency;
- packages from a local path or a git tag/commit: per-package import aliases, a `chezzi.lock` that
  pins a full commit, `chezzi add`/`fetch`/`vendor`, and a package-shipped `.so` through
  `[libraries]` (2026-12-07, plan `2026-12-07-package-manager`);
- GC, interpolation, `defer`, `recover`, `Iterator[T]`, slicing and indexing protocols, ranges
  as values.

Concurrency is complete through Tier-D: `spawn`, the `parallel` nursery, `Channel[T]`,
`Broadcast[T]` (`std.concurrency.broadcast`), `Shared[T]`, `Executor`, the OS-thread M:N engine,
the netpoller and `std.net`. There is one engine: the bytecode VM on its M:N scheduler. Tasks share
one heap and get values by handle, as in Go
([`01-model.md`](docs/reference/concurrency/01-model.md)).

A deadlock is decided once, as Go's `checkdead` decides it (2026-11-18): a run-wide count of the
tasks that are not asleep (`quiesce::Awake`) reaches 0 while tasks are alive, and the run ends with
`deadlock: every task is blocked`, every task listed at its wait, joins included. It is always
fatal; `recover` does not catch it. A lock cycle or a re-lock blocks and is reported by it. A
partial deadlock hangs, as in Go (`chezzi test --timeout` is the backstop). `chezzi test` decides it
per test: the test fails, its tasks are dropped, a guard one held is released `CUT`, and the rest
of the file runs. Main runs as fiber 1.
Grids: `tests/awake_count_grid.rs`, `tests/wait_counts_grid.rs`, `tests/cut_release_grid.rs`.

Every wait in user code parks its fiber, as every Go goroutine wait goes through `gopark`
(2026-11-20, plan `2026-11-18-every-wait-parks`). A hook, an operator, a nested `==`/`str`/`<`
walk, a HOF callback (a native callee too), a sort comparator, a `from_iter` or `ch.iter()` drain,
a `json.decode` default, a `Shared`/`RwShared` closure and a generator body run as frames with a
`RetAction` (`src/vm/ret_action.rs`); every `defer` drain, a hard halt's included, is a trampoline
frame (`src/vm/defer_drain.rs`). Only a map/set probe hook and an FFI callback keep a host frame:
their wait demotes and counts awake, so a deadlock there hangs (`gaps.md` W23-1); stdin demotes and
a C call blocks in place. A guard wait and a pool's `shutdown()` (a channel `recv`) park too, and a guard holder is
preempted: every op of `tests/blocking_context_grid.rs` (two contexts, `Park` and `Reentered`) but
`stdin` runs with `demotes=0`. Grid: `tests/callback_park_grid.rs`.

A cancel is a wake (2026-11-23, plan `2026-11-21-cancel-is-a-wake`). Every source (a child fault,
an owner's abort, `os.exit`, a join's `--timeout`) goes through
one `cancel(registry, CancelTarget)` (`src/vm/mnsched_verdict.rs`): trip, drain the target, drain
under the flag on every live sched, poke every sched and kick its demoted waits. `time.sleep_ms` in
a fiber parks with one timer. No wait polls for a cancel, except a demoted socket. Three timed waits
are left: that socket's 5 ms `poll(2)`, a demoted guard's 50 ms `looks_free` re-check (for a value)
and a listed idle worker's 5 ms `idle_cv` timeout (TICKET-205, for a permit ticket; `ticks` does not
count it: one task in `sleep_ms(1000)` takes 205, 209 and 278 voluntary context switches at T=1, 2
and the default). A C call and a `stdin` read see a cancel after they return. Two bugs fixed: a
sibling fault now cuts a nested Executor's job that inherits the scope flag (was `deadlock: every
task is blocked`, exit 1; now `defer ran`, `!boom`, exit 0), and `run_root`'s hand-off runs the
deadlock verdict it makes (the `task_ended()` result dropped since `9c0f8f68` could hang). Fixed
after review: a job's `--max-heap` backlog cuts every other job of the Executor at once (all 15 wait
kinds of `tests/cancel_wake_grid.rs` print `OVER-MEMORY ... test exceeded --max-heap`, exit 1; base
printed a false `deadlock` or hung in 9 of them at T=1 or 2); an `os.exit` or a `--max-heap` abort
ends a nursery join that still waits (Go: nothing runs after the halt; it hung); one abort prints one
OVER-MEMORY row (base printed a second `(executor job)` row in 29 of 150 runs at 4 workers); a
cancelled sleep stops its timer, which no longer keeps its sched alive until the deadline.
One ready task wakes one worker (2026-11-27, plan `2026-11-27-wake-storm`): a fiber made runnable
wakes at most one idle worker (`MnSched::wake_idle`, Go's `wakep`) and a task's end wakes none
unless it changes what a waiter reads. 2000 tasks sleeping 2 s: 0.085 s of CPU at T=1, 0.10 s at
T=2, 0.33 s at the default count (28 workers; it was 2.2-2.5 s, 36,836 wakes -> ~5,200).
**Limit:** the default count stays above the 0.2 s goal; the rest is the spinners' steal scan
(`docs/contributing/benchmarks.md`).

`spawn` outside `parallel` is a daemon, as Go's `go f()` (2026-11-24, plan
`2026-11-23-spawn-detached-executor-std`, Part A). A `spawn` directly in a `parallel` block joins
at the block's end. Any other `spawn` starts on the run's daemon group: nothing waits for it, its
fault ends the run, a parent's fault or cancel does not reach it, and `main`'s end kills it without
running its `defer`s. Under `chezzi test`, a test's daemons are
cancelled at its end, a module-level or `before_all` daemon lives until the file's end, and a test
daemon's fault or a deadlock errors that test alone. A file daemon's fault ends the file, and the
summary counts the tests it stopped (`N not run`). A daemon that returned gives its slot back, so
a server that starts daemons forever holds memory for its peak of live ones. The implicit function
join is gone. Grid: `tests/spawn_daemon_grid.rs`.
`Executor` is plain Chezzi in `std/concurrency/executor.chz`, built on daemons and channels
(2026-12-02, plan `2026-11-27-executor-in-std`, phase 4 Part B). `Executor.new(n)` starts `n` worker
daemons reading one unbounded job queue; `submit(f)` queues a job and returns its `Task[T]` at once;
`t.get()` returns the job's value or its fault (`T!`, no flatten); `shutdown()` closes the queue and
waits for the workers; `t.cancel()` drops a queued job and trips a running job's token, and a running
job is never cut. A job's fault appears only in its Task, so it never ends the run. Nothing waits
for a pool the program never shut down, as Go's exit rule; under `chezzi test` its workers are the
test's daemons. The VM keeps no Executor machinery: `Obj::Executor`, `Op::NewExecutor`, the
scheduler job slots, the `ExecutorJoin` wait, the held-job cap and the per-test and exit joins are
gone, and `tests/owner_guards.rs` bans their symbols. Docs:
[`05-blocking-tasks.md`](docs/reference/concurrency/05-blocking-tasks.md). Tests:
`tests/chz/stdlib/executor_std_test.chz`, `src/vm/tests/executor_std.rs`.

`chezzi test` shows a failing test's captured stdout under its line and its stderr on fd 2 by
default, as `cargo test`, `go test` and pytest do; `--show-output` adds passing tests (cargo's flag
of the same name); shared setup output (module top level, a suite's fields, `before_all`) goes
with the first test that runs after it, or on its own failure's row, as pytest. Owner: `kept_output`
in `src/test_runner.rs` (2026-11-24, reverses `109bfb65`'s "keep default = discard").

`chezzi test` reports every fault once, on its owner's row (2026-11-25, plan
`2026-11-25-test-runner-fault-owner`): a test's first fault is its verdict, each later one an
`  also` line under it (JSON `"also"`), a phase prefix only for a hook's own fault, the first fault
per daemon or job source. Owners: the VM's sourced, stamped fault list (`Vm::rank_sourced`) and the
runner's `RowFaults`. A `recover` drops only the trace of the fault it caught, so a `recover` in
an unwinding fault's `defer` no longer drops that fault's frames, under `chezzi run` too
(`Vm::set_aside_caught_trace`). A fault a newer `recover` catches (a `hash` hook's, say) never
replaces the outer fault's trace, and a delivered child fault takes its order stamp at delivery.
A row reports the `--max-heap` cap once, as its first over-memory fault (before, the reap re-reported
the root's over-memory as `also OVER-MEMORY` in ~3-5% of scheduler seeds at T=2). The abort takes
its order stamp at the trip and stops every other task there (`QuiesceState::over_memory_trip`), so a
later fault, from a `defer`, is an `also` under `OVER-MEMORY`.
Grid: `tests/test_fault_owner_grid.rs`.

A `--timeout` join waits for the test daemons it cancelled (a pool's workers among them), so their `defer`s run
before the next test starts, at every worker count (2026-11-25, plan
`2026-11-25-timeout-executor-settle`). Before, the join freed the cancelled jobs unrun: at 1 worker
no such `defer` ran. Owner: `Vm::join_deadline_cut` in `src/vm/worker_vm.rs`.

The checker has a non-fatal warning channel (`Severity::Warning`, `"severity"` in `--errors=json`,
`DiagnosticSeverity::WARNING` in the LSP). It has five rules:

1. a discarded `T!E` / `T?`, or an unused std `Task` (TICKET-289);
2. a mutating call or a store on a temporary copy (a builtin slice, `.copy()`, an operator result);
3. an unreachable `match` arm;
4. an unread local;
5. a near-miss hook that its operator skips.

Test totals change with each ticket. Read the live counts from `cargo test` and
`chezzi test tests/chz`, not from prose.

## Current phase: JIT on by default (2026-12-08)

The bounded W25 sweep and the ABI freeze are done (DEC-301). The JIT is the CLI's default engine: a
plain `cargo build`/`cargo build --release` of the `chezzi` crate enables its `jit` feature, while
`--no-default-features` builds the interpreter alone. `CHEZZI_JIT=0` still runs the interpreter on a
default build. The interpreter remains the engine of record. The Cranelift JIT (`chezzi-vm`'s optional `jit` feature,
owner approved 2026-12-05) compiles mutable locals, int/float/`Nil`/bool constants, `Add`/`Sub`/`Mul`/
`Div`/`Neg` on ints and on floats, `Mod`, `Not`, the bit ops but `Shl`, the ordered compares, `Eq`/`NotEq` without a hook, `in` with a plain needle (a scalar, `str`, `bytes`, or a tuple of them),
`AsBool`/`AsInt`, `Dup`/`Dup2`, forward/backward and `and`/`or` jumps (a back-edge runs
the interpreter's checkpoint), global reads and writes, captured reads, `NewStruct`/`NewList`/`NewMap`/`GetField`/`SetField`/
`SetIndex`/`NewEnum`/`match` (the helper arms call the interpreter's one implementation), any `CallMethod`/`CallHook`
site (a user or protocol-dispatched method direct-called unless it needs its own frame, a narrow
builtin seam that includes the `Map` and `Set` methods with a plain key, everything else deopts before it runs), `Call` to any eligible proto (through a
per-site resolved-callee cache), `CallPrint`/`Pop`
and `Return`. The interpreter runs any other op and the frame then goes back into compiled code
(2026-12-25); only a generator is refused. A **deopt** resumes at the failing op with its exact entry stack
(no restart, no replayed side effect), and a compiled loop is re-entered at its header after a deopt or a reduction yield. A proto is compiled
only when it is hot (entries plus loop back-edges, 2026-12-25).
On x86-64 a struct field, a list item, a module global and an enum payload are plain loads and stores behind a tag
test, `match` runs compiled, and a loop step makes no call (2026-12-26, ABI revision 3, `src/vm/jit_access.rs`).
An `int` key of a map or a set is found the same way (`src/vm/jit_map.rs`, ABI revision 4); an insert, a remove and a
missing key call the helper.
A **direct call** may leave out trailing default arguments, and carries the callee's home module. When the callee deopts, or the chain is 256 calls deep, every
compiled caller becomes an interpreter frame and no call runs again (2026-12-25). It runs a callee that prints or changes data (2026-12-25), but never one that needs its own frame
(`needs_frame`; the interpreter performs that call in its own frame); a nested loop back-edge whose reduction
budget is spent yields the chain in place (frame parked at the loop header), like a spent call charge.
A list callback (`map`, `filter`, `fold`, ...) with a compiled body runs without a frame too (`Vm::run_callback`, 2026-12-25).
The parity gate (`tests/jit_parity.rs`) runs both engines over `tests/chz` and the CPython corpus at
the default worker count and `CHEZZI_THREADS=2`; `CHEZZI_JIT=0` runs the interpreter on a default
build. The root `chezzi` crate defaults `jit` on (`default = ["jit"]`); the `chezzi-vm` library keeps
it opt-in for a direct embedder. A run with ONE runner charges a direct call one
reduction unit (a call chain has no back-edge, so a loop-free compiled recursion would otherwise
never yield to a queued `Executor` job's `os.exit`; with more runners an idle worker takes that work,
and charging unconditionally cost `fib` 2.77×→1.56×). Compiled calls nest on the host Rust stack, so
past 256 the chain moves to the interpreter's heap frames: deep plain recursion still runs on a small host
stack. The Cranelift ISA, module and eligibility table are built once per run, not per task
`Vm`: the root `Vm` owns a `SharedJit` and every worker clones the `Arc`, so a spawn-heavy program
compiles and scans each proto once (release: old `ab02c8e7` JIT on 2.524±0.046 s, new JIT on
2.268±0.029 s, `CHEZZI_JIT=0` 2.252±0.031 s on 200k daemons at `CHEZZI_THREADS=1`; the debug A/B
was 20% over before sharing and 1.6% after). **Owner decision
2026-12-07 (D3 reopened): the JIT is the default engine** (+6 MB binary, 24.0 MB against 17.6 MB;
wave 1 compiled 6 of 11 benches). Measured 2026-12-08, release `hyperfine -N --warmup 3 -r 10` on
`fib.chz`: default 204.0±20.8 ms against `CHEZZI_JIT=0` 577.4±28.2 ms (2.83×), both command orders,
byte-identical `832040`; the pre-flip default binary ran 519.8±19.4 ms. `--no-default-features` is the
documented small build. Direct slot access
landed (2026-12-06): a straight-line
run keeps its operands in SSA, a local is a native load/store through a re-derived
`&mut stack[base]`, and only a safepoint or deopt touches `vm.stack`. `fib`, `loop` and `primes` are
byte-identical and 2.65×/5.25×/3.69× faster than the interpreter (the old JIT was 2.51×/2.65×/2.04×;
see benchmarks.md). The value model is generalized: arguments, locals and returns carry any `Value`
word, the int-only prologue/call gate is gone, and the saved direct-call arguments (any tag, not just
inline ints) are GC roots. Arithmetic still deopts on a non-int or boxed int. Coverage wave 1a
landed (2026-12-06): `struct.chz` compiles with zero deopts and runs 3.5-3.6× the interpreter's speed;
`NewStruct`/`GetField`/`SetField` call the interpreter's field cores, so the inline cache and every
fault stay one implementation. The CI `jit` job keeps the explicit feature check (clippy, parity,
release) and a new `interpreter` job lints, tests and builds `--no-default-features`, so a red gate or
a rotted interpreter build blocks a merge. Wave 1b started (2026-12-07): the
builtin method seam admits `List.push`/`List.len` and `Str.len`/`Str.join` (one implementation with
the interpreter's `core_method_as`) plus `NewList`, and the list `for` sequence
(`IterableToCursor`, the kind tests, `ListClone`/`ArrLen`/`GetIndex`) lowers through the
interpreter's cores, so `list.chz` compiles and runs 3.0× the interpreter. A non-list iterand deopts
at `IterableToCursor`; the lazy protocol ops lower to a plain deopt. String interpolation
(`ConstStr` through the interpreter's intern table, `ToStr`/`BuildStr` for hook-free scalars) and
`str.chz` landed too: 1.24× the interpreter, no bench regressed outside the spread. Wave 1b is
complete. Wave 2 (2026-12-08): a one-word cached `str` hash (invisible to every hash value), map
ops (`NewMap`/`SetIndex`/map `GetIndex` over `Vm::new_map`/`set_index`/`get_index`), general
`CallMethod`/`CallHook` (resolution through `Vm::method_entry`, direct-call only a pure compiled
callee), and a per-call-site resolved-callee cache validated against the live heap object. `map`
273→173 ms, `map_str` 440→281 ms, `poly_method` 2490→1162 ms, `unique` 164→111 ms (its push loop now
compiles); `fib` 194-200→179-183 ms, under its 10% target. A `CallProto` ceiling spike then removed
the hit path's live-heap re-validation and measured only ~0.4% (no gain), so the next `fib` cost is
the virtual-frame setup and the callee's `GetGlobal` load, not the call op. A method-path plan then
cut the method path itself: one resolution per native method, a per-shape entry cache at each
`CallMethod` site (`poly_method` 878→805 ms), a direct compiled map get (`map_str` 242→226 ms) and
sized strings (`str` 187→177 ms); `unique` is now ahead of CPython here. The compiled-call plan (2026-12-09) then took the per-call boundary out: a spent
one-runner budget now **yields the whole call chain in place** (`CALL_YIELD`: nested compiled frames
materialize as interpreter frames parked at their pending calls, the deepest resumes compiled there,
and no completed subcall replays), instead of unwinding and re-entering through the interpreter; the
depth guard gained a lean fast-check and slots a bulk fill. `fib` 294→153 ms pinned (`−48%`, CPython
parity finally inside the spread). A static-callee op, `CallProto` (the checker's `Resolution::Fn`
carried as a proto id, `[args…]` stack, no callee value and no per-site cache; home from a dense
`pid → home` table), then removed the per-call `GetGlobal`: `fib` 153→134 ms. Landing `CallProto`
first regressed `poly_method` (815→972 ms): at one runner a budget slice ended at `total_area`'s
nested loop back-edge, whose bail evicted `main` from compiled code for ~1M iterations. A nested
back-edge exhaustion now yields the chain in place (frame parked at the loop header), so
`poly_method` measures 794 ms pinned — better than the `Op::Call` baseline. ABI revision 2 adds
the opcode; the parity cell is `tests/chz/spec/jit_compiled_call_test.chz`. Pure method-body
inlining then spliced small bodies (≤4 implementors, ≤8 ops through the first `Return`,
`n_slots == arity`, no call/jump/store/print) into the caller behind a pid compare: a dispatch
helper keeps the arity, one-runner budget and GC guards (a spent budget yields parked at the
call), the body's slot base derives from the receiver's stack index, and any in-body guard
truncates the operand stack to the call's entry stack and deopts at the call op. `poly_method`
813→710 ms pinned same-session (−13%, min 694 ms), `fib` unchanged at ~134 ms.

Bug-hunt waves 16 to 23 (JIT sweeps #1 to #8) were not clean. Their findings traced to a few
families (names, blocking, declarations, identity) where one fact had several deciders kept in sync
by hand.

**Rule: derive, don't mirror.** Each fact has one owner, and other code reads it. A fix deletes a
duplicate or adds a single source. See [`docs/contributing/lessons.md`](docs/contributing/lessons.md) §1.

The owner index is [`docs/contributing/owners.md`](docs/contributing/owners.md): it names the one
owner of each fact and lists each remaining copy as DUPLICATE. Done: the owner index, one topic per
file (`tests/source_layout.rs`), facts 1-9, builtin dispatch by id, one redeclaration rule, the
workspace crates, the blocking-point table (`block::wait_steps`), the boundary-block table
(`boundary::RULES`) and one deadlock check (2026-11-18, phase 3 of the Go runtime model, pulled
first: the per-scope, per-sched and family judges, the lock-cycle and re-entry checks and the
`is_deadlock` error field are gone), and phase 1, every wait parks (2026-11-20: the nested
walks, native callees, drains, json defaults and hard-halt drains as frames; the block table down
to two contexts; the builder nursery, `pool.rs` and `runner_cache.rs` deleted), phase 2, a
cancel is a wake (2026-11-23), `spawn` as a daemon (2026-11-24, phase 4 Part A), and one ready task
wakes one worker (2026-11-27), and phase 4 Part B, `Executor` in `std` (2026-12-02, plan
`2026-11-27-executor-in-std`).

## What is next

0. **Bug hunt wave 24 (2026-11-09): file one ticket per family.** 8 families, each with a P0 cell
   (F1 a cancelled cleanup's guard gives a waiter a half-done value, landed as TICKET-298, its
   Q3/Q4 closed by the one deadlock check (2026-11-18); F2 `parallel` defer order (landed, TICKET-299); F3 a name's meaning
   has one decider (landed, TICKET-300, except its open question Q4: `Self` is a keyword, the
   compiler's temps are private `$` names, a binder hides a full module path in the checker alone,
   and a bracketed call always has a recorded reading); F4 to F8 design inconsistencies). Owner
   decisions: `docs/contributing/special-cases.md` "Owner design decisions (2026-11-09)". Report,
   order and repros: `~/.claude/plans/2026-11-09-bug-hunt-w24/report.md`. Open: F3 Q4. F8 waits on three
   owner answers.
   F7 landed (2026-11-14): each native seam fact has one owner (`docs/contributing/owners.md`): the
   `native::MODULES` registry, native struct layouts and `Json` variants generated from `std/*.chz`,
   `Kind::InterceptIo(IoOp)`/`InterceptNet(NetOp)`, `HandleKind`, `BoxKind`; a native struct value
   that lacks a layout field is an internal error, not a silent nil field.
   F6 landed (2026-11-14): operand shapes are decided once. A malformed `wait` arm head and a
   non-call `spawn`/`defer` target are parse errors, one text per malformation for both directions
   and both keywords (`defer x` was a type error); one checker helper judges a wait arm's `Channel`
   and one judges a task callee over its resolution; `(..5).len()` and `for i in ..5` fault at run
   time from `Range.len` / `Range.iter`, as a range value does (they were check errors).
   F5 landed (2026-11-14): one `pick_input` picks every conversion overload (an argument checked
   under each key, so `R.from([?1])` on `from(x: List[int?])` works with 2+ overloads; `[X]`; an
   annotation target, which `Any` and an open `U` do not name; a value's fn type by assignability);
   `Rat.from[int]` is a value; `r?.into()` keeps its annotation; every builtin type name heads a
   static call (`bool.zz(1)`: *no static method*). Owner decision (2026-11-14): a bound is met by
   the declared signature, exact (`from(x: int?)` meets `From[int?]`, not `From[int]`); a direct
   call's argument is an ordinary one (`?3` at `from(x: int?)`; a plain `3` is rejected).
   F4 landed (2026-11-14): one method set per type, its declaration (`Checker::declares_member`)
   plus its intrinsic methods (`Checker::intrinsic_method`, the requirement of each type-parameterless
   std protocol it satisfies with no declaration). Owner decisions: `(5).str()` is `5`; `int` meets a
   user `protocol Show { fn str(self) -> str }`; no intrinsic struct `copy` (`P(1).copy()` is *no method
   'copy'*, a native struct's too; `List.copy` stays); a fn value compares by identity everywhere and
   `Atomic.cas` follows `==`. The native handles `==` compares by core (`Executor`, `Socket`,
   `Listener`, `File`, `ptr`) are `Eq` and `Stringable`, so
   `List.contains`/`index_of`/`dedup`/`unique` carry `where T: Eq` on their decls.
   Error origin landed (2026-11-15, owner decision): every error records where `!x` first made it
   (first stamp wins, none in a std file); `origin() -> Location?` is now an ordinary bodied default
   of `protocol Error` (2026-12-03, plan 2 Task 4) whose body calls the private engine seam
   `_origin_of` (`Op::ErrorOrigin`), so a type that lists `Error` inherits it; an error struct keeps
   its own `line`/`col` fields and may declare only `fn origin(self) -> Location?` under that name
   (the member rule). Method ids and
   one VM method table landed (2026-11-15, same plan, Task 2): a method call carries an interned
   `MethodId` and `Vm::do_method_call` reads one dense entry of `Program::methods`
   (`base/method_table.rs`), built from the std decls, the intrinsic rows (moved to
   `base/intrinsic.rs`) and the program's types; the VM's 13 name-keyed deciders are gone.
   `Error`'s requirement is `error(self) -> str` (2026-11-15, owner decision, Go's `Error() string`):
   `message()` is renamed with no alias, so a type with only `message()` no longer satisfies `Error`.
1. **U5 sibling gaps** (the rest of TICKET-265, group C, builtin types and protocols).
2. **Grammar vs parser** (`owners.md` DUPLICATE, group F row 25): waits on G5.
3. **Std check and compile caching** (item 6 of the old list). Std modules are parsed at build time
   (`crates/chezzi-native/build.rs`). A std import still costs about 2.5 ms over `print(1)`
   (graph build, check, compile). The reach set (`resolver::unreached_std_fns`) and the program-wide
   slot and type keys depend on the importing program.
4. **A job parked in a stuck `defer` after a nursery child fault**, with a cut sleeping body, is not
   reported as a deadlock (base too).
5. **A cancelled task whose `defer` waits on a socket that never fires hangs**: a socket wait is
   awake in the deadlock count (Go never reports a netpoll waiter as deadlocked either).
6. **Branch-join seed questions.** `infer_match` hides the `None` sibling slot under a seed:
   `b: bool = (match … { … }) == o` (arms `5` and `None`) rejects `branches have incompatible types: int and None`.
   Reading the slot makes `fn f(o: int?) -> int?: o ?? None` accept (cell `coalesce_none_arm`
   pins the reject). Owner question: accept it? Rust accepts `o.or(None)`. Also
   `a: Any = 5; o: int? = 5; print(a == o)` prints `false`.
7. **`io.read_line` faults on invalid UTF-8 at EOF** (`std/io.chz`, `src/native/io.rs`); it should
   give an error, as `b.decode()` does.
8. **Flaky tests.** Each fails on a busy box with no change to the code it tests. Rerun one alone before
   you blame a branch.
   - `threads_one_serializes_cpu_bound_{callback,parallel}_tasks` (`tests/chezzi_threads_cli.rs`) trip their
     "finished too fast" floor at times. `burn(750000)` at T=1 is bimodal across processes; with ASLR off
     (`setarch -R`) it is not. `child_rusage::burn_scale` calibrates in one process and the test measures
     in another.
   - `exhausted_closure_pool_faults_cleanly_instead_of_crashing` (`tests/ffi_stored_callback.rs`): the process
     aborts with `failed to allocate an alternative stack: Cannot allocate memory` in a `chezzi-mn` thread, or
     `memory allocation of 41 bytes failed`. The program caps its own address space and fills it, and a worker
     thread that starts after that finds no memory. 10 of 120 runs failed (2026-12-26, 8 copies of the test
     file at once, load 25-67), 0 of 100 when only this test runs. The same abort from the C-call watcher
     thread was fixed in November ([2026-11.md](docs/history/progress/2026-11.md)). Not fixed: start the
     workers before the cap, or let a failed thread start be a fault.
   - `long_text_is_not_quadratic` (`tests/chz/stdlib/string_helpers_test.chz`) has a 5 s wall-clock limit. It
     took 6.2 s and 5.3 s in 2 of 3 full nextest runs beside other cargo builds (2026-12-26, debug build).
     Alone the whole file takes 1.4 s.
   - `owner_fault_grid_every_op_owner_and_context` (`tests/owner_fault_grid.rs`), the `HostFd#9` cells: the test
     feeds stdin 600 ms after it starts the program, so on a busy box the line can arrive before the child's
     fault. 182 of 600 runs of these cells failed at medium load, 0 of 200 on a quieter box (2026-12-26, debug
     build).
   - `a_hard_halt_in_a_cancelled_task_leaves_its_levels_body_defers_first` (`tests/halt_ladder_deadline.rs`), the
     `--timeout=300` cell. 168 of 300 runs failed with 48 programs at once, 149 of 300 on the code before
     `7d335749`, 0 of 360 with 14 at once (2026-12-26). Probably the program passes the 300 ms deadline before
     the state it tests is set up, or ends just after it.
9. **Native defaults, review lows.** The native fn-value cache key `FnKey::Native(name, ptr)`
    (`src/vm/exec.rs`) has no module; `native_decl_defaults` (`src/base/builtin_method.rs`) returns
    `DeclDefaults::NONE` when a defaulted decl finds no row, where it should fail;
    `print(1, sep=1)` names "argument 2", not `sep`. `print(1)` is +1.9% instructions over
    `5e4033b6`, so the next prelude decl will probably cross the 2% line.
10. **Go `test/chan` ports.** 17 of 20 files in `tests/chz/go/`; select3 has 15 of its 24 cases (the 9
    left are always-block cases). Not ported: select5 (a generator), perm (directional channels),
    select2's heap check.
11. **`Set.map` / `Set.filter`:** later.
12. **Bug-hunt sweeps** resume after the refactor. They count toward the JIT entry rule below.
13. **Protocol defaults** (plan `2026-11-27-protocol-defaults`, branch `feat/protocol-defaults`,
    plan 2 of 2). Nominal protocol conformance (plan 1) is merged: a struct, enum, `native struct`
    or `native enum` lists its protocols after its name and type parameters (`struct Sq(Shape)`,
    Rust's `impl P for T`), checked at the declaration; a protocol names its parents in its header
    (`protocol Comparable(Eq)`, bodyless `protocol Arithmetic(Add, Sub, Mul, Div)`), a bundle is
    listed by its parts, and a hook applies only when listed. Task 1 landed: a protocol method may
    carry a body, parsed and desugared as a default. Task 2 landed: a default is inherited only by a
    listing type, an override must keep the signature, a field of the name or two listed defaults
    for one name is an error, and each body is checked once with `Self` bound to the protocol. Task 3
    landed: each default is compiled once in its protocol's module and every listing type's method
    row points at it (value, bound, protocol value, and a static default through its type or a
    witness). Task 4 landed: `Error.origin()` is an ordinary default over the private `_origin_of`
    seam and the old intrinsic surface is gone. Task 5 landed: `Sized.is_empty` (`std.collections`)
    and `Eq.ne` (`std.cmp`) are the std defaults (owner choice 2026-12-03; `max`/`min`/`clamp` stay
    free functions because `List.min/max` owns those method names), `Heap`/`Deque` inherit
    `is_empty` (their duplicate bodies are gone), and an unspelled std default is tree-shaken
    (`ModuleGraph::spelled_members`; a direct call needs the protocol's module imported). Next:
    Task 6, the full gate and the merge.
14. **Two open `--max-heap` / `--timeout` bugs** (2026-12-26, both older than `7d335749`).
    - A child task's prints are missing from an `OVER-MEMORY` or `TIMED-OUT` report when the task that owns the
      `parallel` meets the halt. With `panic("boom")` in its place, the report shows them.
    - The run hangs when `--max-heap` trips while a `parallel` inside a `hash` method waits. The ignored test
      `a_halted_defer_join_never_runs_children_on_a_handed_over_stack` (`src/vm/tests/sched_wake.rs`) shows it.

Standing owner decision (2026-11-02): `benches/sched/extern_abs` may run slower than base (5-14%
measured, accepted for that cell only); every other bench cell keeps the 10% gate.

### Open questions for the owner


### Owner decisions not yet implemented

- **U16: the `Extend` protocol is not declared yet** (owner decision 2026-10-16). `Sized` and
  `Collection[T]` now live in `std.collections`; a new protocol still goes in a std module, not the
  global namespace.

## JIT entry rule

Owner decision, 2026-09-22, amended 2026-12-03 (DEC-301). The bug-hunt phase ends and the JIT starts
(Tier 3 Cranelift, [`docs/design/roadmap.md`](docs/design/roadmap.md) §4) when all four conditions
hold. The ledger does not have to be empty.

| # | condition | status |
|---|---|---|
| 1 | The seeded scheduler oracle is built and re-finds reverted historical races (TICKET-167) | built; it re-finds 2 of 3 reverted races. **Accepted as enough (DEC-301):** the interpreter-vs-JIT oracle is the real gate |
| 2 | **One bounded sweep (W25)** on the refactored core: every P0/P1 it finds is fixed, and no finding family is left open. P2/P3 go to the ledger | **met (2026-12-04):** all six domains ran on `87c9a8b7`; every P0/P1 fixed (R1, GC F1, V2); no family open. The P2/P3 rows are W25-1..W25-5 and do not veto (DEC-301). The old "two consecutive clean sweeps" bar is retired: 8 sweeps never met it, and it described the pre-refactor code |
| 3 | Every open P0/P1 ledger row is closed | met since 2026-09-28; the open rows are P2/P3 |
| 4 | **ABI freeze:** opcode set, `Value`/`Obj` layout, calling convention, GC safepoint contract. Language surface may still grow if it adds no opcode; a new opcode ships with its JIT arm | **declared 2026-12-05:** [`docs/design/jit-abi.md`](docs/design/jit-abi.md), ABI revision 1. A new opcode ships with its JIT arm and a parity cell |

Rules for counting:

- A **sweep** is a hunt wave the size of W11-W14. It covers disjoint domains and reproduces each
  finding in the repo. It judges each finding against a Go, CPython or Rust program that you run. It
  also runs the TICKET-167 seed sweep.
- A **finding family** is one shared root cause behind two or more findings. W25 fails on an open
  family, not on a non-zero finding count.
- Findings in `std.*`, `std.net`, FFI, diagnostic wording, the LSP and perf are out of W25's scope.
  The JIT does not compile them.
- The JIT is the CLI's default engine; `CHEZZI_JIT=0` runs the interpreter and
  `--no-default-features` builds the interpreter alone. Its correctness oracle is the interpreter
  against the JIT,
  byte-identical on `tests/chz` and the CPython differential corpus at the default worker count and
  at `CHEZZI_THREADS=2`. A JIT bug is fixed in the JIT; an interpreter bug is fixed in the
  interpreter. The CPython differential stays the semantic oracle.
- In the JIT window, language work is limited to a W25 finding or a change that adds no opcode.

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

## Perf track (M19, paused)

M19 is paused beside the refactor. Each perf change must preserve behaviour: a VM speedup that changes
output, or that holds at one worker count only, is a bug.

- **Landed:** peephole and constant folding, superinstructions, the `invoke_value` clone kill,
  in-place call args, stringify into a buffer, global slots, `ConstStr` interning, the struct-field
  inline cache, FxHash, call-loop flattening, small-string optimization, the 8-byte pointer-tagged
  `Value`, the method-call inline cache, hot opcodes inlined in `run_until`, binop quickening and the
  4-way adaptive `CallMethod` cache.
- **Deferred:** call-site specialization for `Op::Call` (no gain after the inlining).
- **Gap to CPython** (sweep of 2026-08-14): 1.06× (`loop`) to 4.00× (`poly_method`) slower; `fib`
  2.84×. Startup is about 3.9× faster. Current figures are in
  [`docs/contributing/benchmarks.md`](docs/contributing/benchmarks.md).
- **Shared heap, open:** `map_str` at T=1 is 1.10-1.13 against the pre-merge base `772e0bb8` (owner
  accepted 2026-10-29); `CHEZZI_GC_STRESS=1` timeouts in `tests/chz` that also occur on the base;
  the longest stop-the-world pause is bounded at 100 ms until concurrent mark
  (`heap_stats_report_stw_pause`, design: [`docs/design/go-shared-heap.md`](docs/design/go-shared-heap.md)).
- **Next:** the JIT entry rule holds (DEC-301; W25 met and ABI revision 1 frozen 2026-12-05). The
  Cranelift JIT is the CLI's default engine (2026-12-08); it compiles the `loop`/`fib`/`primes`
  integer slice, direct slot access landed (SSA operands and native slot loads/stores) and so did the
  `struct` family (`NewStruct`/`GetField`/`SetField`, 3.5-3.6×). The parity gate is green and runs in
  the default `cargo test`; the nextest ticket gate skips it (its 123-145 s cells). The interpreter
  stays the engine of record. Wave 1b
  (`list`, string interpolation, method dispatch) landed 2026-12-07; next is `fib`'s call boundary.
  String concat and `split` builder remain. Register VM and
  generational GC have low return: GC is at most about 11% of runtime, and since 2026-12-26 a big live
  list or map no longer makes the collector rescan it every 256 objects (`HeapCore::record_live`,
  bench `live_list`).

To do a perf task:

1. Measure first: `cargo run --release -- run benches/run.chz`.
2. Land the change behind a correctness test that fails first and then passes.
3. Keep the suite green at both worker counts.
4. Measure again. Record the delta in `docs/contributing/benchmarks.md`.

Do not trust the expected payoff of a lever before you measure it. Several levers moved a different
bench than predicted. Ranked levers are in [`docs/design/roadmap.md`](docs/design/roadmap.md) §4.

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

## Key links

| what | where |
|---|---|
| index of all docs | [`docs/README.md`](docs/README.md) |
| open-row ledger | [`docs/contributing/gaps.md`](docs/contributing/gaps.md) |
| owner of each fact | [`docs/contributing/owners.md`](docs/contributing/owners.md) |
| engineering lessons | [`docs/contributing/lessons.md`](docs/contributing/lessons.md) |
| roadmap and design proposals | [`docs/design/roadmap.md`](docs/design/roadmap.md) |
| this month's dated log | [`docs/history/progress/2026-12.md`](docs/history/progress/2026-12.md) |
