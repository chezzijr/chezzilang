//! The one `TmpDir` fixture (`src/test_support.rs`), for the `tests/*.rs` integration tests.
#![allow(dead_code, unused_imports)]

#[path = "../../src/test_support.rs"]
mod test_support;

pub(crate) use test_support::TmpDir;
