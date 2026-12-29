# Chezzi — Design and Ergonomics Backlog

Open limitations found while writing real programs: missing surface, deferred scope and open bugs. Closed entries are in git. Speculative
tracks are in [`roadmap.md`](../design/roadmap.md); the stdlib gap list and the binary-carrier
standard are in [`stdlib-gaps.md`](../design/stdlib-gaps.md); perf numbers are in
[`benchmarks.md`](benchmarks.md).

Legend: 🔴 blocks apps · 🟡 friction · ⚪ latent (unreachable) · 🟢 works.

Each entry below "Open bugs" was checked against the code on 2026-10-16.

## Open bugs

The rest of the bug ledger that this file replaced on 2026-12-29. A closed `W<n>-<m>` id, here or in a code comment, is
in git: `git log -S '<id>'`. `R1` to `R5` and `D1` to `D6` in a comment on generics or carriers are the rules of a finished
design: `git log -- docs/design/generics-and-carriers.md`. Delete a line in the commit that fixes it.

- **W25-1 (P2, checker):** a protocol's default body cannot call a static requirement through `Self` (`Self.make()`: `no
  hidden type witness for 'Self'`). One default body is compiled for all types, so it does not know the type. Rust allows it.
- **W23-1 (P3, scheduler):** a wait with no sender hangs, where Go reports a deadlock, in two places: a `hash`/`eq` that runs in
  a map or set lookup, and an FFI callback. Pinned by the `Residual` kind of `tests/callback_park_grid.rs`.
- **W17-1 (P2, scheduler):** `benches/sched/rendezvous_pingpong.chz` has two speeds when it is not pinned to cores: 16% (T=0) and
  25% (T=4) slower than before TICKET-185. Accepted by the owner 2026-09-30; cause unknown, numbers in [`benchmarks.md`](benchmarks.md).
- **W15-10 (P3, scheduler):** a seeded run at one worker does not always replay byte for byte: a nursery join or a `Shared` guard
  wait in a native callback, a job start, and a `recv` or `wait` in a callback on a busy box. The fixtures are in
  `tests/sched_seed/open/`. A fix ships only if unseeded runs pay nothing for it (owner, 2026-10-05).
- **W15-5 (P3, tests):** `regex_test.chz` and `nested_nursery_open_outer_body_test.chz` assert a wall-clock limit and can fail on a busy
  box. Fix: count the work.
- **W15-4 (P3, tests):** six examples print in an order that is free by contract, so `schedfuzz` skips them (`KNOWN_TARGETS`,
  `src/schedfuzz/mod.rs`). Nothing to fix.
- **W13-28 (P2, tests):** debug binary only: a rendezvous ping-pong started inside a spawned task has two speeds at
  `CHEZZI_THREADS=8`. Not re-measured since 2026-09.
- **W8-19 (P2, std):** no `path.abs` and no `path.rel`. Helpers for `T?` are declined.
- **`std.http`:** `serve` has no limit on open connections.
- **`CHEZZI_GC_STRESS=1` (tests):** some files of `tests/chz` ran into the time limit in 2026-10. Not re-measured.

## Type system and runtime

- **⚪ Module-scoped type error strings leak the qualified key** (verified 2026-06-20). A few defensive
  errors interpolate the raw `mod::Point` key instead of the bare display name. No well-typed program
  reaches them (the checker gates index, slice and iteration on the protocol method). The VM sites
  cited first (`vm/mod.rs:12121`) moved; `Vm::type_name` (`src/vm/display.rs`) prints `struct`, and
  several VM sites already call `crate::base::words::bare_display`. Fix: wrap each remaining key in
  `bare_display(...)`.

## Language-level

- No `byte`/`u8` scalar (`i64` only).
- No non-UTF-8 codecs (latin1, utf16).
- No `tuple()` constructor (`bool()` exists).
- No `type()`/`typeof`.
- `bignum` stays a non-goal. `**` and `//` are absent by design (no base operator).

## Surface ergonomics / DX

From a fresh-dev audit (2026-06-23). None of these blocks an app, but each is a first-hour stumble.

