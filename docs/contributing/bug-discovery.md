# Chezzi — Bug Discovery Strategy

This page says how we find correctness bugs in the implementation before large work such as the
Cranelift JIT. The harnesses themselves (panic-fuzz, CPython differential, DSA judge, seeded scheduler)
are documented below. Live status is in
[`PROGRESS.md`](../../PROGRESS.md).

## Why this exists

Manual edge-case probing (`1.0/0.0`, `sum()` overflow) finds a few bugs. It does not scale, and it
finds only the bugs you can already imagine. Mature language implementations automate bug discovery
with adversarial input generators and independent oracles.

An oracle that runs the same code twice catches divergence, never shared wrongness. Every bug of the
June 2026 hunt was of that kind:

- `List.sum()` wrapped i64 overflow without an error.
- `nan < 1.0` faulted with a misleading message.
- Float division by zero faulted (not IEEE).

The remedy has two parts:

1. An external oracle (CPython, because Chezzi is Python-feel) catches semantic bugs.
2. Fuzzing the Rust host catches crashes (panics on malformed input) that the curated corpus never
   reaches.

## What we have

| oracle | where | what it catches |
|---|---|---|
| Golden suite | `assert_golden_out` / `golden_entry*` (`src/vm/golden_tests/`), `examples/` and `tests/golden/` programs + `.expected` | a change from a literal expected output |
| Two-worker-count differential | `tests/chezzi_threads_cli.rs` | a verdict on `tests/chz` that changes between the default worker count and `CHEZZI_THREADS=2` |
| Ported Go test/chan | `tests/chz/go/` (`NOTICE`) | channel behavior that drifts from Go on Go's own programs |
| Grammar conformance | `docs/reference/grammar.bnf`, `src/conformance.rs`, `tests/corpus/`, `cargo test conformance` | parser drift from the grammar (syntax only) |
| Panic-fuzz | `src/panicfuzz/`, `tests/panicfuzz.rs`, `src/bin/panicfuzz.rs` | a Rust panic or signal crash in `chezzi check` |
| CPython differential | `src/difftest/`, `tests/difftest.rs`, `src/bin/difffuzz.rs` | stdout that differs from CPython on generated programs |
| DSA known-answer judge | `judge/`, `tests/judge.rs` | wrong answers on Library Checker and CSES problems |
| Seeded scheduler | `src/schedfuzz/`, `src/vm/sched_seed.rs`, `src/bin/schedfuzz.rs` | hangs, panics, exit-code or output changes under explored schedules |
| Adversarial review | `/kit:review` (prosecute, defend, judge) | defects in a known change (not a discovery tool) |

`benches/run.chz` also runs paired Chezzi and Python programs, but it compares timing only.

## How real implementations find bugs

| technique | who uses it | what it catches | fit for Chezzi |
|---|---|---|---|
| Coverage-guided fuzzing (libFuzzer, AFL) | Rust `cargo fuzz`; SQLite `dbsqlfuzz`; JS `Fuzzilli` | parser and checker panics on malformed input | built as a subprocess panic-fuzzer (`src/panicfuzz/`) |
| Differential vs a reference implementation | GCC/LLVM (CSmith); JS engines | semantic bugs both runs agree on | built (`src/difftest/`) |
| Metamorphic / EMI | GCC/LLVM (Equivalence Modulo Inputs, 400+ bugs) | optimizer bugs | peephole and const-fold on vs off; `x` -> `(x)`; dead-code insertion |
| Property-based (proptest, Hypothesis) | CPython, Rust | invariant breaks: `parse∘print == id`, round trips | compiler pipeline |
| Miri / sanitizers (UBSan, ASan, TSan) | Rust (Miri); Go (race detector) | UB in `unsafe`; data races | GC, FFI and the OS-thread engine |
| loom (exhaustive interleavings) | Rust concurrency libraries | races, by exploring every schedule | channels, `Shared`, `Executor`, netpoller |
| Coverage measurement | SQLite (100% MC/DC) | untested branches, mainly error paths | `cargo-llvm-cov` |
| Dogfooding real programs | every language | ergonomic, integration and missing-feature bugs | a real CLI app |

SQLite has about 600× more test code than source and injects a failure into every `malloc` and IO
path. Rust's crater runs a change against all of crates.io. The common method is automated oracles plus
adversarial input generation.

## Ranked plan

**Tier 1: closes the shared-wrongness blind spot.**

1. **Panic-fuzz the front end** (lexer, parser, checker). Built. Invariant: malformed input yields a
   clean diagnostic, never a Rust panic, `unwrap`, index out of bounds, arithmetic overflow, stack
   overflow or signal kill.
2. **Differential vs CPython.** Built. A Python shim implements Chezzi's specified divergences, so the
   allow-list stays empty and each hit is a new category to triage.
3. **Miri + ASan on the `unsafe` surface** (GC, FFI/libffi, raw pointers, `transmute`). Not built.
   Use `cargo +nightly miri test` for UB and ASan on the C-ABI paths.

