//! Compiler unit tests, one file per lowering topic. `super::*` is the `compiler` module.

use super::*;

mod assert_lowering;
mod back_edge;
mod bracket_reading;
mod capture_layout;
mod capture_prepass;
mod carrier_lowering;
mod file_id;
mod one_pass;
mod raise_origin;
mod std_reach;
