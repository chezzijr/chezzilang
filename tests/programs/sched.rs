//! The scheduler: parks, wakes, workers, executors, channels between tasks.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../awake_count_grid.rs"]
mod awake_count_grid;
#[path = "../callback_park_grid.rs"]
mod callback_park_grid;
#[path = "../chezzi_nested_pingpong_worker_scaling.rs"]
mod chezzi_nested_pingpong_worker_scaling;
#[path = "../chezzi_pingpong_worker_scaling.rs"]
mod chezzi_pingpong_worker_scaling;
#[path = "../concurrent_collection_grid.rs"]
mod concurrent_collection_grid;
#[path = "../d3_thousands_of_cpu_fibers_cli.rs"]
mod d3_thousands_of_cpu_fibers_cli;
#[path = "../defer_park_scale.rs"]
mod defer_park_scale;
#[path = "../executor_shutdown_now_nursery_child.rs"]
mod executor_shutdown_now_nursery_child;
#[path = "../executor_spin_starves_second_executor_t1.rs"]
mod executor_spin_starves_second_executor_t1;
#[path = "../executor_task_grid.rs"]
mod executor_task_grid;
#[path = "../fifo_handoff_grid.rs"]
mod fifo_handoff_grid;
#[path = "../join_slot_rss.rs"]
mod join_slot_rss;
#[path = "../joiner_runs_outside_fibers.rs"]
mod joiner_runs_outside_fibers;
#[path = "../native_callback_preempt_threads_one.rs"]
mod native_callback_preempt_threads_one;
#[path = "../nursery_in_write_closure_hang.rs"]
mod nursery_in_write_closure_hang;
#[path = "../park_scale.rs"]
mod park_scale;
#[path = "../rwshared_parallel_readers_stress.rs"]
mod rwshared_parallel_readers_stress;
#[path = "../sched_scope_fairness.rs"]
mod sched_scope_fairness;
#[path = "../shared_update_contention.rs"]
mod shared_update_contention;
#[path = "../sibling_nursery_send_wakes_deeper_receiver.rs"]
mod sibling_nursery_send_wakes_deeper_receiver;
#[path = "../spawn_daemon_grid.rs"]
mod spawn_daemon_grid;
#[path = "../spawn_eager_rendezvous.rs"]
mod spawn_eager_rendezvous;
#[path = "../spawn_form_wait_grid.rs"]
mod spawn_form_wait_grid;
#[path = "../spawn_storm_memory.rs"]
mod spawn_storm_memory;
#[path = "../stw_handshake_grid.rs"]
mod stw_handshake_grid;
#[path = "../timer_wait_count.rs"]
mod timer_wait_count;
#[path = "../wait_counts_grid.rs"]
mod wait_counts_grid;
#[path = "../wait_steps_grid.rs"]
mod wait_steps_grid;
