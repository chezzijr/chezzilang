//! The type rules of the language: inference, protocols, conversions, carriers, calls.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../call_binding_grid.rs"]
mod call_binding_grid;
#[path = "../carrier_display_grid.rs"]
mod carrier_display_grid;
#[path = "../carrier_enum_grid.rs"]
mod carrier_enum_grid;
#[path = "../carrier_pattern_grid.rs"]
mod carrier_pattern_grid;
#[path = "../carrier_slot_grid.rs"]
mod carrier_slot_grid;
#[path = "../conversion_pick_grid.rs"]
mod conversion_pick_grid;
#[path = "../derive_cmp_grid.rs"]
mod derive_cmp_grid;
#[path = "../derive_hash_grid.rs"]
mod derive_hash_grid;
#[path = "../eq_stringable_opt_in_grid.rs"]
mod eq_stringable_opt_in_grid;
#[path = "../expected_type_grid.rs"]
mod expected_type_grid;
#[path = "../fn_value_call_grid.rs"]
mod fn_value_call_grid;
#[path = "../generic_hint_grid.rs"]
mod generic_hint_grid;
#[path = "../inline_carrier_grid.rs"]
mod inline_carrier_grid;
#[path = "../local_inference_grid.rs"]
mod local_inference_grid;
#[path = "../method_dispatch_grid.rs"]
mod method_dispatch_grid;
#[path = "../method_set_grid.rs"]
mod method_set_grid;
#[path = "../nominal_conformance_grid.rs"]
mod nominal_conformance_grid;
#[path = "../nominal_defaults_grid.rs"]
mod nominal_defaults_grid;
#[path = "../operand_shape_grid.rs"]
mod operand_shape_grid;
#[path = "../protocol_args_grid.rs"]
mod protocol_args_grid;
#[path = "../protocol_list_grid.rs"]
mod protocol_list_grid;
#[path = "../protocol_member_grid.rs"]
mod protocol_member_grid;
#[path = "../protocol_method_grid.rs"]
mod protocol_method_grid;
#[path = "../std_protocol_import_grid.rs"]
mod std_protocol_import_grid;
#[path = "../turbofish_value_grid.rs"]
mod turbofish_value_grid;
#[path = "../unit_grid.rs"]
mod unit_grid;
