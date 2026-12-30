# Chezzi — Agent Guide

Chezzi is a fast, statically-typed, Python-feel scripting language, hand-built in Rust.
Docs index (every doc, by audience): **[`docs/README.md`](docs/README.md)**. Language reference, one folder of chapter files per topic: **[`docs/reference/`](docs/reference/)** (`spec/`, `syntax/`, `concurrency/`); the stdlib reference is generated from `std/**/*.chz` by `chezzi docs std` / `chezzi docs std.<module>`. Canonical grammar: **[`docs/reference/grammar.bnf`](docs/reference/grammar.bnf)** (executed + drift-checked by `cargo test --lib conformance`). Progress tracker: **[`PROGRESS.md`](PROGRESS.md)**. Bug-discovery strategy (fuzzing / CPython differential / sanitizers, pre-JIT): **[`docs/contributing/bug-discovery.md`](docs/contributing/bug-discovery.md)**. Hard-won engineering rules (distilled from working memory — read the section for the area you touch): **[`docs/contributing/lessons.md`](docs/contributing/lessons.md)**. **Where each fact lives (its one owner) and which file owns each topic: [`docs/contributing/owners.md`](docs/contributing/owners.md) — read it before you grep.** The docs are also emitted by the CLI: `chezzi docs <topic>` / `chezzi docs` (full LLM bundle).

This file is the one owner of project agent instructions. `CLAUDE.md` is a symlink to it, so
Claude Code and OpenCode read the same text. Global rules (commit hygiene, plan/session rules)
are in `~/.config/opencode/AGENTS.md`; a project rule here wins where the two disagree.

## How we work

The agent implements directly. Ship working, tested code each session.

- Write real implementations, not `todo!()` stubs.
- Every milestone lands with passing tests and a clean `cargo build` / `cargo clippy`.
- Each compiler phase is its own module under `src/`. Keep modules focused.
- Verify before claiming done: run the tests and the relevant `chezzi` subcommand, show real output.
- Keep `PROGRESS.md` current after each session; commit in conventional, single-line messages.
- **Docs are part of the change, not a follow-up.** When a change adds/alters/removes observable
  behavior — syntax, stdlib/builtin surface, engine semantics, a flag, a limit lifted/added, or a perf
  delta — update the affected `.md` in the **same commit**: `PROGRESS.md` always, plus as relevant
  the chapter that owns the topic under `docs/reference/{syntax,spec,concurrency}/`,
  the `std/*.chz` declaration doc comments (which generate `chezzi docs std.<module>`),
  `docs/reference/grammar.bnf`, `docs/design/roadmap.md`, `docs/contributing/benchmarks.md`. Grep the docs for any now-stale claim about what you changed (`deferred`,
  `experimental`, `not yet`, `follow-up`, `mooted`) and fix or delete it. A green build with stale docs
  is not done.
- Match the existing code's style and patterns; reuse before adding new abstractions.
- **Derive, don't mirror.** Every fact has one owner and everything else reads it. Before fixing a
  bug, ask **"which duplicate does this delete, or which single source does it add?"** — never add
  another copy, clause or veto next to the failing site in a family that already has sibling fixes.
  A new "Mirrors the checker's …" / "keep in sync with …" comment, or a drift test with an exemption,
  is a red flag. Family fixes land with one test that enumerates the whole grid. Why and where:
  `docs/contributing/lessons.md` §1.

## Workflow per milestone

1. Implement the milestone (types, logic, wiring) in its module.
2. Add tests — **prefer Chezzi** (`tests/chz/`, see the testing-policy convention below); Rust
   `#[cfg(test)]` only for what `assert` can't express; a golden `examples/*.chz` for print-shape demos.
3. `cargo test` + run the milestone's `chezzi` subcommand to verify end-to-end.
4. Update `PROGRESS.md`, commit, move on.

## OpenCode workflow

- **Plan files stay outside the repo**: `~/.claude/plans/<YYYY-MM-DD>-<slug>/plan.md`, next to its
  `research.md`. Never `git add` them. Keep a `## Status` section current — it is the handoff note
  after a context reset. Re-read the active plan before continuing a resumed session.
- Non-trivial work: write or update the plan before editing code; small fixes go straight in.
- Use the `question` tool for 2–4 discrete choices, recommended option first.
- Use subagents for broad exploration and for the pre-commit review; parallelize independent
  reads/searches in one message.
- Pre-commit review: spawn adversarial reviewers (prosecutor / defender / judge) that must prove a
  finding with `file:line` and a mechanism before it reaches the user. Apply critical and high
  findings; skip the pass only for a typo, a rename or a comment-only change (say so).
- Keep state in files, not in chat: the plan's `## Status`, `PROGRESS.md`, or a handoff note in
  `~/.claude/plans/`.

## Commands

