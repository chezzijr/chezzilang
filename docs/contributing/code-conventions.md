# Code conventions

The full text of every convention, moved out of `AGENTS.md` (which every agent turn reads). `AGENTS.md` keeps one line per rule. Read the entry for the area you touch before you change it.

- Commits: single-line conventional (`feat:`, `fix:`, `chore:`, `docs:`, `test`). No body.
- The phases are `lexer` → `parser` → `ast` → `desugar` → `checker` → `compiler` → `vm` (the engine
  of record), plus `native` (builtins / std), `resolver` (module paths), `base` (what both the front
  end and the VM read: bytecode, hooks, message words) and `run` (the CLI's run drivers). Each layer
  is its own crate: `crates/chezzi-syntax` (lexer, ast, parser), `crates/chezzi-native`,
  `crates/chezzi-base`, `crates/chezzi-front` (resolver, desugar, checker, compiler) and
  `crates/chezzi-vm`; the root `chezzi` crate holds the CLI, `run` and the editor. The sources stay
  under `src/<phase>/`, and each crate's `lib.rs` includes them by `#[path]`. An edit rebuilds only
  its crate and the crates above it. The VM never calls the checker or the compiler; a driver hands it
  a `Program`. A test that must run a program lives in `chezzi-vm` (it dev-depends on the front end)
  or calls `compiler::run_for_tests` in the front end. Each phase is split into one file per topic;
  `docs/contributing/owners.md` maps each area to its files and names the one owner of each fact.
- Keep modules small and single-purpose. **One topic per file**: the file's first line names the
  topic, a production file has at most 2,500 lines and a test file at most 3,500
  (`tests/source_layout.rs`, no exemptions). A big `impl` is split by topic into sibling files, each
  `use super::*;` + `impl Type { .. }`; a module root re-exports a split-out child with
  `pub use child::*;` so no caller path changes. Moving an owner means updating its row in
  `docs/contributing/owners.md` in the same commit: the same test checks each row names the file that defines it.
- **No wildcard arm on an enum in library or binary code.** `Cargo.toml` denies
  `clippy::wildcard_enum_match_arm`; add an exhaustive classifier on the enum first, name the variants
  second, and raise `PINNED_ALLOWS` in `tests/wildcard_enum_lint_gate.rs` for an `#[allow]` (with a
  one-line reason at the site). Test code is out of scope. Do not turn the `match` into `if let` or
  `matches!` on the raw enum to silence the lint. A `match` over a tuple of enums (`match (l, r)`)
  may keep a `_ =>` arm: clippy does not lint it, and every pair cannot be written out. See
  `docs/contributing/lessons.md` §4.
- **New builtin types/ctors/fns go in their owning `std.*` module, NOT the global namespace.** The
  global surface stays minimal: scalars, `tuple`, `Range`, `Channel`, `T!E`/`T?`/`Iterator`,
  nominal protocols (a type lists what it conforms to). Declare the member in the module's `.chz` (`native fn` / `native type` /
  `native struct`; no Rust-side module sig exists). A program then reaches it like any module member
  (`import X from M`, an alias, `M.X`); no name-keyed rule is needed. A runtime-backed type that is a
  `BuiltinType` row names its module in `BuiltinType::owner`; a function that needs a heap value the
  host seam cannot carry is a plain `fn` that builds it and hands it to a private `native fn`
  (`time.timer` and `_fire_at`). Cover the
  member with a row in `tests/module_member_grid.rs`.
  A global builtin name is a one-way ratchet: moving it out later breaks every example + grammar.bnf.