**Tier 2: structural, medium effort.**

4. **`proptest` properties:** `parse∘print == id`; peephole on == off; const-fold result == unfolded
   result. Not built. The only standing schedule differential is `tests/chezzi_threads_cli.rs`: the
   curated `tests/chz` suite at the default worker count and at `CHEZZI_THREADS=2`. A generative
   version over random programs is not built.
5. **Generative grammar fuzzer** from `grammar.bnf`: random valid programs run against CPython. It
   targets the accept paths; #1 targets the error paths.
6. **TSan / loom on the concurrency engine** (channels, `Shared`, `Executor`, netpoller). Not built.
   This box has no nightly toolchain (`rustup` and `cargo +nightly` are missing), so TICKET-246 could
   not run TSan. The parallel-reader path rests on the compile-time `Heap: Sync` assertion and on
   `tests/rwshared_parallel_readers_stress.rs` at `CHEZZI_THREADS` 1, 2 and default. With a nightly,
   run: `RUSTFLAGS="-Zsanitizer=thread" cargo +nightly test -Zbuild-std --target
   x86_64-unknown-linux-gnu --test rwshared_parallel_readers_stress`.

**Tier 3.**

7. **Coverage measurement** (`cargo-llvm-cov`): find untested branches, mainly error paths, and write
   tests for them. Auto-task found bugs in the spots that had no adversarial tests.
8. **Dogfooding:** write real programs (a JSON CLI, a mini-interpreter, a log analyzer). They find
   semantic, ergonomic and missing-feature bugs that fuzzing cannot reach.
9. **Manual feature audit (agent-driven).** See the playbook below. The June 27 2026 audit found a
   `match` exhaustiveness soundness hole and namespace leaks that the differential generator cannot
   reach (it emits no generics, enums or `match`).

## Recommended starting point

Run #1 (panic-fuzz) and #2 (CPython differential) unattended. Together they cover crashes and wrong
answers. Triage a finding with `/kit:debug`, then fix it and run `/kit:review`.

Pre-JIT gate: the JIT must produce byte-identical results to the VM, so it assumes the VM semantics
are correct. The gate is one bounded sweep (W25) on the refactored core: every P0/P1 it finds is
fixed and no finding family is left open, then the JIT ABI freezes (DEC-301). Fuzz and differentially
validate the reference semantics before you write the JIT.

## Manual feature-audit playbook

Run this when the automated oracles go quiet and the language is still pre-freeze (pre-JIT). "No
fuzzer findings" means that one bug class is exhausted. The fuzzers reach a narrow surface; this
playbook attacks the rest by hand. Repeat it each session.

### The structural gap

`src/difftest/generate.rs` is correct by construction over a small surface: straight-line code and
simple non-recursive functions over `int`/`List`/`Map`/`str`/`tuple`/slicing, with conservative bounds
(no overflow, no deep nesting, no aliasing). It emits no generics, structs, enums, `match`,
closures/HOF, protocols, `T!E`/`T?`/`?`, recursion or modules. A bug in those features is invisible to
the CPython differential, and most real bugs live there.

### Bug taxonomy

Use this list as the "what am I hunting" checklist:

- **Feature does not work as documented.** Example: `match` accepts a non-exhaustive arm set, then
  faults at run time (a soundness hole: `check` passes, the program traps).
- **Namespace pollution / name leak.** A builtin name resolves without its `import` (`Socket` with no
  `import std.net`), or a redeclared builtin type gives self-contradictory diagnostics (`expected
  return type Socket, found Socket`).
- **Import / path resolution.** A module resolves to the wrong file, fails for a file that exists, or
  depends on the cwd; a module's top level runs twice; a transitive chain blames the wrong file.
- **Numeric / scalar edge cases.** Overflow at a seam the fuzzer skips (`*`, `pow`, shifts,
  `abs(MIN)`), float formatting (`-NaN`), div/mod sign rules, slice steps, unicode indexing,
  aliasing and copy semantics.
- **Unintended feature from a bug.** An accepted form the spec never sanctioned. Users will rely on it,
  then it breaks.
- **Diagnostic-quality bugs.** Wrong or misleading error text (`"earlier push"` when there was none),
  even when the accept/reject decision is correct.
- **Hidden / latent.** Passes every test because no test reaches the angle. Surface these before a JIT
  freezes them into native code.

### The procedure

1. **Measure the blind spot first.** Read `src/difftest/generate.rs` (`Features`, `gen_*`). The
   features it still does not generate are your target domains. Do not re-hunt a covered domain.
2. **Build, then fan out.** Run `cargo build --release`. Dispatch one agent per feature domain in
   parallel (`superpowers:dispatching-parallel-agents`). Use the domains below.
