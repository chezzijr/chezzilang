# Development commands

The full command reference, moved out of `AGENTS.md` (which every agent turn reads). `AGENTS.md` keeps the core build/test/lint lines.

```sh
cargo build --release    # compile (release; the VM is only fast optimized)
# Tests: each layer is a crate (`crates/chezzi-{syntax,native,base,front,vm}`, sources under `src/`);
# the root `chezzi` crate holds the CLI, `run` and the editor.
cargo nextest run --cargo-profile suite   # FULL pre-commit suite: lib unit suite + goldens + conformance + integration + JIT parity
# ^ 20 tests at once, 5.5 to 6 min ("Time of the full suite" below; config .config/nextest.toml).
#   The `suite` profile (Cargo.toml) optimizes every crate a little: most tests start `chezzi`,
#   which takes 122 ms to start in the dev profile and 34 ms there.
#   The edit loop stays on dev: one edit rebuilds in 6 s there, in 35 s here.
cargo test --profile suite       # the same tests, one program after the other (CI runs this)
cargo test --test sched park_scale::   # one tests/*.rs file: its program (`tests/programs/`), then its name
cargo test -p chezzi-front       # one crate's tests (also -p chezzi-syntax / chezzi-native / chezzi-base / chezzi-vm)
# ^ `cargo test` includes `tests/chezzi_threads_cli.rs`: the standing schedule differential is
#   `tests/chz` (the Chezzi behavioural suite) run at TWO worker counts (default + `CHEZZI_THREADS=2`)
#   via the built binary, each its own process/pool. NOT a gate over the Rust lib tests — that
#   pool is ONE process-wide `OnceLock`, so forcing a count inside `cargo test --lib` either no-ops or
#   (worse) pins the WHOLE run's pool and starves concurrently-running tests (measured: 8
#   failures/hangs at `RUST_TEST_THREADS=4`, >54 min unfinished at `=1`) — don't re-attempt an
#   in-process version of this gate. Also NOT the Go paired-program oracle (`docs/contributing/backlog.md` "Tests and oracles"),
#   which is still unbuilt and separately planned (the seeded/interleaving M:N mode shipped under
#   TICKET-167 — see `CHEZZI_SCHED_SEED` and `schedfuzz` below).
# Test time: a test finishes well under 100 s, a third of nextest's 300 s `slow-timeout` (60 s x 5),
#   so two suites at once on one box do not push it past the limit. `.config/nextest.toml` owns the
#   300 s number. Nextest prints `SLOW [> 60.000s]` in the gate log for a test past 60 s, so a
#   growing test shows there before it times out. Split a slow grid into one test per row with
#   `grid_tests!` (`tests/support/grid_tests.rs`), or make its slow case faster. Never raise the
#   limit or add a per-test `slow-timeout` override. `tests/test_time_budget.rs` fails on a
#   `slow-timeout` line without `terminate-after = 5 }`.
cargo test --lib                 # INNER LOOP: just the lib unit suite (unit + goldens + conformance, no integration/bin)
cargo test --lib checker::       # scope to the area you're editing → seconds (use while implementing)
cargo test --features lsp --test lsp_smoke   # the feature-gated LSP server smoke test (off the default build)
# Local shortcut: `.cargo/config.toml` (git-excluded) aliases these as `cargo tfast` / `tfull` / `tlsp`.
cargo test --lib conformance   # execute docs/reference/grammar.bnf, differential-test vs the parser
cargo clippy --all-targets -- -D warnings   # lint, tests included, as CI does (must be clean before commit)
cargo run -- help        # CLI usage
cargo run -- version     # print the toolchain version (also --version / -V)

cargo run -- init my_proj                # scaffold a new project (chezzi.toml w/ entrypoint="src.main:main" + src/main.chz + a _test.chz)
cargo run -- add ../greeter              # add a path dependency, fetch it, write chezzi.lock
cargo run -- add https://github.com/alice/greeter@v0.3.0   # add a git dependency at a tag
cargo run -- fetch [--locked] [--force]  # restore .chezzi/ from chezzi.lock; --locked resolves nothing; --force re-clones a modified checkout
cargo run -- vendor [--locked]           # copy fetched packages into vendor/ (offline: needs a complete .chezzi/ and lock)
cargo run -- tokens examples/hello.chz   # token stream (M1)
cargo run -- ast    examples/hello.chz   # parsed AST (M2)
cargo run -- expand tests/chz/macro/schema_test.chz   # run the macros, print each expansion in source order
# ^ one line per expansion: `<line>:<col> @<macro> -> <returned source>` (a `@generated_by` member
#   reads `@generated_by(m) <member>`). It type-checks nothing after expanding (use `check`). The
#   source is the macro's own `to_source()` of the value it returned, so splice hygiene shows later:
#   a `$`-marked binder reads `v$1` here and is spliced as `v$1$0`
cargo run -- check  examples/hello.chz   # type-check only (M4); --errors=json for machine output
# ^ json objects are {file?, line, col, end_line, end_col, severity, message, help?}; `file` is
#   OMITTED when the span has no module coordinate (never a claimed-wrong path); severity is "error"
#   or "warning" (a warning is non-fatal — reported, exit code unchanged); `help` is a "did you mean
#   '<name>'?" near-miss suggestion on a method/field/unknown-name/module-member/enum-variant miss,
#   OMITTED when there is none
cargo run -- run    examples/hello.chz   # type-check + run on the VM, OS-thread engine (default, M5)
# ^ --errors=json puts warnings AND errors in the one check-shaped array, as stdout's FIRST line,
#   ahead of the program's own output; plain-text `run` keeps warnings on stderr, unchanged
cargo run -- run                         # no file → run the manifest [project] entrypoint (walks up for chezzi.toml)
cargo run -- build examples/hello.chz -o target/hello   # one file with chezzi and the program (Linux); the tests are `cargo test --test cli build_cli::`
cargo run -- run --parallel examples/concurrency/primes_parallel.chz   # accepted no-op alias (the M:N engine is the only engine)
cargo run -- run --threads=4 examples/concurrency/primes_parallel.chz  # size the OS-thread pool (0/omitted = all cores; env CHEZZI_THREADS)
cargo run -- test tests/chz/             # run every test in *_test.chz (M20); file or dir, default cwd
cargo run -- test --jobs=1 tests/chz     # one file after the other in one process; the default is min(cores / 2, 16) files at once, each in a process of its own. A Rust test that runs a whole directory passes a fixed `--jobs`
CHEZZI_THREADS=4 cargo run -- test tests/chz   # `test` sizes the same pool as `run`, env-only (no `--threads` flag on `test`)
CHEZZI_SCHED_SEED=<u64> cargo run -- run <file>   # seeded scheduler mode (TICKET-167): replay at T=1 (byte-for-byte for body channel waits and a callback `send`; W15-10 lists the rest), perturbation at T>=2; a failing run reports its seed on stderr
CHEZZI_GC_STRESS=1 cargo run -- run <file>   # request a collection at every instruction boundary (`run` and `test`); each one stops every thread of the run, so a wait that keeps its GC token hangs and a missing GC root faults
CHEZZI_HEAP_STATS=1 cargo run -- run <file>  # after the run, on stderr: `[heap-stats] peak_live_bytes=<n> size_of_value=<n> stw=<stops of the world> stw_max_us=<longest stop, from the request until the world restarts, the collection included>`
CHEZZI_SCHED_STATS=1 cargo run -- test <file|dir>  # after `run` or `test`, on stderr: `[sched-stats] workers=<n> demotes=<m> deadlocks=<d> wakes=<w> ticks=<t>`: the worker count that sizes the run's scheduler and the runner budget (CHEZZI_THREADS, or all cores), how many workers demoted (a wait that could not park: stdin, an FFI callback, a map/set probe hook), how many times every task of a run was asleep, how many times an idle or spinning worker was woken (a worker wait that returned without timing out), and every 5 ms re-arm or poll wakeup a wait took to notice a halt (a demoted socket wait; a listed idle worker's 5 ms permit wait is not counted). `test` prints one line for all its files, whatever `--jobs` is; a file whose process died is not in it
cargo build --release --bin schedfuzz --bin chezzi && target/release/schedfuzz --seeds 1..33 --threads 1,2,0   # long-running seeded-scheduler sweep over tests/chz + concurrency programs of examples/ and tests/golden/ (0 = default worker count too — W15-1 only reproduces there); see docs/contributing/bug-discovery.md "Seeded scheduler oracle"
cargo run -- docs                        # print docs: no topic = full LLM reference bundle; `docs <topic>` = one (spec/syntax/concurrency); `docs std` / `docs std.<module>` = generated stdlib index/page; `docs topics` lists them

cargo run -- run benches/run.chz         # Chezzi-vs-CPython bench harness (see docs/contributing/benchmarks.md)

cargo install --path . --features lsp --bin chezzi-lsp        # editor LSP server → ~/.cargo/bin (neovim/lvim setup: editors/README.md)
# ^ RE-RUN this after ANY lexer/checker/grammar change: the installed binary is a snapshot, so
#   editors keep serving stale diagnostics/highlighting until you reinstall (it's the auto-extend seam).
cargo build --features lsp --bin chezzi-lsp                    # …or build in place → target/debug/chezzi-lsp (off the default build)
cargo test --test guards editor_nvim  # the Neovim runtime files in editors/nvim, through a headless `nvim` (skipped with no `nvim` on PATH)
UPDATE_EDITOR_ASSETS=1 cargo test --test guards editor_tmlanguage    # regenerate the VSCode TextMate grammar (single-sourced from the lexer)

# Cranelift JIT (DEC-301; the `chezzi` crate's default engine since 2026-12-08).
cargo build --release                # includes the JIT; `CHEZZI_JIT=0` runs the interpreter
CHEZZI_JIT_HOT=0 chezzi run f.chz    # test switch: compile a proto on its first entry (default: when it is hot)
cargo build --release --no-default-features   # the small interpreter-only binary (~17.6 MB)
cargo test --no-default-features     # the interpreter-only suite (the parity gate compiles out)
cargo run -- run fib.chz             # compiles hot code; the interpreter runs the ops without a lowering
cargo test -p chezzi-vm --features jit --lib jit::tests  # fib parity, non-int bail, defer trampoline
cargo test --profile suite --test jit_parity  # both engines on tests/chz + the CPython corpus, default and T=2
# ^ the root crate defaults `jit` on, so the full suite runs the parity gate too (45 s alone).
#   `chezzi-vm` keeps the feature opt-in for a library embedder. A test build has debug assertions in
#   both profiles and reads CHEZZI_TEST_DEBUG_BINARY=1.
```

