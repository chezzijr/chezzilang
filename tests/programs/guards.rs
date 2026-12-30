//! Rules about the repository itself: source text, docs, editor files, ledgers.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../bench_coverage.rs"]
mod bench_coverage;
#[path = "../d3_test_lives_in_the_cli_target.rs"]
mod d3_test_lives_in_the_cli_target;
#[path = "../doc_fences_lex.rs"]
mod doc_fences_lex;
#[path = "../doc_links.rs"]
mod doc_links;
#[path = "../editor_nvim.rs"]
mod editor_nvim;
#[path = "../editor_tmlanguage.rs"]
mod editor_tmlanguage;
#[path = "../example_golden_headers.rs"]
mod example_golden_headers;
#[path = "../gaps_ledger_count.rs"]
mod gaps_ledger_count;
#[path = "../judge.rs"]
mod judge;
#[path = "../no_wall_clock_ratio_gates.rs"]
mod no_wall_clock_ratio_gates;
#[path = "../owner_guards.rs"]
mod owner_guards;
#[path = "../source_layout.rs"]
mod source_layout;
#[path = "../test_programs.rs"]
mod test_programs;
#[path = "../test_time_budget.rs"]
mod test_time_budget;
#[path = "../wait_site_guard.rs"]
mod wait_site_guard;
#[path = "../wildcard_enum_lint_gate.rs"]
mod wildcard_enum_lint_gate;
