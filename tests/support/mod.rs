//! The helpers that several test files share. Each program under `tests/programs/` declares this
//! module once, so a program has one copy of each static; a test file names an item as
//! `crate::support::<module>::<item>`. `grid_tests` is first: its macro reaches only the text after it.
#![allow(dead_code, unused_macros)]

#[macro_use]
pub mod grid_tests;

pub mod child_end;
#[cfg(unix)]
pub mod child_rusage;
pub mod chz_dirs;
pub mod cpu_fibers;
pub mod grid_cell;
pub mod hang_deadline;
pub mod host_call;
pub mod needed_imports;
pub mod spread;
pub mod stressed_chz;
pub mod tmp_dir;