```sh
cargo build --release            # compile (the VM is only fast optimized)
cargo nextest run --cargo-profile suite   # FULL pre-commit suite: lib + goldens + integration + JIT parity
cargo test --profile suite       # the same suite, one test program after the other (CI runs this)
cargo test --test sched park_scale::      # one tests/*.rs file: its program (tests/programs/), then its name
cargo test --lib                 # inner loop: the lib unit suite
cargo test --lib checker::       # scope to the area you edit -> seconds
cargo test -p chezzi-syntax      # one crate's tests: chezzi-syntax (lexer, ast, parser), chezzi-native,
cargo test -p chezzi-front       #   chezzi-base, chezzi-front (resolver, desugar, checker, compiler),
cargo test -p chezzi-vm          #   chezzi-vm; the root `chezzi` crate holds the CLI, `run`, the editor
cargo test --lib conformance     # execute docs/reference/grammar.bnf, differential-test vs the parser
cargo clippy -- -D warnings      # lint (must be clean before commit)
cargo run -- check examples/hello.chz   # type-check only; also: run <file>, test <file|dir>
```

Flags go **before** the file path. Every other command (`--errors=json` shapes, `--threads`,
`CHEZZI_SCHED_SEED`, `schedfuzz`, the LSP build, editor assets, benches) is in
**[`docs/contributing/dev-commands.md`](docs/contributing/dev-commands.md)**.

## Conventions

One line per rule. The full text is in **[`docs/contributing/code-conventions.md`](docs/contributing/code-conventions.md)**:
before you change an area a rule names (native fns, checker warnings, tests, enums, std modules),
read that rule's entry there.

- Commits: single-line conventional (`feat:`, `fix:`, `chore:`, `docs:`, `test:`). No body.
- Each compiler phase is its own module under `src/`: `lexer` → `parser` → `ast` → `desugar` → `checker` → `compiler` → `vm` (the engine of record), plus `native` (builtins / std), `resolver` (module paths), `base` (what both the front end and the VM read: bytecode, hooks, message words) and `run` (the CLI's run drivers). The VM never calls the checker or the compiler; a driver hands it a `Program`. Each layer is its own crate (`crates/chezzi-{syntax,native,base,front,vm}`, sources still under `src/`, included by `#[path]`): an edit rebuilds only its crate and the crates above it. A test that must run a program lives in `chezzi-vm` (it dev-depends on the front end) or calls `compiler::run_for_tests` in the front end. Each phase is split into one file per topic: `docs/contributing/owners.md` maps each area to its files.
- Keep modules small and single-purpose: one topic per file, a first line that names it, at most 2,500 lines (3,500 for a test file). `cargo test --test guards source_layout` enforces it and checks `docs/contributing/owners.md`.
- **No wildcard arm on an enum in library or binary code.**
- **New builtin types/ctors/fns go in their owning `std.*` module (import-gated), NOT the global namespace.** (No name but a keyword is reserved: a module declaration shadows a builtin. An import binds only the names it lists, for a std module too.)
- **A new native fn's `MEMBERS` entry is `(name, fn, Kind)` — the third element is not paperwork.**
- After merging a worktree branch (a pipeline ticket or a local worktree): delete the branch + prune its worktree (`git worktree remove --force <wt>; git worktree prune; git branch -D <branch>`).
- **Two builds in parallel (worktrees, pipeline tickets) MUST NOT share a release target dir.**
- Unit tests live next to the code in `#[cfg(test)] mod tests`.
- **Testing is HYBRID — write the test in Chezzi if you can, fall back to Rust only when you can't.**
- **ONE ENGINE.** The bytecode VM on its M:N scheduler is the only engine: a test compares against a literal golden, never against a second run.
- **A CHECKER WARNING'S GATE IS DERIVED FROM THE RUNTIME, ONE PROGRAM PER SHAPE — never from the plausible-looking checker flag.**
- **CORRECTNESS IS JUDGED AGAINST THE ANCESTOR — there is no engine agreement to hide behind.**

## Tickets and the pipeline

- Tickets live in `.project/tickets/TICKET-<n>.md`; the pipeline config is
  `.project/pipeline.toml`. Use the `file-ticket` skill to file one (it interviews for the few
  facts only a human knows) and the `pipeline-config` skill to fix test commands or stage budgets.
- A ticket branch is `ticket/<n>` from `main`. Worktree builds get their own target dir; never
  share one with another live build.

## Worktrees

- Active worktrees live under `.worktrees/<slug>` (gitignored), each on its own branch with its own
  `target/`. Do not switch branches in the main checkout while a worktree session is live.
- Work in the worktree's absolute path; a `cd` persists across shell calls, so use absolute paths
  for any main-vs-branch comparison.
- Merge to `main` only after the full gate is green; then remove the worktree, prune, and delete
  the branch.

## Status and roadmap

In **[`PROGRESS.md`](PROGRESS.md)**: the current state, what is next, the known bugs, the flaky tests, the
open questions for the owner and the open-row ledger. Read it before core work. It is the single source of truth
for status. Dated entries go to `docs/history/progress/<YYYY-MM>.md`, newest first.
