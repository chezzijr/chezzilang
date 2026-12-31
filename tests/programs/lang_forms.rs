//! The forms and names of the language: blocks, bindings, scopes, imports, modules.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../block_value_position_grid.rs"]
mod block_value_position_grid;
#[path = "../brace_position_grid.rs"]
mod brace_position_grid;
#[path = "../compound_assign_grid.rs"]
mod compound_assign_grid;
#[path = "../dir_module_grid.rs"]
mod dir_module_grid;
#[path = "../else_guard_grid.rs"]
mod else_guard_grid;
#[path = "../inline_if_grid.rs"]
mod inline_if_grid;
#[path = "../keyword_binder_grid.rs"]
mod keyword_binder_grid;
#[path = "../macro_reach_grid.rs"]
mod macro_reach_grid;
#[path = "../module_member_grid.rs"]
mod module_member_grid;
#[path = "../module_privacy_grid.rs"]
mod module_privacy_grid;
#[path = "../name_resolution_grid.rs"]
mod name_resolution_grid;
#[path = "../open_binding_grid.rs"]
mod open_binding_grid;
#[path = "../open_none_slot_grid.rs"]
mod open_none_slot_grid;
#[path = "../path_call_grid.rs"]
mod path_call_grid;
#[path = "../quoted_names_grid.rs"]
mod quoted_names_grid;
#[path = "../redeclaration_grid.rs"]
mod redeclaration_grid;
#[path = "../reexport_grid.rs"]
mod reexport_grid;
#[path = "../relative_import_grid.rs"]
mod relative_import_grid;
#[path = "../removed_names_grid.rs"]
mod removed_names_grid;
#[path = "../reserved_fn_names_grid.rs"]
mod reserved_fn_names_grid;
#[path = "../shadowing_grid.rs"]
mod shadowing_grid;
#[path = "../stmt_blocks_grid.rs"]
mod stmt_blocks_grid;
#[path = "../unpack_grid.rs"]
mod unpack_grid;
#[path = "../unused_import_grid.rs"]
mod unused_import_grid;