3. **Per-agent protocol** (put it in every prompt):
   - Read the spec first (`docs/reference/syntax/`, `docs/reference/spec/`, and `chezzi docs std`)
     to tell a bug from intended design. The intended divergences from
     Python (i64 not bignum, truncating `/` and `%`, static typing) are not bugs. Silent wrapping, UB,
     or a run-time fault on an accepted program is a bug.
   - Write tiny `.chz` probes, one angle each.
   - Run `run` and `check`. For concurrent code, run again under `CHEZZI_THREADS=1` and
     `CHEZZI_THREADS=2`. A verdict that changes with the worker count is a bug. Where the semantics
     should match Python, diff against `python3`. Where they should match Go, write and run the Go
     program.
   - Report only reproduced findings: minimal repro, exact command, EXPECTED (cite the spec), ACTUAL
     (quoted), whether the worker count changes it, severity. Report "clean" with the angles covered
     when an angle finds nothing.
4. **Root-cause pass before any fix.** Group the confirmed findings by the fact they share. For each
   group, find every place that decides that fact, the grid it spans, the broken cells, and how many
   past tickets patched the same class. Method: [`lessons.md` §1](lessons.md). Worked example:
   wave 16 (12 P0/P1 findings -> 5 families; 34 of 51 earlier fixes were point patches). Show the write-up to the owner before you file.
5. **File one structural ticket per family**: delete the duplicated decision, add the single source,
   land one whole-grid test. The pipeline's planning stages reject a point patch in a systemic family.
   Fix directly only an isolated defect with no sibling copies (a one-site arithmetic guard, a stdlib
   edge). Order the tickets by file seam, so that two tickets that edit the same code never run at the
   same time.

### Domain checklist

| domain | high-value angles |
|---|---|
| **Generics** | turbofish at declaration vs use site; nested (`Map[str,List[int]]`); return-only parameter inference (`empty[T]()`); generic methods and static methods; protocol bounds and a bound method called on a type parameter; recursive generic enums; arity mismatch -> clean error, not panic |
| **`match`/enums** | exhaustiveness with guards (`A if c` must NOT close A) and refutable payloads (`?0`, `Pair(0,y)` must NOT close); a nested single-variant pattern IS irrefutable; or-pattern binding consistency; redundant arms; range patterns; divergent arms of a match expression |
| **Closures/defer/recover** | loop-variable capture (a fresh cell per iteration, never late binding); by-reference capture (a closure write is visible outside); a plain capture into a `spawn` is a per-task copy; escaping closures; a `defer` block sees the latest value, `defer f(x)` evaluates args eagerly; `recover` catching overflow, index and div0; re-panic inside `recover` |
| **Namespace/import gating** | redeclare a builtin type (`struct int`, `List`, `Shared`, `range`); a bare std type without `import` -> import hint; `import X from M` for a pure type; shadowing a builtin name by a variable, parameter, type parameter or field |
| **Import/path resolution** | cwd sensitivity; nested `chezzi.toml` (entry root and import root must agree); dotted paths; a directory and a file with the same name; diamond re-import (the top level runs once); a local module that shadows a `std.*` name; entrypoint `:fn` suffix forms; transitive-error attribution |
| **Numeric/string/collection** | overflow at `*`, `pow`, shifts, `abs(MIN)`, fold; float `-NaN` through a format spec; div/mod sign and by-zero; slice negative step, out of bounds, step 0; unicode index and len; aliasing (`b := a`, list of lists, a captured list mutated); NaN/inf in sort, keys and compare |

### Procedure gotchas

- **Check the CLI with `cargo run --release --bin chezzi -- …`, never a hard-coded `target/` path.**
  Auto-task worktrees redirect `target-dir` to `~/.cache/chezzi-target`; main builds to `./target`. A
  hard-coded path can serve a stale worktree binary and show a fake bug. `cargo build` can print
  "Finished" while the artifact on disk is stale. The repo has four binaries, so `cargo run` needs
  `--bin chezzi`.
- **A passing `ok()`/`check_src` unit test does not prove the CLI correct.** `check_src` runs no
  desugar and one module. The CLI runs `build_graph` (with desugar), then `check_graph` (module-scoped
  keys). Guard a finding with `check_entry`/`entry_ok`, which go through both, and confirm it on the
  CLI binary.
- **Prove each fix against its neighbours: an over-broad fix over-rejects.** Two fixes once closed the
  reported hole and also rejected a legal neighbour (a nested single-variant match; a push on a bound
  parameter). Add a failing-then-green test for the boundary case the fix must NOT break.
- **A green golden suite is necessary, not sufficient.** It proves the VM matches its own recorded
  output. The spec and CPython are the external check for shared wrongness.

## Load hygiene for synthetic-load experiments

Run each synthetic-load generator (a loop that spawns `chezzi` processes, a `yes`, any CPU hog for a
measurement) under one named scope:

```sh
systemd-run --user --scope --unit=<name> -- bash -c 'while true; do ...; done'
```

Tear it down with:

```sh
systemctl --user stop <name>
```

