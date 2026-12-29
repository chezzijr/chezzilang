# Chezzi docs

Start with the [syntax reference](reference/syntax/01-lexical-and-literals.md). The project status is in [PROGRESS.md](../PROGRESS.md).

`chezzi docs <topic>` prints a reference topic (`spec`, `syntax`, `concurrency`). `chezzi docs std`
prints the generated standard-library index, and `chezzi docs std.<module>` prints one generated
module page from the `std/*.chz` declarations. `chezzi docs` with no topic prints the full bundle.
The binary embeds the chapter files below, in file-name order, and renders the stdlib pages from the
embedded declaration ASTs.

A ` ```chezzi ` sample in a chapter must pass `chezzi check` as a file of its own. One that cannot (it uses
names from the text around it, or it shows an error) is marked ` ```chezzi fragment `.
`tests/doc_fences_lex.rs` checks both.

## Reference (for people who write Chezzi)

| Topic | Chapters |
|---|---|
| Spec | [overview and features](reference/spec/01-overview-and-features.md) · [imports and architecture](reference/spec/02-imports-and-architecture.md) · [semantics and conversions](reference/spec/03-semantics-and-conversions.md) |
| Syntax | [lexical and literals](reference/syntax/01-lexical-and-literals.md) · [variables and types](reference/syntax/02-variables-and-types.md) · [operators and functions](reference/syntax/03-operators-and-functions.md) · [function values and control flow](reference/syntax/04-function-values-and-control-flow.md) · [structs](reference/syntax/05-structs.md) · [generics](reference/syntax/06-generics.md) · [protocols](reference/syntax/07-protocols.md) · [protocol hooks](reference/syntax/08-protocol-hooks.md) · [enums and match](reference/syntax/09-enums-and-match.md) · [errors](reference/syntax/10-errors.md) · [testing and entry](reference/syntax/11-testing-and-entry.md) · [strings](reference/syntax/12-strings.md) · [concurrency](reference/syntax/13-concurrency.md) · [imports](reference/syntax/14-imports.md) · [FFI](reference/syntax/15-ffi.md) · [macros](reference/syntax/16-macros.md) · [native declarations](reference/syntax/17-native-decls.md) · [function macros](reference/syntax/18-function-macros.md) |
| Stdlib | Generated on demand from the embedded `std/**/*.chz` declarations: `chezzi docs std` (index) and `chezzi docs std.<module>` (one module page, e.g. `std.math`, `std.concurrency.collection`). The chapters that used to live under `docs/reference/stdlib/` are gone; the declarations own their API docs. |
| Concurrency | [model](reference/concurrency/01-model.md) · [channel](reference/concurrency/02-channel.md) · [shared state and timers](reference/concurrency/03-shared-and-timers.md) · [cancellation](reference/concurrency/04-cancel.md) · [blocking, sendability and executor](reference/concurrency/05-blocking-tasks.md) |
| Grammar | [grammar.bnf](reference/grammar.bnf): the canonical grammar; `cargo test conformance` runs it against the parser |

## Contributing (for people who work on the compiler)

| File | Contents |
|---|---|
| [owners.md](contributing/owners.md) | The one owner of each fact, and the file for each topic. Read it before you search. |
| [code-conventions.md](contributing/code-conventions.md) | Code rules in full (AGENTS.md has the one-line versions) |
| [dev-commands.md](contributing/dev-commands.md) | Build, test, lint and bench commands; build-time measurements for the crate split |
| [lessons.md](contributing/lessons.md) | Engineering rules learned from past defects |
| [special-cases.md](contributing/special-cases.md) | Special-case rules in the language and the owner decision for each |
| [gaps.md](contributing/gaps.md) | Open bug ledger |
| [backlog.md](contributing/backlog.md) | Open design and ergonomics items |
| [bug-discovery.md](contributing/bug-discovery.md) | Bug-hunt strategy, oracles, fuzz/difftest/judge/schedfuzz harnesses |
| [benchmarks.md](contributing/benchmarks.md) | Current performance numbers and how to measure |
| [benchmarks-jit.md](contributing/benchmarks-jit.md) | JIT coverage numbers and the compile threshold |

## Design (open proposals and accepted decisions)

| File | Status |
|---|---|
| [roadmap.md](design/roadmap.md) | Open ideas, not scheduled |
| [stdlib-gaps.md](design/stdlib-gaps.md) | Stdlib gaps, the binary-carrier standard, and suggested batches (open) |
| [jit-abi.md](design/jit-abi.md) | Frozen: the JIT ABI (DEC-301); its title carries the revision |
| [jit-optimizations.md](design/jit-optimizations.md) | Survey and fit verdict for the next JIT/VM levers (2026-12-09) |
| [concurrency-runtime.md](design/concurrency-runtime.md) | Scheduler and runtime internals; open concurrency items |
| [runtime-interface.md](design/runtime-interface.md) | What of std is native and why, how to add a primitive, and the next moves (path built 2026-12-27; the moves are a proposal) |
| [value-structs.md](design/value-structs.md) | Proposal, not started; §9 explicit value/ref structs is the owner-preferred route; packed storage experiment |
| [ffi-and-packaging.md](design/ffi-and-packaging.md) | Proposal, not started |
| [generics-and-carriers.md](design/generics-and-carriers.md) | Accepted and implemented |
| [go-shared-heap.md](design/go-shared-heap.md) | Done: M1 to M5, merged to `main` 2026-10-31 |

## History

[progress/2026-12.md](history/progress/2026-12.md) is this month's dated log of finished work, newest first; [2026-12-late.md](history/progress/2026-12-late.md) keeps the 2026-12-15..24 entries, [2026-12-mid.md](history/progress/2026-12-mid.md) the 2026-12-09..13 entries and [2026-12-early.md](history/progress/2026-12-early.md) the 2026-12-08-and-older ones ([2026-11](history/progress/2026-11.md) keeps November). Older records are in git: `git log -- docs/history`.