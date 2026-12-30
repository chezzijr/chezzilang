//! A table of shared heap objects by number, filled at first use: the run's ASCII characters
//! (`vm/char_table.rs`) and its `str` literals (`Vm::const_str`).
//!
//! Every `Vm` of a run holds the same table (`Vm::spawn_worker`) and `Vm::gc_roots` roots it. It follows
//! the publication rule of `vm/module_table.rs`: the fill stores with Release and a read loads with Acquire.

use super::value::GcRef;
use std::sync::atomic::{AtomicU32, Ordering};

/// See the module doc.
#[derive(Debug, Default)]
pub(super) struct RefTable {
    slots: Box<[AtomicU32]>,
}

impl RefTable {
    /// The word of a slot that no code has filled yet.
    pub(super) const EMPTY: u32 = u32::MAX;

    /// A table of `n` empty slots.
    pub(super) fn new(n: usize) -> Self {
        RefTable {
            slots: (0..n).map(|_| AtomicU32::new(Self::EMPTY)).collect(),
        }
    }

    /// The object of slot `i`, or `None` when the slot is empty or out of range.
    #[inline]
    pub(super) fn get(&self, i: usize) -> Option<GcRef> {
        let h = self.slots.get(i)?.load(Ordering::Acquire);
        (h != Self::EMPTY).then_some(GcRef(h))
    }

    /// Share `h` as the object of slot `i`, and return the object to use: when two workers fill one slot,
    /// the first one stays.
    pub(super) fn fill(&self, i: usize, h: GcRef) -> GcRef {
        let slot = &self.slots[i];
        match slot.compare_exchange(Self::EMPTY, h.0, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => h,
            Err(first) => GcRef(first),
        }
    }

    /// Every shared object (GC roots).
    pub(super) fn iter(&self) -> impl Iterator<Item = GcRef> + '_ {
        (0..self.slots.len()).filter_map(|i| self.get(i))
    }

    /// The address of slot 0, for compiled code. The slots stay there while the table lives.
    #[cfg(feature = "jit")]
    pub(super) fn first(&self) -> *const AtomicU32 {
        self.slots.as_ptr()
    }
}