- **A new native fn's `MEMBERS` entry is `(name, fn, Kind)` — the third element is not paperwork.**
  `native::Kind` says how the engine RUNS it: `Inline` (pure CPU, or it touches host stdio/os state),
  `Blocking` (an off-heap-safe syscall — primitive args in, primitive `NativeRet` out, no heap/stdio
  touch during the call — so the M:N engine offloads it to the dirty pool instead of pinning a core
  worker), `TimedWait` (a deadline WE own — `std.time.sleep_ms` only), `HostWait` (a host wait we do
  not own — the `std.io` stdin readers run inline, and the engine demotes the worker for the call),
  `Fd` (a syscall on the `Fd` it takes: a FIFO, a device or a child's exit waits as `HostWait`, a disk file does
  not wait, a socket or a child's pipe parks the task), or `InterceptFfi(FfiOp)` / `InterceptTest(TestOp)` (`std.ffi.pin`/`unpin`/`errno`, `std.testing.cleanup`/`skip`: the engine runs the op; the registered fn never executes). Getting it wrong is a live starvation bug, not
  a style nit; omitting it is a compile error, which is the point.
- After merging a worktree branch: delete the branch + prune its worktree
  (`git worktree remove --force <wt>; git worktree prune; git branch -D <branch>`). Stale worktree
  `target/` dirs (~1.6G each) accumulate and fill the disk. Delete rejected branches too.
- **Two builds in parallel (two worktrees) MUST NOT share a release target dir.** Both writing the same warm
  `CARGO_TARGET_DIR` (e.g. `~/.cache/chezzi-target`) means one run's `release/chezzi` overwrites the
  other's, cargo then reports "up to date", and the binary you verify SILENTLY LACKS your change — a
  a green test run proving nothing (hit 2026-07-26). Give each concurrent run its own
  `CARGO_TARGET_DIR`, or confirm the binary really contains the change (`strings … | grep <new msg>`).
  Same family as the worktree stale-binary trap: when verifying, also beware that a `cd` into a worktree
  PERSISTS across shell calls, so a later `./target/release/chezzi` silently means the worktree's binary
  — use absolute paths for any main-vs-branch comparison.
- Unit tests live next to the code in `#[cfg(test)] mod tests`. A large suite is a directory with one
  file per topic (`src/checker/tests/`, `src/vm/tests/`, `src/vm/golden_tests/`, `src/parser/tests/`,
  `src/compiler/tests/`): shared helpers live in its `mod.rs`, and **a new test goes in the file that
  owns its topic, next to its siblings — never appended to the end of an unrelated file** (appends at
  the end of one 42k-line file were the source of most merge conflicts). No fitting file: add one.
- **A new `tests/x.rs` needs one line in a program.** `tests/programs/` holds about ten test programs;
  each joins many `tests/*.rs` files, so an edit links few programs. Add
  `#[path = "../x.rs"] mod x;` to the program whose first line names the topic
  (`tests/test_programs.rs` fails until you do). Run it with `cargo test --test <program> x::`.
  Shared helpers are in `tests/support/`: `use crate::support::spread::spread_cells;`. Files of one
  program share a process under `cargo test`, so a temp name holds the file's own word and
  `std::process::id()`. A file gets a `[[test]]` entry of its own in `Cargo.toml` only when it needs a
  feature or must be alone in its process.
- **Testing is HYBRID — write the test in Chezzi if you can, fall back to Rust only when you can't.**
  A test that asserts a program's **observable behavior** (a value, a collection, a fault message)
  belongs in the native suite **`tests/chz/`** as `test "name" { }` + `assert` (`spec/` = language behavior,
  `stdlib/` = std modules, `suites/` = nested tests and test grids, `go/` = faithful ports of
  Go's `test/chan`, license in its `NOTICE`). It runs via `chezzi test`
  and is gated by the `cargo test` gate `chz_suite_passes` (`tests/chz_suite.rs`: one test per
  subdirectory, each runs `chezzi test` as its own process, because the worker count and the runner budget
  `width::RUNNERS` are process-wide), which together run the whole suite and assert every test passes;
  `tests/chezzi_threads_cli.rs` then runs each directory again at `CHEZZI_THREADS=2`. Prefer this: it dogfoods the language and shrinks the Rust test surface. **Fault-path IS
  Chezzi-able** — `r := recover: <faulting expr>` then `assert r` is `!e` and check `e.error()`
  (don't reach for Rust just because a test expects a panic). **Fall back to Rust `#[cfg(test)]` ONLY
  for what `assert` genuinely can't express:** compile-time checker diagnostics (`rejects`/`ok`),
  token/AST/bytecode/GC internals, gc-stress rooting (`run_capture_stress`), and concurrency
  timing/scheduler behavior. A golden `tests/golden/<topic>/*.chz` + `.expected` stays fine for a print shape;
  `examples/` holds only demos that a reader learns from (`examples/README.md`).
  `tests/examples_golden.rs` runs EVERY program of both trees that has a `.expected` (discovered from disk); a
  program whose prints race declares `# golden: unordered` in its header, one that pins stderr
  `# golden: stderr`, and one that exits non-zero `# golden: exit <code>` (the exit status is
  checked in every mode, so a program that prints the right output and then faults fails).
  **That one runner is the owner of every example golden.** Do not add a
  per-example `src/vm` twin (`golden_<name>_chz_matches_expected` and the like): 195 such twins
  were deleted on 2026-12-10 because the aggregate already compared the same `.expected` from
  disk. Only the cases the aggregate cannot express stay, such as an FFI platform skip, GC
  stress, a second stream's routing, a filesystem scratch round-trip, and a hang watchdog.
  When you delete a Rust behavioral test after porting, the `tests/chz` gates must stay green. Full
  runner follow-ups: [`backlog.md`](backlog.md#tests-and-oracles); the suite's own guide:
  `tests/chz/README.md`.
- **ONE ENGINE.** The bytecode VM on its M:N scheduler is the only engine. `run_capture`/
  `run_program`/`run_file` and the golden helpers (`src/vm/golden_tests/`,
  `assert_golden_out`/`golden_entry*`) run that engine and compare against a **literal golden**. A
  helper that runs the program twice and diffs the two runs against each other proves nothing; give it
  a real expectation.
- **A CHECKER WARNING'S GATE IS DERIVED FROM THE RUNTIME, ONE PROGRAM PER SHAPE — never from the
  plausible-looking checker flag.** The checker has a non-fatal `Severity::Warning` channel
  (`Checker::warn`, `warns`/`no_warn` test helpers) and a warning's whole value is that it is TRUE
  where it fires. So before writing the predicate, enumerate the positions the rule could fire in and
  **run each one** — the warn/silent split is a measured table, not a design. Both rules on that
  channel got their gate wrong on the first attempt in exactly this way: W8-2's filed prescription
  ("a discarded carrier is a compile error at top level") was false because the RUNTIME then aborted
  there, and its recommended escape `_ := g()` turned rc=1 into rc=0 — TICKET-038 later reversed the
  runtime abort itself for exactly that reason, so the warning fires at top level too now. Two
  corollaries: derive the gate from an **exhaustive** enumeration of the compiler seam that decides it
  (W8-2's is the eight `FnComp::new` sites), and when unsure **decline** — an under-warn is a ceiling
  you can pin with a test, an over-warn teaches users to ignore the channel.
- **CORRECTNESS IS JUDGED AGAINST THE ANCESTOR — there is no engine agreement to hide behind.**
  There is one engine and no cross-engine oracle. Whenever behavior is in question, judge it against the ancestor that
  owns the feature and **run the reference program** rather than reasoning about it: **Go** for
  concurrency/interfaces, **Python** for scripting feel + `Executor`-family semantics, **Rust** for
  enums/errors/control flow. If Chezzi disagrees with the owning ancestor and the difference isn't a
  documented deliberate decision, that is a **bug**. State the ancestor's measured output; never
  defend a behavior by citing another run of Chezzi. The detectors for ACCIDENTAL divergence are the
  CPython differential (`src/difftest/`), the two-worker-count schedule differential
  (`tests/chezzi_threads_cli.rs`) and the seeded scheduler (`src/schedfuzz/`); see
  `docs/contributing/bug-discovery.md`. Corollary for any
  heuristic verdict (deadlock detection, resource caps, inference fallbacks): when unsure it must
  **decline** (hang / stay silent / ask), never emit a confident wrong answer — a missing answer is
  recoverable, a wrong one teaches distrust of every answer. Worked example: gaps row **W7-12**
  (`git log -S W7-12`).

## The binary-carrier standard

The rule for text and bytes in std. Python `requests` (`content`), Go `net/http` and `os/exec`, and Rust `reqwest` and
`Command` all give raw bytes first and text as an explicit step.

1. **`bytes` carries arbitrary data.** A value that may not be UTF-8 is `bytes`. A `str` is valid UTF-8 text.
2. **A byte-exact result keeps every field.** The result struct has `bytes` fields beside its status, headers or code. A
   bytes-only shortcut is not the only way to get the data. Do not add a text copy of a bytes field (`body_str`): it is a
   second carrier.
3. **`bytearray` is a builder only.** Freeze it with `bytes.from_iter(ba)` before you pass it to an API. A received payload is
   never a `bytearray`.
4. **No silent lossy decode.** `b.decode()` gives `str!`; `b.decode_lossy()` is for display only.
5. **The name without a suffix is the primary carrier**: `bytes` where the data can be binary, `str` where it is text only. Keep
   a `_bytes` twin where the primary is text, and give it the same power.
6. **An input that accepts text or bytes takes `BytesLike`** (`std.binary`), as a path input takes `PathLike`. A `str` encodes as
   UTF-8. So there is no overload per type.
7. **A type that moves bytes lists `io.Reader`, `io.Writer` or both**, and gives each its one method: `read_bytes(n) -> bytes!`
   (`b""` is the end) and `write_bytes(data) -> int!` (all of it, or an error). It gets `copy_to`, `lines`, `read_all`,
   `read_text` and `limit` from `Reader`. A limit on the wait is a setting of the type (`Socket.set_timeout`), never an
   extra argument. A function that takes or gives a stream uses the protocol. Not on it yet: `std.compression`, the
   `std.crypto` hashes, `std.csv`.
8. **Only the smallest part of a new std type is native.** A type over an fd is a plain struct over `std._fd`'s `Fd`:
   [`runtime-interface.md`](../design/runtime-interface.md).
