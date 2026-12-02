//! `std.concurrency`'s callable members. The module's types (`Shared`, `RwShared`, `Atomic`,
//! `AtomicInt`) lower through the compiler's name->opcode dispatch and have no entry here. The
//! Executor/Task natives that used to live here moved into `std/concurrency/executor.chz` as plain
//! Chezzi over channels, so this table is empty.

use super::{Kind, NativeFn};

pub const MEMBERS: &[(&str, NativeFn, Kind)] = &[];
