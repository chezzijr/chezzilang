//! The run's one-character ASCII strings: `for c in s`, `s[i]` and `chr` share one object per character.
//!
//! Strings never change in place and the language has no identity operator, so a program cannot see that
//! two equal characters are one object. `vm/ref_table.rs` has the sharing rules.

use super::ref_table::RefTable;
use super::value::GcRef;

/// See the module doc.
#[derive(Debug)]
pub(super) struct CharTable(RefTable);

/// The number of ASCII characters.
const ASCII: usize = 128;

impl Default for CharTable {
    fn default() -> Self {
        CharTable(RefTable::new(ASCII))
    }
}

impl CharTable {
    /// The string of `c`, or `None` when its slot is empty or `c` is not ASCII.
    #[inline]
    pub(super) fn get(&self, c: char) -> Option<GcRef> {
        self.0.get(c as usize)
    }

    /// Share `h` as the string of `c`, and return the string to use ([`RefTable::fill`]). A character
    /// that is not ASCII is never shared.
    pub(super) fn fill(&self, c: char, h: GcRef) -> GcRef {
        if c.is_ascii() {
            self.0.fill(c as usize, h)
        } else {
            h
        }
    }

    /// Every shared string (GC roots).
    pub(super) fn iter(&self) -> impl Iterator<Item = GcRef> + '_ {
        self.0.iter()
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