CI (`.github/workflows/ci.yml`) runs three jobs. `test` is the default-feature clippy +
`cargo test --profile suite` (with the JIT and the parity gate) + conformance + release build; `jit` spells the same
configuration out with `--features jit` (feature clippy, parity gate, release build) and keeps the
required status check name; `interpreter` runs clippy, `cargo test` and a release build with
`--no-default-features`, so the small build is still gated. It stays on the dev profile: there a stack
overflow shows that the smaller frames of an optimized build hide. `.github/test-runner.sh` runs the
`cli`, `jit_parity` and `timing` programs one test at a time, because a GitHub machine has 4 cores. All run on every push/PR; branch
protection must require them for a red gate to block a merge.

> Flags go **before** the file path; anything after the file is passed to the program.
> `chezzi run` with NO file argument runs the project manifest's `[project] entrypoint` (a dotted
> module path with an optional `:function` suffix, e.g. `"src.main:main"`): the project root is found
> by walking up from the cwd for `chezzi.toml`, the module resolves root-relatively and runs
> top-to-bottom, and with a `:function` suffix that function is then called (missing/non-function =
> clear error). Without the suffix the module top-level runs only. `chezzi run <file>` runs that file
> (top-level only, scripting model).
> `chezzi run` runs the VM on its real-thread OS-thread (M:N) scheduler. That is the **only** engine;
> `--parallel` is kept as an accepted no-op alias for it.
> `--threads=N` (or env `CHEZZI_THREADS`) sizes the worker pool — `0`/omitted = all cores, and the flag
> wins over the env.