Do not start one as a bare background `while` loop. `pkill -9 -f "<pattern>"` kills the processes the
loop spawns, not the loop, and the loop respawns them. Every later measurement then runs under load
that nobody intended (gaps row **W15-8**).
`systemd-run --scope` puts the whole tree, loops included, in one cgroup that `systemctl stop` removes.

## Chezzi — Bug-Discovery Harnesses

The four mechanical oracles. The strategy, the ranked plan and the manual audit playbook are
above in this file.

## Panic-fuzz harness (`src/panicfuzz/`)

A seeded, dependency-free generator emits adversarial and malformed inputs. The harness feeds each one
to `chezzi check <tmpfile>`, the full front end (`resolver::build_graph` -> `checker::check_graph`:
lexer, parser, checker). Invariant: **malformed input yields a clean diagnostic, never a Rust panic or
a signal crash.** It has the same structure as `src/difftest/`: its own `xoshiro256**` RNG and the
same reader-thread + `try_wait` + kill-on-timeout subprocess code. A `#[path]` include wires it into
the `tests/panicfuzz.rs` CI gate (seeds `0..2000`) and the `src/bin/panicfuzz.rs` long-runner.

**Why a subprocess harness and not `cargo-fuzz`:**

- This environment has no nightly, `rustup` or `cargo-fuzz`.
- A subprocess catches more crash classes than in-process `catch_unwind`. It sees a signal kill
  (SIGSEGV, SIGABRT, and stack overflow, the most likely deep-parser crash) as an exit code of `None`,
  and a Rust panic by the `panicked at` marker on stderr. `catch_unwind` cannot catch a stack overflow.
- `src/lib.rs` makes an in-process target possible. The harness keeps the process boundary for the
  stronger classification.

**Classification** (`src/panicfuzz/run.rs`):

| outcome | meaning | finding? |
|---|---|---|
| `Clean` | exit 0, or non-zero with a clean diagnostic and no panic marker | no |
| `HostPanic` | stderr contains `panicked at` | **yes** |
| `Crash` | exit code `None`: killed by a crash signal | **yes** |
| `Timeout` | killed at the wall-clock budget (a slow input) | no |
| `HarnessError(String)` | the child did not spawn, or the input could not be staged to a temp file | no, but **fatal** |

