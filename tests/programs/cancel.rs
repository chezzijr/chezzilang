//! Cancellation, faults, halts and deadlock verdicts.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../callback_nursery_grid.rs"]
mod callback_nursery_grid;
#[path = "../cancel_reaches_every_parked_party.rs"]
mod cancel_reaches_every_parked_party;
#[path = "../cancel_wake_grid.rs"]
mod cancel_wake_grid;
#[path = "../cancellation_point_grid.rs"]
mod cancellation_point_grid;
#[path = "../chezzi_gc_deadlock.rs"]
mod chezzi_gc_deadlock;
#[path = "../cousin_fed_deadlock_detected_at_two_workers.rs"]
mod cousin_fed_deadlock_detected_at_two_workers;
#[path = "../cut_cause_grid.rs"]
mod cut_cause_grid;
#[path = "../cut_release_grid.rs"]
mod cut_release_grid;
#[path = "../deadlock_is_fatal.rs"]
mod deadlock_is_fatal;
#[path = "../deadlock_latch_race.rs"]
mod deadlock_latch_race;
#[path = "../deadlock_runs_no_defer.rs"]
mod deadlock_runs_no_defer;
#[path = "../deadlock_verdict_stress.rs"]
mod deadlock_verdict_stress;
#[path = "../executor_false_deadlock.rs"]
mod executor_false_deadlock;
#[path = "../halt_ladder_deadline.rs"]
mod halt_ladder_deadline;
#[path = "../nested_nursery_deadlock_threads_one.rs"]
mod nested_nursery_deadlock_threads_one;
#[path = "../nested_nursery_genuine_deadlock_still_faults.rs"]
mod nested_nursery_genuine_deadlock_still_faults;
#[path = "../over_memory_halt_grid.rs"]
mod over_memory_halt_grid;
#[path = "../owner_child_fault_is_pushed.rs"]
mod owner_child_fault_is_pushed;
#[path = "../owner_fault_grid.rs"]
mod owner_fault_grid;
#[path = "../owner_hof_fault.rs"]
mod owner_hof_fault;
#[path = "../recursion_cut_point.rs"]
mod recursion_cut_point;
#[path = "../signal_cli.rs"]
mod signal_cli;
#[path = "../test_fault_owner_grid.rs"]
mod test_fault_owner_grid;
