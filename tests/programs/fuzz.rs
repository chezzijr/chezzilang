//! The fuzzers' fixed seed ranges.
//! One test program of the files below: `docs/contributing/code-conventions.md` says how to add one.

#![allow(clippy::module_inception)]

#[macro_use]
#[path = "../support/mod.rs"]
mod support;

#[path = "../difftest.rs"]
mod difftest;
#[path = "../panicfuzz.rs"]
mod panicfuzz;