# Build times

The refactor (`docs/contributing/owners.md`, file splits, crate split) is judged by these numbers. Re-run the
probe after each stage and add a row. Do not compare numbers from different machines or loads.

Probe: insert one comment line in the middle of the file (it shifts every span after it, as a
real edit does), build, restore the file. Median of 3 for dev rows, one run for release rows.
Target dir on `/home` (not tmpfs); `.cargo/config.toml` caps `jobs = 4`. Box: 28 threads, 15 GB.

## 2026-10-15 baseline (one crate, 238,695 lines in `src/`)

| Edited file | `cargo build` (dev) | `cargo test --lib --no-run` | `cargo nextest run --no-run` | `cargo build --release` |
|---|---|---|---|---|
| `checker/sig.rs` | 6.0 s | 10.0 s | 20.0 s | **67.3 s** |
| `checker/tests.rs` | 0.2 s | 8.7 s | | |
| `parser/mod.rs` | 4.0 s | 8.9 s | | |
| `vm/arith.rs` | 4.9 s | 9.8 s | | |
| `lexer/mod.rs` | 4.6 s | 9.6 s | | |

- A `touch` with no content change gives about the same dev numbers (4.1–4.2 s): dev incremental
  is already cheap. **The release build is the cost**: every `tests/chz`
  run builds `--release --bin chezzi`, and release has no incremental cache.
## 2026-10-15 stage 1: `chezzi-syntax` crate (lexer, ast, parser, fmtspec, printable, slice)