1. **Method vs free-function split.** Closed for `str` and `List` on 2026-12-24 by one rule: a helper
   of one type is a method of that type, and a function over any iterable is in `std.iter`. Still
   free functions: two-argument `min`, `max` and `clamp` (`std/cmp.chz`).
2. **Docs clarity.** `/` on ints is integer division, and `%` and `/` truncate toward zero
   (`-7 % 3 == -1`, `-7 / 2 == -3`). This is correct by design but conflicts with the "Python-feel"
   label (`7/2 == 3.5`, `-7 % 3 == 2` in Python). Add a loud one-line note to the syntax reference
   operators section so that a reader sees it before a silent wrong result.

## Tooling (ecosystem)

No `chezzi repl`, no `chezzi fmt`, no registry (packages come from git upstream), no debugger, no
docgen. Doc comments exist and are the hover text in the editor (a decl's `#` line, including every
`native fn` in `std/*.chz`); the LSP (`src/bin/chezzi-lsp.rs`) does completion (members, import
paths, `std.*` modules, bare names, auto-import), go-to-definition, document highlight, signature help,
parameter-name inlay hints, find references, and rename. Still open: document symbols and
code actions. Details: [`roadmap.md` §3](../design/roadmap.md#3-language-and-tooling-gaps).

## Performance

The ranked list is in [`roadmap.md` §4](../design/roadmap.md); current numbers are in
[`benchmarks.md`](benchmarks.md). Open items carried from this backlog:

- **GC contract before the JIT.** Generational or incremental GC needs write barriers and safepoint
  placement in codegen. Lock the GC contract before codegen.
- **String concat / `split` builder.** `join` already buffers; `+` and `split` are not benched.
- **Cranelift method-JIT** (end game, roadmap §4 #6): the only path to match CPython on compute.

## Deferred: real work, lower urgency

- **FFI surface** (`std.ffi`, `src/native/cffi.rs`; spec.md §FFI). Shipped: scalars, fixed-width
  ints, `ptr`, `owned_str`, `str?`, flat and nested structs by value, `float32`, varargs, sync scalar
  callbacks (trampolines cached per closure identity/signature/thread, closure captures rooted for
  the run), same-thread stored callbacks via `ffi.pin`/`ffi.unpin` (pin table roots the closure,
  `unpin` poisons the process-lifetime trampoline, off-door/foreign-thread invocations abort),
  `load_*`/`store_*`, `alloc`/`free`. Still deferred: `str` struct fields, cross-thread callbacks /
  VM re-entry, a Rust `Box<dyn Any>` userdata handle, a custom user-named deallocator. Design:
  [`ffi-and-packaging.md` §1b](../design/ffi-and-packaging.md).
- **Graceful shutdown of accept loops**, plus a per-connection handler -> acceptor signal channel.
- **Reduction-constant tuning** (D3): choose `CONTEXT_REDS` and per-op vs per-back-edge accounting.

## By-design non-goals (revisit only if it bites)

- **`Shared.update` same-box hold-and-wait.** `update(f)` holds `update_lock` across `f`, so a `recv`
  that needs the SAME box deadlocks. This is the general hold-and-wait class (Go #13759, Rust
  `clippy::await_holding_lock`; BEAM has no shared locks). Rule: do not block on a value that needs the
  same box. `update` stays: it is the only atomic RMW, and dropping it brings back the lost-update
  race. A future option is a `share` binding modifier plus a lint.
- **Generics:** no monomorphization (type erasure and hidden witnesses stay), no lifetimes, no `::<>`.
- **Optional and error values:** no implicit wrap of a plain value, no force-unwrap operator, no `if v := x` (`else` leaves
  instead), no `fail` keyword (`return !e`), no `void` (`()` is the type and the value), no return type inferred from `return`s.
- **BEAM-flavored concurrency:** priority classes, restart/supervision (out of scope, C5); a contended
  shared channel (concurrent-divergent by design), inline-body blocking recv, eager-nursery cross-wake.
- **`int32`/unsigned C ints as scalars:** none; FFI widens at the boundary.
- **Defaults and named args on built-in methods** (`map`, `push`, `len`): by design. User methods,
  functions and constructors have them.