Both callers (`tests/panicfuzz.rs`'s `fuzz_range_cfg`, `src/bin/panicfuzz.rs`) abort on a
`HarnessError` instead of scoring it. The bin exits **2** for it and **1** for real findings, the same
contract as `difftest` (gaps rows **W7-34**, **W7-35**). Only `HostPanic` and `Crash` count
(`is_finding()`).

**Three generators** (`src/panicfuzz/generate.rs`), each bounded to ≤ 2 KB and deterministic in
`(seed, corpus)`:

1. random UTF-8-ish byte strings;
2. a token-alphabet sampler over keyword, punctuation and operator spellings, plus random identifiers,
   numbers, newlines and braces (reaches deep parser states);
3. raw-byte mutation of the `examples/` and `tests/golden/` programs (byte flips, truncation, duplicated or removed
   lines, inserted braces, colons and indentation).

A finding reports the seed and the raw input (there is no shrink pass). Reproduce it with
`panicfuzz --seed N`. This lever never runs the VM.

```sh
cargo test --test panicfuzz                # CI gate: unit guards + fuzz seeds 0..2000
cargo build --release --bin chezzi --bin panicfuzz
./target/release/panicfuzz --seeds 0..200000   # unattended sweep (~30-50 min of subprocess spawns)
./target/release/panicfuzz --seed 12345        # reproduce one seed (prints the triggering input)
```

**Overflow blind spot in release.** `tests/panicfuzz.rs` runs the debug `chezzi` (overflow checks ON),
so it catches arithmetic-overflow panics. A release `chezzi` has overflow checks OFF, so overflow
wraps without a sign (the bin prints a NOTE). For a full overflow sweep, rebuild with
`RUSTFLAGS="-C overflow-checks=on"`. Signal, segfault and explicit-panic crashes show in both profiles.

### Depth: an axis the byte/token fuzzer does not certify

The generators never nest one grammar production thousands of levels deep, so a crash that needs
deep nesting is out of statistical reach. A manual hunt (2026-07-12) found a deeply nested `match`
pattern that overflowed the host stack (SIGABRT) because `parse_pattern_impl` had no `MAX_DEPTH`
guard. "Zero fuzzer crashes" does not certify the depth axis.

Current guards:

- `parser::tests::max_depth_boundary_accepts_then_rejects` (`src/parser/tests/review_panel.rs`)
  bisects the accepted nesting count for each of the seven guarded productions (parens, lists, calls,
  blocks, unary, generic types, match patterns). It asserts that `k` parses and `k+1` is rejected with
  `"too deeply"` (never a host abort), and that `k >= 200` (CPython 3.14's limit) for the four
  comparable forms. It measures the boundary, so a wider AST node shows as a number in a failure
  message.
- `check_errors_json::worst_accepted_nesting_never_signal_crashes` (`tests/check_errors_json.rs`)
  drives `ast`, `check` and `run` over the worst program the parser accepts.
- `parser::MAX_AST_DEPTH` (16 000, `src/parser/mod.rs`) bounds the folded depth of the tree that the
  iterative binary and postfix loops build. `desugar::Walker::walk_expr` (`src/desugar/mod.rs`)
  enforces the bound on the finished tree, so a re-parsed interpolation fragment (a second `Parser`)
  cannot reset it.
- The whole front end (resolve, desugar, check, and `run`'s build and compile) runs on a large stack:
  `on_frontend_stack` / `FRONTEND_STACK_BYTES` in `crates/chezzi-syntax/src/lib.rs`. A depth cap alone
  is not enough: any cap high enough for real code still overflows the ~2 MiB LSP walker stack.

A generator that reaches these shapes is still missing, so the corpus axis stays uncertified.

Rules from this axis:

1. Crash safety has a post-parse walker depth axis apart from parse-time recursion. Run each recursive
   AST walker on a stack sized for the worst depth the parser accepts.
2. A limit's "no regression" claim is a measurement. Bisect it on the PRE-change binary against the
   worst shape: the one that spends every loop a level can spend.
3. When a bound lives on an object, ask what happens when the pipeline makes a second one. Grep every
   constructor of the type. Enforce on the finished artifact at a seam that every consumer passes.
4. When you enforce on an artifact, list every writer that can still change it after your check.
5. Check a "gone by construction" claim with a probe on the mechanism plus a negative control. A zero
   from a probe you never saw fire proves nothing.

Status: the `0..2000` gate is green. Sweeps of `0..100000` (release, overflow checks OFF) and
`0..20000` (debug, overflow checks ON) found zero panics or signal crashes.

## Differential oracle (`src/difftest/`)

A seeded generator emits a cross-language safe subset: literals, bounded-int arithmetic, bool and str
ops, `if`/`for`/`while`, non-recursive functions, list/map/index/len, and the families below. One
abstract IR (`src/difftest/ast.rs`) has two renderers, `emit_chezzi` and `emit_python`. `run.rs` runs
both and diffs stdout.

### Verdict rules

- **The diff is on raw bytes.** `Capture.stdout` is `Vec<u8>`. `from_utf8_lossy` is not injective, so a
  decoded compare would call `ff fe` and `fe ff` a `Match`. `Capture::stdout_text()` decodes only for
  the report and for the `panicked at` scan (gaps row W7-30).
- **`allowlist::MATCHERS` is empty** (W7-31). `check()` stays as the extension point. To accept a
  new divergence that is deliberately left unfixed, add a narrow matcher to `allowlist.rs` with a cited
  reason.
- **A host crash is always `HostPanic`, checked first on every arm.** `classify` looks for `panicked
  at` on Chezzi's stderr and for `chz.code.is_none()` (a signal kill), also on the both-exit-0 arm,
  because a panicking worker thread does not change the process exit code. A host crash cannot be
  allow-listed or hidden under `BothError` (W7-33).
- **A harness that never ran is fatal, not "0 findings".** `run_one` returns `RunErr::TimedOut` for a
  real timeout and `RunErr::CouldNotRun(String)` (program name + `io::Error` text) when spawn, a stdio
  pipe or `try_wait` fails. `run_sources` routes `CouldNotRun` and temp-file staging failures to
  `Outcome::HarnessError(String)`: `is_finding()` is `false`, but `tests/difftest.rs::fuzz_range`
  panics on the first one and `difffuzz` exits **2** (W7-34, W7-38).
- **Exit codes:** `0` clean; `1` findings; `2` the harness broke (bad args, an empty `--seeds A..A`, or
  a `HarnessError` such as `chezzi` not on `PATH`). Findings win: a break after a confirmed divergence
  exits `1`. On abort the run leaves the seed loop, so the `done:` line still prints how many seeds
  ran (`done: 1 of 50 seeds 0..50, 0 finding(s) [HarnessError 1]`).
- **Every sweep prints an outcome histogram.** `difffuzz` and `panicfuzz` count `kind_label(&outcome)`
  per seed: `done: 200 seeds 0..200, 0 finding(s) [Match 200]` vs `done: 20 seeds 0..20, 0 finding(s)
  [Timeout 20]` (nothing compared). There is no "too many timeouts" threshold: a verdict that cannot be
  certain must decline (W7-12).
- **The CI gates refuse to pass over zero comparisons.** libtest hides stderr on a passing test, so
  `tests/difftest.rs::fuzz_range_cfg` and `tests/panicfuzz.rs::fuzz_range_cfg` assert that the count of
  real comparisons is non-zero (`Match`/`AllowListed`/`Divergence`/`HostPanic`/`BothError`;
  `Clean`/`HostPanic`/`Crash` for panicfuzz). `Timeout` and `HarnessError` are not comparisons (W7-38).
- **A SIGKILL is not a Chezzi bug.** Both oracles capture the signal number. Only SIGILL, SIGTRAP,
  SIGABRT, SIGBUS, SIGFPE, SIGSEGV and SIGSYS are findings (`HostPanic`/`Crash`). Any other signal
  (SIGKILL from the cgroup OOM killer or `kill -9`, SIGTERM from a CI reaper) or an unknown signal
  becomes a `HarnessError` (W7-12, W7-38). Reports name the signal: `--- chezzi killed by SIGSEGV
  (signal 11) ---`.
- **A Chezzi timeout gets a second look.** `generate.rs` bounds every loop (`LOOP_CAP`, a bounded
  `for`, a mandatory `while` increment on a reserved counter). On a Chezzi timeout, `run_sources` runs
  Python. If Python exits 0, Chezzi runs once more at 3× the timeout (a guard against a loaded CI
  box), and only a second timeout becomes `Outcome::Divergence { kind: DivKind::ChezziHang, .. }`.
  Otherwise the outcome stays the non-finding `Outcome::Timeout { which: "chezzi" }` (W7-36).
- **The both-failed arm compares the shared stdout prefix.** A byte difference inside
  `chz.stdout[..n] == py.stdout[..n]` is `Outcome::Divergence { kind: DivKind::BothErrorStdout, .. }`.
  One side that prints more before its own fault stays `BothError`, because CPython fails at parse
  time with no stdout while Chezzi often fails at run time after it prints (W7-36).

### Construct coverage

Granular `Features` flags, all on in `full()`:

- **String methods** (`string_methods`): `upper`, `lower`, `replace`, `split`, `join`, `starts_with`,
  `ends_with`, `contains`. The renderers map names (`starts_with` -> `startswith`, `ends_with` ->
  `endswith`; `contains` -> `sub in recv`). A `split` `sep` is always a non-empty literal: an empty
  `sep` splits per char in Chezzi and raises `ValueError` in Python. A `replace` `old` is kept non-empty
  by choice only; an empty `old` interleaves the same way in both.
- **Slicing + negative indexing** (`slicing`): `xs[a..b]` / `xs[(a..b).by(c)]` on lists and strings
  (`xs[a:b:c]` in Python) and a negative scalar index `xs[-k]`. Both clamp out-of-range bounds and
  reject step `0`, so the generator never emits step `0` and keeps negative indices in `[-len, -1]`.
  Slice results carry `len: None`, so they are never scalar-indexed.
- **Membership** (`membership`): `x in xs`, `k in m`, `sub in s`.
- **Tuples** (`tuples`): literals `(a, b)`, positional fields (`(t).N` / `(t)[N]`), destructuring
  (`a, b := t` / `a, b = t`). The shim's `_chz_str` spells tuples (`(1, 'two', true)`). Arity is 1 to 3: a
  1-tuple spells `(1,)` and unpacks with `a, := t` (`a, = t`) in both languages since TICKET-273.
  The empty tuple `()` is not a Chezzi value.
- **Floats** (`floats`): `Add`/`Sub`/`Mul`/`Div`/`Mod` over in-scope float variables, call and index
  leaves, and literals; floats are assignable (`=`, `+=`, `-=`). Leaves are `n/8` scaled by `2^e`
  (exact), which reaches Python's scientific-notation crossover (`|x| >= 1e16` / `< 1e-4`).
  Magnitudes compose across statements, so `inf`, `NaN` and `-0.0` are reachable. Comparisons may draw
  float operands. Int↔float mixing (`1 + 2.0`, either side, 0.3 chance) needs no IR change; `MAX_BOUND`
  straddles `2^53` and the VM compares int to float exactly. Float `/` is total IEEE-754 (zero divisor
  -> `inf`/`-inf`/`NaN`); the shim's `_chz_fdiv` absorbs CPython's `ZeroDivisionError`. Float `%` is
  `fmod` (sign of the dividend, as in Rust and Go); the shim's `_chz_fmod` absorbs CPython's floored,
  raising `%` (a zero divisor or an `inf` dividend gives `NaN`).
- **Calls and indexes of every scalar type.** `gen_bool`, `gen_str` and `gen_float` each call
  `try_call` and `try_index`. An int argument stays a small literal, because the callee's body and
  `ret_bound` assume `|int param| <= PARAM_BOUND`.

The i64-no-overflow guarantee holds: a tuple-field read inherits the element's `tuple_bounds` and is
never emitted inside an in-loop accumulator RHS. Method, `in` and slice results carry no int value.

### Why it is not a tautology

The Python side prepends a shim that implements Chezzi's **specification**: `_chz_str` (`true`/`false`
and the Chezzi float format), `_chz_div`/`_chz_mod` (truncate toward zero, sign of the dividend),
`_chz_repr` (CPython `repr` for a string nested in a container). The Chezzi side runs the
**implementation**. The shim absorbs only by-design surface differences, never a result, so a stdout
difference means the implementation broke its contract. `oracle_detects_real_divergence` proves the
harness catches a real divergence (raw Python `%` vs Chezzi `%` on negatives).

A shim that encodes a divergence hides it: a detector written to mirror the implementation cannot see
a bug in what it mirrors. When a divergence is fixed, make the shim arm the identity (W7-25).

**Correct by construction.** Each generated program is well-typed and in scope, each divisor is
non-zero, each index is in range, and `generate.rs` bound tracking keeps every int in a safe window. A
Chezzi fault is therefore a real bug. Deliberate overflow testing is the opt-in metamorphic mode (P5):
a Chezzi recoverable panic vs a Python bignum is a separate outcome, not a stdout diff.

```sh
cargo test --test difftest                 # CI gate: P0 probes + fixed seed range (reproducible)
cargo test --test difftest -- --ignored    # heavier sweep (fuzz_full_heavy, seeds 0..3000)

cargo build --release --bin chezzi --bin difffuzz
./target/release/difffuzz --seeds 0..100000          # unattended fuzz (full features)
./target/release/difffuzz --seed 12345               # reproduce one seed (prints both sources)
./target/release/difffuzz --seeds 0..5000 --floats   # floats (on by default; explicit here)
```

A finding prints the seed, both sources and both captures. Reproduce it with `--seed N`, then triage it
with `/kit:debug`, fix it and run `/kit:review`.

## DSA known-answer harness (`judge/`)

The differential generator avoids overflow, recursion and anything outside a cross-language subset.
Real algorithms live at those edges. The judge runs hand-written competitive-programming solutions
(deep recursion, big-int boundaries, heavy `List`/`Map`/`Set` churn, grids, slicing) against known
answers, so its oracle depends on neither the VM nor CPython.

- **Library Checker** (`judge/lc/<problem>/solution.chz`): about 250 data-structure and algorithm
  problems from [library-checker-problems](https://github.com/yosupo06/library-checker-problems),
  pinned to one commit. The harness clones it into `judge/vendor/` (gitignored), builds each
  problem's random and edge cases with its `generate.py` (g++), and judges each answer with the
  problem's own checker. The correct answers come from its C++ reference solution.
- **CSES samples** (`judge/problems/<slug>/`): 12 hand-written solutions with their committed public
  samples, judged by token compare. This is the fast cargo gate.
- **The harness is a Chezzi program** (`judge/run.chz`). It runs each case with
  `sh -c "timeout N chezzi run solution.chz < case.in"` (`std.process` cannot pipe stdin yet), so a
  hang (`TIME`), crash or host panic (`PANIC`) stays isolated.

How to run it, add a problem and read the verdicts: [`judge/README.md`](../../judge/README.md).
`tests/judge.rs` runs the samples on every `cargo test`; `cargo test --release --test judge --
--ignored` runs the full sweep.

## Seeded scheduler oracle (`src/schedfuzz/`)

The other oracles never vary the schedule. The two-worker-count gate (`tests/chezzi_threads_cli.rs`)
is two fixed schedules. Before this oracle, a person found each scheduler and netpoller race (W8-7,
W8-8, W11-4, W13-26/27/28, W15-1) by running a hand-built program against Go.

**How it works.** `CHEZZI_SCHED_SEED=<u64>` (`src/vm/sched_seed.rs`) takes every free scheduler choice
from a seeded PRNG: which fiber a pop returns, the step-0/steal cadence, `handoff_wake`'s `runnext`
coin flip, the reds refill. At `CHEZZI_THREADS=1` the same seed replays the same schedule (see the
replay limit). At `CHEZZI_THREADS>=2` it also injects random yields, spins and sleeps at each sync
point, to widen real OS-thread race windows (the loom/shuttle pattern). A preempted permit holder
hands over at each slice under a seed (`width::handover_due`). The watcher of long `extern` calls
(`src/vm/sysmon.rs`) stays on: a C call that lasts longer than one watcher tick (20 us) is a
wall-clock event, as a timer is, so a seeded replay is exact only for C calls shorter than one tick.

```sh
cargo build --release --bin schedfuzz --bin chezzi
target/release/schedfuzz --seeds 1..33 --threads 1,2,0                   # default corpus sweep (0 = default worker count; W15-1 only reproduces there)
target/release/schedfuzz --program tests/sched_seed/interleave.chz       # one program
CHEZZI_SCHED_SEED=12345 CHEZZI_THREADS=1 cargo run -- run <file>         # replay one seed without the harness
```

A finding prints `FINDING kind=<hang|panic|rc|output> seed=<S> threads=<T> program=<path> replay:
CHEZZI_SCHED_SEED=<S> CHEZZI_THREADS=<T> chezzi <test|run> <path>`. Paste the `replay:` clause to
reproduce.

**Baseline.** Each run is judged against an unseeded baseline of the same binary. `measure_baseline`
runs `BASELINE_REPS = 5` unseeded reps at the worker count of the job it judges.

- Reps that disagree on stdout only turn `check_output` off for that target; hang, panic and rc checks
  stay live.
- Reps that disagree on rc, time out or panic mark the target `UNSTABLE`, and the sweep skips it.
- `target_for` loads each sibling `.expected`; sampling alone decides whether the output check is
  trusted. `corpus()` includes each `examples/` and `tests/golden/` program with a sibling `.expected` and a concurrency
  keyword.
- `KNOWN_TARGETS` (`src/schedfuzz/mod.rs`) skips targets by file name on a default sweep (no
  `--program`), each citing its gaps row: **W15-4** (output crosses a `spawn`/`Executor` boundary, the
  documented contract), **W15-5** (wall-clock-ratio tests that flake under the sweep's own CPU load),
  and the filed bugs **W15-3**, **W15-6**, **W15-7**. `--program <path>` ignores the skip list.
- A `KNOWN_TARGETS` entry skips the whole target, including its hang, panic and rc checks. An
  output-only skip is not built.

A clean-tree sweep (`--seeds 1..17 --threads 1,2,0`, 2026-09-23) exits 0:

```
done: 177 targets, 8496 runs, 0 finding(s), 0 unstable, 11 known
```

**Replay limit at T=1.**

1. Byte-for-byte for the six wait shapes of
   `tests/sched_seed_cli.rs::the_same_seed_replays_byte_for_byte_at_one_worker`: a fiber-owned nested
   fan-out, a flat fan-out, a body `recv` on a rendezvous and on a bounded channel, a body `wait`, a
   `send` inside a native callback. 80/80 each, idle, under 8 and under 40 CPU hogs (seeds 1-8 × 10
   runs, release). A gated thread picks and draws only while it holds the runner permit
   ([`concurrency-runtime.md`](../design/concurrency-runtime.md#one-runner-budget)).
2. A measured rate for the waits in gaps row **W15-10**: an in-place nursery join, a `Shared` guard
   wait, an `Executor` join and job start, a `recv` and a `wait` inside a native callback (80/80 idle,
   a rate under 40 hogs). W15-10 carries the numbers.
3. Timers, sockets, blocking natives and eager-nursery programs are outside the RNG stream.

**Owner decision 2026-10-05: the seed is a fuzzer first.** Byte-for-byte T=1 replay is not required for
every wait kind. A wait that replays exactly stays in `FIXTURES`; seeded mode adds no seeded-only gate,
queue or park path. The W15-10 waits stay rate fixtures in `tests/sched_seed/open/`. A fix that makes
one exact ships only if unseeded runs pay nothing: release, interleaved, n >= 5,
`tests/shared_update_contention.rs`, `benches/sched/rendezvous_pingpong.chz` and
`examples/concurrency/primes_parallel.chz` at T=1/2/0 inside base's spread. TICKET-209 measured both candidate
fixes outside that spread: a direct `Shared` guard hand-off cost 7.6× at T=1 (225 ms vs 29 ms), the
exact nursery-join fix about 2× (67 ms vs 34 ms).

**Mutation testing** (release, `--seeds 1..257 --threads 1,2,0`; 0 = default, 28 cores):

| mutation | fix reverted | T=1 | T=2 | default | note |
|---|---|---|---|---|---|
| W15-1 (TICKET-166, `0ff6a8b9`) | `close()` wakes a parked netpoller op | 0/256 | 0/256 | **152/256** | only the default worker count reproduces it; unseeded is 62/64 at default, 0/64 at T=1 and T=2 |
| TICKET-128 (`owner_scope_done`) | the T=1 hang that the debug smoke test gates | 0/256 | 0/256 | 0/256 | masked on release at every count (the debug smoke gate is red on this mutation) |
| W14-39 (TICKET-135, `a5b87cb5`) | cancel-unwind orphans a nested child | **217/256** | **78/256** | 0/256 | seeded rate is lower than unseeded at T=1 (84.8% vs 100%) and T=2 (30.5% vs 46.9%) |

**Standing limit.** Seeded perturbation does not widen a race window past what unseeded OS-thread
jitter finds at the same worker count. Seeding buys a replay at T=1 only. At T>=2 real OS timing still
decides the outcome, so a seed does not reproduce a T>=2 finding; W14-39's T=2 column is a rate, not a
per-seed guarantee. Use the seed for a bisect or a CI repro. A wider net needs perturbation at more or
other sync points (not attempted).

**Found on `main`:** W15-3. A `write` parked on a `Socket` that another task then `close()`s can return
`?v` instead of TICKET-166's error, at `CHEZZI_THREADS=1`: 12/16 seeds in the first sweep, 0/10
unseeded. TICKET-166's listener-accept fix did not cover the socket write path.