| Edited file | `cargo build --release` |
|---|---|
| `checker/sig.rs` | 64.9 s (was 67.3) |
| `parser/expr.rs` | 66.9 s |
| `vm/arith.rs` | 66.6 s |

Stage 1 saves 3.5%: the syntax layer is about 21k of 238k lines, and the cost is the codegen of the
201k-line cycle that stays one crate (checker ↔ compiler ↔ vm ↔ native ↔ resolver ↔ desugar).
Stage 2 (below) cuts that cycle.

- Release with `CARGO_PROFILE_RELEASE_INCREMENTAL=true`: cold 68 s, first real edit **36.8 s**.
  Not adopted: incremental release splits codegen into more units, which can slow the VM; it
  needs a benchmark run (`docs/contributing/benchmarks.md`) before it can be the default.

## 2026-10-16 stage 2: six crates (`syntax` ← `native` ← `base` ← `front`, `vm` ← `chezzi`)

Interleaved probe: the pre-split commit (`98fafb22`, one crate plus `chezzi-syntax`) in a worktree
inside the repo and the split tree, one edit each in turn, so machine load hits both sides.

| Edited file | `cargo build --release`, before | after |
|---|---|---|
| `checker/sig.rs` | 63.5 s, 63.6 s | **45.3 s, 45.2 s** (−29%) |
| `vm/arith.rs` | 63.6 s, 63.1 s | **52.5 s, 36.6 s** (−17% to −42%) |

- A front-end edit no longer recompiles the VM, and a VM edit no longer recompiles the checker.
- `cargo test --workspace --no-run` after an edit is dominated by relinking the ~60 binaries in
  `tests/` against the `chezzi` crate, and on this box it varied 3–5× between back-to-back runs
  (19–111 s for one edit), so no before/after claim is made for it. One earlier run, not interleaved and so only a hint,
  measured a test-file edit at 6.0 s (`checker/tests/basics.rs`) and 4.7 s (`vm/tests/lang_basics.rs`)
  against 18.3 s and 11.6 s before. The scoped loop `cargo test -p chezzi-front --no-run` after a checker edit is
  8.2 s.

## 2026-12-30: 175 test programs joined into 14

`cargo test --profile suite --no-run --tests -j 14` after the probe's edit of `checker/sig.rs`, load average 7 to 11:
**56.3 s, 63.2 s, 70.0 s**. Before the join the same build took 144 s, 1,154 s of its 1,407 s of unit time in the
integration test programs. After an edit of one `tests/*.rs` file, its program builds in 1.4 s (`sched`, 9,000 lines).

# Time of the full suite (2026-12-30)

`cargo nextest run --cargo-profile suite`, tests only, 28 cores, 15 GB. Another session worked on the box in most runs.

| state | tests at once | time (s) |
|---|---|---|
| dev profile | 8 | 1,378 |
| `suite` profile | 8 | 470, 550 |
| and the slow grids split, a rejected program started once, the parity gate in the suite | 8 | 518 |
| the same | 14 (4 in `timing`) | 466 |
| and `timing` first | 14 (6 in `timing`) | 383 |
| the same | **20 (6 in `timing`)** | 326, 327, 328, 357, 367 (all green) |
| before `timing` first | 20, 24 | 367, 371 |

At 20 the CPU is 94% busy, so more tests at once gain nothing: what is left is the CPU time of about 24 ms per start of
`chezzi`. Peak memory 2.1 GB. The parity gate alone: 45 s, 803 s before (dev profile, `--jobs=1`).

# Time of `chezzi test` with files at the same time (2026-12-29)

`chezzi test --jobs=N tests/chz` (370 files, 2,997 tests), release, base `65fc5965` + plan `2026-12-29-test-blocks`,
28 cores, 15 GB, 3 runs each, load average 3 to 16. Memory is the `memory.peak` of a cgroup with every process of the run
(`systemd-run --user --scope -p MemoryMax=8G`).

| `--jobs` | wall time (s) | peak memory (MB) |
|---|---|---|
| 1 | 61.1, 61.4, 61.5 | 549, 492, 479 |
| 4 | 17.9, 18.0, 18.0 | 485, 493, 516 |
| 8 | 11.4, 11.4, 11.5 | 701, 706, 736 |
| 14 | 10.9, 11.0, 11.0 | 722, 724, 819 |
| 20 | 10.8, 10.8, 10.9 | 844, 846, 858 |
| 28 | 10.7, 10.8, 10.8 | 1,020, 1,070, 1,075 |

From 14 on, the slowest file alone sets the time (`cancel_join_and_defer_fault_test.chz`, 10.0 s). So the default is half of the cores, at most 16
(`default_jobs`, `src/test_runner/jobs.rs`): 14 here.
