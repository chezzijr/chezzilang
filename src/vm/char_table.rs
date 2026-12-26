//! The run's one-character ASCII strings: `for c in s`, `s[i]` and `chr` share one object per character.
//!
//! Every `Vm` of a run holds this one table (`Vm::spawn_worker`) and `Vm::gc_roots` roots it. Strings
//! never change in place and the language has no identity operator, so a program cannot see that two
//! equal characters are one object. A slot is filled at first use. It follows the publication rule of
//! `vm/module_table.rs`: the fill stores with Release and a read loads with Acquire.

use super::value::GcRef;
use std::sync::atomic::{AtomicU32, Ordering};

/// The marker of a character that no code has asked for yet.
const EMPTY: u32 = u32::MAX;

/// See the module doc.
#[derive(Debug)]
pub(super) struct CharTable {
    slots: [AtomicU32; 128],
}

impl Default for CharTable {
    fn default() -> Self {
        CharTable {
            slots: [const { AtomicU32::new(EMPTY) }; 128],
        }
    }
}

impl CharTable {
    /// The string of `c`, or `None` when its slot is empty or `c` is not ASCII.
    #[inline]
    pub(super) fn get(&self, c: char) -> Option<GcRef> {
        let h = self.slots.get(c as usize)?.load(Ordering::Acquire);
        (h != EMPTY).then_some(GcRef(h))
    }

    /// Share `h` as the string of `c`, and return the string to use: when two workers fill one slot,
    /// the first one stays. A character that is not ASCII is never shared.
    pub(super) fn fill(&self, c: char, h: GcRef) -> GcRef {
        let Some(slot) = self.slots.get(c as usize) else {
            return h;
        };
        match slot.compare_exchange(EMPTY, h.0, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => h,
            Err(first) => GcRef(first),
        }
    }

    /// Every shared string (GC roots).
    pub(super) fn iter(&self) -> impl Iterator<Item = GcRef> + '_ {
        self.slots
            .iter()
            .map(|s| s.load(Ordering::Acquire))
            .filter(|&h| h != EMPTY)
            .map(GcRef)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_fill_of_a_slot_stays() {
        let t = CharTable::default();
        assert_eq!(t.get('a'), None);
        assert_eq!(t.fill('a', GcRef(7)), GcRef(7));
        assert_eq!(t.fill('a', GcRef(8)), GcRef(7));
        assert_eq!(t.get('a'), Some(GcRef(7)));
        assert_eq!(t.fill('é', GcRef(9)), GcRef(9));
        assert_eq!(t.get('é'), None, "only ASCII is shared");
        assert_eq!(t.iter().collect::<Vec<_>>(), vec![GcRef(7)]);
    }
}
