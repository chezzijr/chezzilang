//! The `chezzi` command: its subcommands, exit statuses, diagnostics and packages.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../bom_source.rs"]
mod bom_source;
#[path = "../build_cli.rs"]
mod build_cli;
#[path = "../check_errors_json.rs"]
mod check_errors_json;
#[path = "../child_end.rs"]
mod child_end;
#[path = "../cli_dogfood_gaps.rs"]
mod cli_dogfood_gaps;
#[path = "../exit_status.rs"]
mod exit_status;
#[path = "../expand_cli.rs"]
mod expand_cli;
#[path = "../init_no_clobber.rs"]
mod init_no_clobber;
#[path = "../interactive.rs"]
mod interactive;
#[path = "../module_root.rs"]
mod module_root;
#[path = "../packages_cli.rs"]
mod packages_cli;
#[path = "../pipe_entry.rs"]
mod pipe_entry;
#[path = "../test_diagnostics.rs"]
mod test_diagnostics;
#[path = "../test_jobs.rs"]
mod test_jobs;
#[path = "../ticket150_runtime_cli_diagnostics.rs"]
mod ticket150_runtime_cli_diagnostics;
