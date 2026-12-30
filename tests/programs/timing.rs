//! The tests that measure time or need idle cores: `.config/nextest.toml` runs few of them at once.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../blocking_context_grid.rs"]
mod blocking_context_grid;
#[path = "../channel_handoff_grid.rs"]
mod channel_handoff_grid;
#[path = "../chezzi_nested_nursery_deadlock.rs"]
mod chezzi_nested_nursery_deadlock;
#[path = "../chezzi_threads_cli.rs"]
mod chezzi_threads_cli;
#[path = "../chz_suite.rs"]
mod chz_suite;
#[path = "../deadlock_halt_single_judge.rs"]
mod deadlock_halt_single_judge;
#[path = "../deadlock_verdict_misses.rs"]
mod deadlock_verdict_misses;
#[path = "../examples_golden.rs"]
mod examples_golden;
#[path = "../executor_job_owner.rs"]
mod executor_job_owner;
#[path = "../mn_pool_ignores_cpu_quota_hangs.rs"]
mod mn_pool_ignores_cpu_quota_hangs;
#[path = "../native_callback_stdin_read_frees_width.rs"]
mod native_callback_stdin_read_frees_width;
#[path = "../runner_handover_grid.rs"]
mod runner_handover_grid;
#[path = "../sched_seed_cli.rs"]
mod sched_seed_cli;
