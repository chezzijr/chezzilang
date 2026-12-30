//! Values at run time: files, sockets, processes, FFI, the collector, values that cross tasks.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../boundary_grid.rs"]
mod boundary_grid;
#[path = "../box_private_heap_grid.rs"]
mod box_private_heap_grid;
#[path = "../builtin_protocol_grid.rs"]
mod builtin_protocol_grid;
#[path = "../builtin_static_grid.rs"]
mod builtin_static_grid;
#[path = "../crossing_fresh_graph_grid.rs"]
mod crossing_fresh_graph_grid;
#[path = "../crossing_wrap_alias_grid.rs"]
mod crossing_wrap_alias_grid;
#[path = "../extern_watch_grid.rs"]
mod extern_watch_grid;
#[path = "../fd_primitive_grid.rs"]
mod fd_primitive_grid;
#[path = "../ffi_c_types_grid.rs"]
mod ffi_c_types_grid;
#[path = "../ffi_languages_grid.rs"]
mod ffi_languages_grid;
#[path = "../ffi_stored_callback.rs"]
mod ffi_stored_callback;
#[path = "../ffi_width_range_grid.rs"]
mod ffi_width_range_grid;
#[path = "../fs_walk_cli.rs"]
mod fs_walk_cli;
#[path = "../gc_blocking_pins.rs"]
mod gc_blocking_pins;
#[path = "../gc_graveyard_drop_grid.rs"]
mod gc_graveyard_drop_grid;
#[path = "../hook_conformance_grid.rs"]
mod hook_conformance_grid;
#[path = "../host_bytes_cli.rs"]
mod host_bytes_cli;
#[path = "../hybrid_native_module.rs"]
mod hybrid_native_module;
#[path = "../native_call_binding_grid.rs"]
mod native_call_binding_grid;
#[path = "../open_files_limit.rs"]
mod open_files_limit;
#[path = "../packages_native_so.rs"]
mod packages_native_so;
#[path = "../process_call_cli.rs"]
mod process_call_cli;
#[path = "../range_value_grid.rs"]
mod range_value_grid;
#[path = "../request_proxy_env_cli.rs"]
mod request_proxy_env_cli;
#[path = "../request_stream.rs"]
mod request_stream;
#[path = "../run_stack_trace_paths.rs"]
mod run_stack_trace_paths;
#[path = "../scalar_conversion_grid.rs"]
mod scalar_conversion_grid;
#[path = "../try_drain_rooting.rs"]
mod try_drain_rooting;
