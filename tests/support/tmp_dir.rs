//! The one `TmpDir` fixture (`src/test_support.rs`), included by the `tests/*.rs` integration
//! tests: include it with `#[path = "support/tmp_dir.rs"] mod tmp_dir;` and `use tmp_dir::TmpDir;`.
#![allow(dead_code)]

#[path = "../../src/test_support.rs"]
mod test_support;

pub(crate) use test_support::TmpDir;
