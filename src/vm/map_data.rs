//! The hash map and set payloads (`MapData`, `SetData`) and their hash index (`SharedIndex`).
//!
//! M2.3 (Go parity, `vm/rvec.rs`): a table's entries and its index each live on an [`RVec`], so a
//! grow or a cleanup retires the old entry block or index table, and only the stop-the-world sweep
//! frees it. A racy prober can see a torn entry (a wrong or missing hit: the
//! user's race, a documented known limit), but every read is an atomic load inside a live block:
//! - The index is an open-addressing table of [`IndexSlot`]s with linear probing. A slot is one
//!   `u64` word: a hash tag in the high [`TAG_BITS`] bits, `position + 1` in the low
//!   [`POS_BITS`] bits; a zero word is an empty slot. One store writes a slot, so a racy prober
//!   never sees a tag and a position of two writes. A collision takes the next free slot.
//! - A tag hit is only a candidate: the probe then compares the full hash cached in the entry
//!   (its first word), so a user `eq` never runs on a key whose hash differs.
//! - A map or set holds at most `2^40 - 1` entries (the position field); one more panics with the
//!   `RVec` capacity fault ([`rvec::capacity_overflow`]). The entry block of that many entries
//!   (32 TiB for a map) fails to allocate first.
//! - The load factor stays at most 1/2: an insert whose entry count would pass half the capacity
//!   builds a table twice the size from the entries' cached hashes, swaps it in, and retires the
//!   old one. Any other insert writes one empty slot in place.
//! - A probe reads at most `capacity` slots, so a racy table cannot make it loop, and it yields
//!   only positions below the entry count of the entry snapshot it read first.
//! - Each stored entry has a number word ([`Numbered`]): the table's counter at its push. The
//!   counter only grows, so numbers rise along the block, through a cleanup too.
//! - A remove sets the top bit of that word (`Numbered`, `vm/rvec.rs`) and writes no other word of the
//!   entry: a racing push can own the place already. No other entry moves, and the GC skips a marked
//!   one. Every accessor here skips a marked entry, and the block is private to this
//!   module, so no reader can show one.
//! - A remove also takes the entry's slot out of the index and closes the gap
//!   (`SharedIndex::unlink`), so adding a removed key again does not make its probe longer. A probe
//!   checks the mark all the same: a race can leave a stale slot.
//! - A cleanup (`Table::compact`) builds a new entry block and a new index of the live entries and
//!   swaps both in. A remove runs one when the marked entries outnumber the live ones and are more
//!   than [`MIN_CLEANUP`], or when no live entry is left (it copies nothing then). So a remove is
//!   O(1) on average, and a block holds at most about twice the live entries.
//! - The removed count lives in the entry block it counts, so a cleanup or a grow replaces both at
//!   once, and `len` is the number of live entries even after racing removes and pushes
//!   (`RVec::push_live`, `View::mark_removed`).
//!
//! The borrow rule (as for a list, M2.2): a mutator takes `&self` plus the `&Heap` that
//! `Heap::write(h)` hands back for a heap object, or the VM's `&self.heap` for a Rust-local
//! payload.

use super::heap::Heap;
use super::rvec::{self, CachedHash, Elem, Numbered, RVec, View};
use super::value::Value;
use std::sync::atomic::{AtomicU64, Ordering};

/// A map entry: `(cached hash, key, value)`.
pub type MapEntry = (u64, Value, Value);
/// A set entry: `(cached hash, element)`.
pub type SetEntry = (u64, Value);
/// One index slot: `tag << POS_BITS | (position + 1)`; a zero word is an empty slot.
pub(super) type IndexSlot = u64;

/// The low bits of a slot that hold `position + 1`.
pub(super) const POS_BITS: u32 = 40;
/// The high bits of a slot that hold the hash tag.
pub(super) const TAG_BITS: u32 = 64 - POS_BITS;
pub(super) const POS_MASK: u64 = (1 << POS_BITS) - 1;

/// A table with this many marked entries or fewer runs no cleanup while it has a live one.
const MIN_CLEANUP: usize = 8;

/// The Fibonacci-hashing multiplier: it spreads the cached hash (an int key's hash is its `f64`
/// bits, whose low bits are mostly zero) over the top bits that pick the first slot.
pub(super) const SPREAD: u64 = 0x9e37_79b9_7f4a_7c15;

/// Where hash `h` goes in a table of `cap` slots (a power of two, at least 8): its first slot
/// (the top `log2(cap)` bits of the spread hash) and its tag (the next [`TAG_BITS`] bits, so a
/// tag tells apart keys whose first slots match).
#[inline(always)]
fn place(h: u64, cap: usize) -> (usize, u64) {
    let x = h.wrapping_mul(SPREAD);
    let b = cap.trailing_zeros();
    ((x >> (64 - b)) as usize, (x << b) >> (64 - TAG_BITS))
}

/// The slot word for `tag` and entry position `pos`. A position past the field faults as an
/// `RVec` that cannot grow does.
#[inline(always)]
fn slot_word(tag: u64, pos: usize) -> IndexSlot {
    let p = pos as u64 + 1;
    if p > POS_MASK {
        rvec::capacity_overflow();
    }
    tag << POS_BITS | p
}

/// The capacity of a table for `n` entries: a power of two, at least 8, at most half full.
fn table_cap(n: usize) -> usize {
    n.saturating_mul(2).next_power_of_two().max(8)
}

/// A table of `n` entries, from their `(hash, position)` pairs; no other thread sees it yet.
fn build(n: usize, keys: impl Iterator<Item = (u64, usize)>) -> RVec<IndexSlot> {
    let cap = table_cap(n);
    let t: RVec<IndexSlot> = RVec::zeroed(cap);
    let v = t.view();
    for (h, pos) in keys {
        let (mut i, tag) = place(h, cap);
        while v.get(i) != 0 {
            i = (i + 1) & (cap - 1);
        }
        v.set(i, slot_word(tag, pos));
    }
    t
}

/// A heap map's or set's hash index: the open-addressing table on an [`RVec`] (see the module
/// doc). Holds positions, **not** GC children (only the entries' keys/values are traced).
#[derive(Debug, Default)]
struct SharedIndex(RVec<IndexSlot>);

impl SharedIndex {
    /// The index of the block `entries` (no table when it is empty).
    fn of<E: CachedHash>(entries: &RVec<Numbered<E>>) -> Self {
        let es = entries.view();
        if es.len() == 0 {
            return SharedIndex::default();
        }
        SharedIndex(build(es.len(), hashes(&es, es.len())))
    }
    /// The positions of the live entries in the snapshot `entries` whose cached hash is `h` (the
    /// probe candidates).
    #[inline]
    fn candidates<'a, E: CachedHash>(
        &'a self,
        h: u64,
        entries: View<'a, Numbered<E>>,
    ) -> Candidates<'a, E> {
        let v = self.0.view();
        let cap = v.len();
        let (i, tag) = if cap == 0 { (0, 0) } else { place(h, cap) };
        Candidates {
            i,
            left: cap,
            v,
            entries,
            h,
            tag,
        }
    }
    /// Record that `entries[pos]`'s key hashed to `h`, where `pos` is the entry count before the
    /// push; a grow rebuilds the table from the cached hashes of `entries` and retires the old
    /// table on `heap`.
    #[inline]
    fn insert<E: CachedHash>(&self, heap: &Heap, entries: &RVec<Numbered<E>>, h: u64, pos: usize) {
        let v = self.0.view();
        let cap = v.len();
        if (pos + 1) * 2 <= cap {
            let (mut i, tag) = place(h, cap);
            for _ in 0..cap {
                if v.get(i) == 0 {
                    v.set(i, slot_word(tag, pos));
                    return;
                }
                i = (i + 1) & (cap - 1);
            }
        }
        // Past half full (or full under a racing writer): a table twice the size. The slots keep
        // no full hash, so the entries give them; the new entry is `(h, pos)` in any case.
        let es = entries.view();
        let t = build(cap.max(pos + 1), hashes(&es, pos).chain([(h, pos)]));
        self.0.install(heap, t);
    }
    /// Take out the slot of `pos`, whose key hashed to `h`, and close the gap: each later slot of the
    /// run that a probe could no longer reach moves back into it. So the index holds no slot of a
    /// removed entry, and keys with one hash keep their order. Slots move in place: a racy probe can
    /// miss a key (the user's race).
    fn unlink<E: CachedHash>(&self, entries: &View<'_, Numbered<E>>, h: u64, pos: usize) {
        let v = self.0.view();
        let cap = v.len();
        if cap == 0 {
            return;
        }
        let mask = cap - 1;
        let (home, tag) = place(h, cap);
        // The slots from `from` to the end of its run (at most one turn of a racy table).
        let run = |from: usize| {
            let slots = (0..cap).map(move |k| (from + k) & mask);
            slots.map(|i| (i, v.get(i))).take_while(|&(_, s)| s != 0)
        };
        let Some((mut gap, _)) = run(home).find(|&(_, s)| s == slot_word(tag, pos)) else {
            return;
        };
        for (i, s) in run(gap).skip(1) {
            let Some(e) = entries.slot(((s & POS_MASK) - 1) as usize) else {
                continue;
            };
            let (home, _) = place(E::load_hash(&e.entry), cap);
            // The probe of this slot starts at `home`: does it pass the gap before it gets to `i`?
            if (i.wrapping_sub(home) & mask) >= (i.wrapping_sub(gap) & mask) {
                v.set(gap, s);
                gap = i;
            }
        }
        v.set(gap, 0);
    }
    /// The bytes the table owns.
    fn heap_bytes(&self) -> usize {
        self.0.capacity() * size_of::<IndexSlot>()
    }
}

/// The `(hash, position)` pairs of the live ones of the first `n` entries of the snapshot `es`.
fn hashes<'a, E: CachedHash>(
    es: &'a View<'_, Numbered<E>>,
    n: usize,
) -> impl Iterator<Item = (u64, usize)> + 'a {
    (0..n.min(es.len())).filter_map(|p| {
        let s = es.slot(p)?;
        (!s.is_removed()).then(|| (E::load_hash(&s.entry), p))
    })
}

/// The place of the first entry of `es` with a number above `last`.
#[cold]
fn after<E: CachedHash>(es: &View<'_, Numbered<E>>, last: u64) -> usize {
    let (mut lo, mut hi) = (0, es.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if es.slot(mid).is_some_and(|s| s.number() <= last) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}

/// See [`SharedIndex::candidates`]. Do not hold it across a safepoint after the table could
/// retire (a mutator of the same map or set).
pub struct Candidates<'a, E: CachedHash> {
    v: View<'a, IndexSlot>,
    entries: View<'a, Numbered<E>>,
    h: u64,
    tag: u64,
    i: usize,
    left: usize,
}

#[cfg(test)]
thread_local! {
    static SLOT_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Index slots this thread's probes read so far (tests only).
#[cfg(test)]
pub(super) fn slot_reads() -> usize {
    SLOT_READS.with(|c| c.get())
}

impl<E: CachedHash> Iterator for Candidates<'_, E> {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        let mask = self.v.len().wrapping_sub(1);
        while self.left > 0 {
            let s = self.v.get(self.i);
            #[cfg(test)]
            SLOT_READS.with(|c| c.set(c.get() + 1));
            self.i = (self.i + 1) & mask;
            self.left -= 1;
            if s == 0 {
                self.left = 0;
                return None;
            }
            let pos = ((s & POS_MASK) - 1) as usize;
            if s >> POS_BITS == self.tag
                && let Some(e) = self.entries.slot(pos)
                && E::load_hash(&e.entry) == self.h
                && !e.is_removed()
            {
                return Some(pos);
            }
        }
        None
    }
}

#[cfg(test)]
thread_local! {
    static CLEANUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// A real hash table that *also* preserves insertion order: a map ([`MapData`]) or a set
/// ([`SetData`]). `entries` is the insertion-ordered store (so iteration, `keys()`, set equality,
/// and GC tracing stay deterministic); `index` maps a key's cached hash to its candidate position(s)
/// in `entries` for O(1)-average lookup. The cached `u64` per entry makes an index rebuild (a grow,
/// a cleanup) a pure, engine-free pass — no re-hashing of user `hash()` methods. Probing always
/// confirms a hash hit with the engine's `values_equal` (structural), so a collision never returns
/// the wrong key.
///
/// A position names a place in the block, removed entries included, until the next cleanup.
#[derive(Debug)]
pub struct Table<E: CachedHash> {
    /// Removed entries included (see the module doc), so it stays private.
    entries: RVec<Numbered<E>>,
    /// `cached-hash → candidate position(s)` (see [`SharedIndex`]). **Not** a GC child.
    index: SharedIndex,
    /// The number the next push takes. A push and a remove each add one; a value write adds none.
    counter: AtomicU64,
}

/// Where compiled code finds the block pointers of a table (`vm/jit_map.rs`).
#[cfg(feature = "jit")]
impl<E: CachedHash> Table<E> {
    pub(super) const ENTRIES: usize = std::mem::offset_of!(Table<E>, entries);
    pub(super) const INDEX: usize =
        std::mem::offset_of!(Table<E>, index) + std::mem::offset_of!(SharedIndex, 0);
}

/// An insertion-ordered hash map.
pub type MapData = Table<MapEntry>;
/// An insertion-ordered hash set.
pub type SetData = Table<SetEntry>;

impl<E: CachedHash> Default for Table<E> {
    fn default() -> Self {
        Self::from_entries(Vec::new())
    }
}

impl<E: CachedHash> Clone for Table<E> {
    /// A table of the live entries, numbered afresh.
    fn clone(&self) -> Self {
        Self::from_entries(self.to_vec())
    }
}

impl<E: CachedHash> Table<E> {
    /// A table of `entries`, which hold distinct keys.
    pub fn from_entries(entries: Vec<E>) -> Self {
        let n = entries.len();
        let entries: RVec<Numbered<E>> = (entries.into_iter().zip(0..))
            .map(|(entry, num)| Numbered { entry, num })
            .collect();
        Table {
            index: SharedIndex::of(&entries),
            entries,
            counter: AtomicU64::new(n as u64),
        }
    }
    /// The live entries.
    #[inline]
    pub fn len(&self) -> usize {
        self.entries.live_len()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The live entries in insertion order. Do not hold it across a safepoint ([`RVec::iter`]).
    #[inline]
    pub fn iter(&self) -> Iter<'_, E> {
        Iter {
            left: self.len(),
            it: self.entries.iter(),
        }
    }
    /// The live entries, copied out.
    pub fn to_vec(&self) -> Vec<E> {
        self.iter().collect()
    }
    /// The entry at `pos`, or `None` when it is removed or past the block. M3.0a — a probe's
    /// position names the entry snapshot the probe read, and another thread can remove entries
    /// after it: the caller reads `None` as a miss.
    #[inline]
    pub fn entry_at(&self, pos: usize) -> Option<E> {
        let e = self.entries.try_get(pos)?;
        (!e.is_removed()).then_some(e.entry)
    }
    /// The entry at `pos` in a table that no other thread sees, where `pos` came from its own probe.
    #[inline]
    pub fn entry(&self, pos: usize) -> E {
        self.entry_at(pos).expect("a probed entry is live")
    }
    /// The first live entry at `pos` or after it, and its position.
    pub fn next_from(&self, pos: usize) -> Option<(usize, E)> {
        let es = self.entries.view();
        (pos..es.len())
            .map(|p| (p, es.get(p)))
            .find(|(_, e)| !e.is_removed())
            .map(|(p, e)| (p, e.entry))
    }
    /// The next live entry for a cursor that gave the entry numbered `last` from the place before
    /// `pos` (`pos` 0: it gave none), as `(place, number, entry)`. `limit` is the counter
    /// ([`version`](Table::version)) when the cursor started, so an entry pushed later ends it. A
    /// cleanup moves the entries down, but their numbers still rise along the block.
    #[inline]
    pub fn resume(&self, pos: usize, last: u64, limit: u64) -> Option<(usize, u64, E)> {
        let es = self.entries.view();
        let in_place = pos == 0 || es.slot(pos - 1).is_some_and(|s| s.number() == last);
        let at = if in_place { pos } else { after(&es, last) };
        (at..es.len())
            .map(|p| (p, es.get(p)))
            .find(|(_, e)| !e.is_removed())
            .filter(|(_, e)| e.num < limit)
            .map(|(p, e)| (p, e.num, e.entry))
    }
    /// Positions of the live entries whose key hashed to `h` (the probe candidates).
    #[inline]
    pub fn candidates(&self, h: u64) -> Candidates<'_, E> {
        self.index.candidates(h, self.entries.view())
    }
    /// The count of structural changes: each push (a new position) and each remove (a cleanup can
    /// move every position) adds one; a value write adds none. A probe whose user `eq` can re-enter
    /// reads it before the compare and restarts when it moved (`Vm::map_probe`).
    #[inline]
    pub fn version(&self) -> u64 {
        self.counter.load(Ordering::Relaxed)
    }
    /// The bytes the entry block and the index table own (`live_bytes`).
    pub fn heap_bytes(&self) -> usize {
        self.entries.capacity() * size_of::<Numbered<E>>() + self.index.heap_bytes()
    }
    /// Append a fresh entry, whose key hashed to `h` (the caller has confirmed the key is absent),
    /// updating the index. A grow retires on `heap`.
    #[inline]
    fn push_entry(&self, heap: &Heap, h: u64, entry: E) {
        let num = self.counter.fetch_add(1, Ordering::Relaxed);
        let pos = self.entries.push_live(heap, Numbered { entry, num });
        self.index.insert(heap, &self.entries, h, pos);
    }
    /// Remove the entry at `pos` and return it: mark it, and clean up when the marked entries are too many (see the module doc); the old blocks retire on `heap`. `None` (and no
    /// change) when it is removed already or past the block (see `entry_at`).
    pub fn remove_at(&self, heap: &Heap, pos: usize) -> Option<E> {
        let es = self.entries.view();
        let slot = es.slot(pos)?;
        let entry = E::load(&slot.entry);
        // Of two racing removes one gets the entry.
        let removed = es.mark_removed(pos)?;
        self.counter.fetch_add(1, Ordering::Relaxed);
        let live = es.len().saturating_sub(removed);
        if live == 0 || removed > live.max(MIN_CLEANUP) {
            self.compact(heap);
        } else {
            self.index.unlink(&es, E::load_hash(&slot.entry), pos);
        }
        Some(entry)
    }
    /// Swap in a block and an index of the live entries, which keep their order and numbers.
    #[cold]
    fn compact(&self, heap: &Heap) {
        #[cfg(test)]
        CLEANUPS.with(|c| c.set(c.get() + 1));
        let live: Vec<_> = (self.entries.iter()).filter(|e| !e.is_removed()).collect();
        let entries = RVec::from(live);
        let index = SharedIndex::of(&entries);
        self.entries.install(heap, entries);
        self.index.0.install(heap, index.0);
    }
}

impl MapData {
    /// See [`Table::push_entry`].
    #[inline]
    pub fn push(&self, heap: &Heap, h: u64, k: Value, v: Value) {
        self.push_entry(heap, h, (h, k, v));
    }
    /// The value of the entry at `pos`, or `None` (see [`Table::entry_at`]).
    #[inline]
    pub fn value_at(&self, pos: usize) -> Option<Value> {
        self.entry_at(pos).map(|e| e.2)
    }
    /// Replace the value of the entry at `pos` (its key and position stay); returns the old value,
    /// or `None` (and writes nothing) when it is removed or past the block. Writes the value word
    /// alone, so a racing remove's mark stays.
    #[inline]
    #[must_use = "`None` means no entry at `pos`: the caller inserts the key"]
    pub fn set_value(&self, pos: usize, v: Value) -> Option<Value> {
        let es = self.entries.view();
        let slot = es.slot(pos)?;
        let [_, _, value] = &slot.entry;
        let old = Value::load(value);
        if slot.is_removed() {
            return None;
        }
        Value::store(value, v);
        Some(old)
    }
}

impl SetData {
    /// See [`Table::push_entry`].
    #[inline]
    pub fn push(&self, heap: &Heap, h: u64, e: Value) {
        self.push_entry(heap, h, (h, e));
    }
}

/// See [`Table::iter`].
pub struct Iter<'a, E: CachedHash> {
    it: rvec::Iter<'a, Numbered<E>>,
    /// The live entries not yet given.
    left: usize,
}

impl<E: CachedHash> Iterator for Iter<'_, E> {
    type Item = E;

    #[inline]
    fn next(&mut self) -> Option<E> {
        let e = self.it.by_ref().find(|e| !e.is_removed())?;
        self.left = self.left.saturating_sub(1);
        Some(e.entry)
    }

    /// Exact with no racing writer, so a collect sizes its block once ([`RVec`]'s `FromIterator`
    /// trusts no hint).
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }

    /// Without the `left` count: the GC walks every entry of a live table with it (`Obj::children`).
    #[inline]
    fn fold<B, F: FnMut(B, E) -> B>(self, init: B, mut f: F) -> B {
        self.it.fold(
            init,
            |acc, e| {
                if e.is_removed() { acc } else { f(acc, e.entry) }
            },
        )
    }
}

#[cfg(test)]
mod tests {
    use super::MapData;
    use crate::vm::heap::{Fields, Heap, Obj};
    use crate::vm::value::Value;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// An index slot is one 8-byte word, and a map's bytes count the table at 8 bytes a slot.
    #[test]
    fn index_slot_is_one_word() {
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        assert_eq!(size_of::<super::IndexSlot>(), 8);
        let m = MapData::default();
        m.push(&heap, 1, Value::int(1), Value::int(2));
        let entries = m.entries.capacity() * size_of::<super::Numbered<super::MapEntry>>();
        assert_eq!(m.heap_bytes(), entries + 8 * 8, "8 slots of 8 bytes");
        heap.sweep();
    }

    /// The inverse of `SPREAD` mod 2^64 (Newton's iteration; `SPREAD` is odd).
    fn spread_inverse() -> u64 {
        let mut x = super::SPREAD;
        for _ in 0..6 {
            x = x.wrapping_mul(2u64.wrapping_sub(super::SPREAD.wrapping_mul(x)));
        }
        assert_eq!(x.wrapping_mul(super::SPREAD), 1);
        x
    }

    /// Two hashes whose spread values differ only in bit 0 pick one first slot and one tag at
    /// every table size: a probe for one must not yield the other's entry (its full hash
    /// differs, so a user `eq` must not run on it).
    #[test]
    fn a_tag_hit_with_another_hash_is_no_candidate() {
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        let inv = spread_inverse();
        let mut seen = 0;
        for x in [
            0x8000_0000_0000_0000u64,
            0x1234_5678_9abc_def0,
            u64::MAX - 1,
        ] {
            let (h1, h2) = (x.wrapping_mul(inv), (x ^ 1).wrapping_mul(inv));
            let m = MapData::default();
            // Grow the table through 8 .. 4096 slots; probe at each size.
            for k in 0..2000u64 {
                let h = if k == 0 {
                    h1
                } else {
                    k.wrapping_mul(0x51_7cc1_b727_220a)
                };
                m.push(&heap, h, Value::int(k as i64), Value::nil());
                assert_eq!(m.candidates(h1).collect::<Vec<_>>(), [0], "h1 at {k}");
                assert_eq!(m.candidates(h2).count(), 0, "h2 at {k}");
                seen += 1;
            }
            let s = super::SetData::default();
            s.push(&heap, h1, Value::int(1));
            assert_eq!(s.candidates(h2).count(), 0, "set");
        }
        assert_eq!(seen, 6000);
        heap.sweep();
    }

    /// The last position the slot holds encodes and decodes whole; one more is the `RVec`
    /// capacity fault.
    #[test]
    fn a_position_past_the_slot_field_faults() {
        let last = super::POS_MASK as usize - 1;
        let w = super::slot_word(super::POS_MASK >> 16, last);
        assert_eq!(w >> super::POS_BITS, super::POS_MASK >> 16, "the tag");
        assert_eq!((w & super::POS_MASK) - 1, last as u64, "the position");
        let r = std::panic::catch_unwind(|| super::slot_word(0, last + 1));
        let msg = r
            .expect_err("past the field")
            .downcast::<&str>()
            .ok()
            .map(|m| *m);
        assert_eq!(msg, Some("an RVec capacity overflows"));
    }

    /// A remove of the last entry leaves no table, like a map that never held one.
    #[test]
    fn removing_the_last_entry_drops_the_index_table() {
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        let m = MapData::default();
        m.push(&heap, 1, Value::int(1), Value::int(2));
        assert_eq!(m.index.0.len(), 8);
        m.remove_at(&heap, 0);
        assert_eq!(m.index.0.len(), 0, "an empty map holds no table");
        heap.sweep();
    }

    /// Removing every entry rebuilds the block O(log n) times, not once per remove, and the entries
    /// left keep their order, their numbers and their probes at every step.
    #[test]
    fn removing_every_entry_rebuilds_a_logarithmic_number_of_times() {
        const N: u64 = 4096;
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        for from_front in [true, false] {
            let (m, s) = (MapData::default(), super::SetData::default());
            for k in 0..N {
                m.push(&heap, k, Value::int(k as i64), Value::int(-(k as i64)));
                s.push(&heap, k, Value::int(k as i64));
            }
            let before = super::CLEANUPS.get();
            for i in 0..N {
                let k = if from_front { i } else { N - 1 - i };
                let at = m.candidates(k).next().expect("the key is there");
                let e = m.remove_at(&heap, at).expect("a live entry");
                assert_eq!(e, (k, Value::int(k as i64), Value::int(-(k as i64))));
                assert_eq!(m.candidates(k).count(), 0, "a removed key is no candidate");
            }
            assert!(m.is_empty());
            let cleanups = super::CLEANUPS.get() - before;
            assert!(cleanups <= 13, "{cleanups} cleanups");
            for k in 0..N {
                let at = s.candidates(k).next().expect("the element is there");
                assert_eq!(s.remove_at(&heap, at), Some((k, Value::int(k as i64))));
            }
            assert!(s.is_empty() && s.iter().next().is_none());
        }
        heap.sweep();
    }

    /// A removed entry is gone from every accessor, the GC's walk included, before any cleanup; its other
    /// words stay as they were, because a racing push can own them; and a cleanup keeps the numbers in rising order.
    #[test]
    fn a_marked_entry_shows_in_no_accessor() {
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        let m = MapData::default();
        for k in 0..20 {
            m.push(&heap, k, Value::int(k as i64), Value::int(100 + k as i64));
        }
        let v = m.version();
        assert_eq!(m.remove_at(&heap, 3).map(|e| e.0), Some(3));
        assert!(m.version() > v, "a remove moves the version");
        assert_eq!((m.entries.len(), m.len()), (20, 19), "marked, not moved");
        let words = (3, Value::int(3), Value::int(103));
        assert_eq!(
            m.entries.get(3).entry,
            words,
            "a remove writes the mark only"
        );
        assert_eq!(m.remove_at(&heap, 3), None, "a second remove");
        assert_eq!(m.len(), 19);
        assert_eq!((m.entry_at(3), m.value_at(3)), (None, None));
        assert_eq!(m.set_value(3, Value::int(1)), None);
        assert_eq!(m.next_from(3).map(|(p, e)| (p, e.0)), Some((4, 4)));
        assert_eq!(m.next_from(20), None);
        let want: Vec<u64> = (0..20).filter(|&k| k != 3).collect();
        assert_eq!(m.iter().map(|e| e.0).collect::<Vec<_>>(), want);
        assert_eq!(m.iter().size_hint(), (19, Some(19)));
        let copy = m.clone();
        assert_eq!(
            (copy.entries.len(), copy.len()),
            (19, 19),
            "a copy drops it"
        );
        for p in 4..14 {
            m.remove_at(&heap, p);
        }
        assert_eq!(m.entries.len(), 9, "a cleanup ran");
        m.push(&heap, 3, Value::int(3), Value::nil());
        let nums: Vec<u64> = m.entries.iter().map(|e| e.num).collect();
        assert!(nums.is_sorted_by(|a, b| a < b), "{nums:?}");
        assert_eq!(
            m.iter().last().map(|e| e.0),
            Some(3),
            "added again, at the end"
        );
        let gone = heap.alloc(Obj::Str("gone".into()));
        let kept = heap.alloc(Obj::Str("kept".into()));
        let (m, s) = (MapData::default(), super::SetData::default());
        for (h, v) in [(1, gone), (2, kept)] {
            m.push(&heap, h, Value::obj(v), Value::obj(v));
            s.push(&heap, h, Value::obj(v));
        }
        m.remove_at(&heap, 0);
        s.remove_at(&heap, 0);
        let (m, s) = (heap.alloc(Obj::Map(m)), heap.alloc(Obj::Set(s)));
        assert_eq!(
            heap.children(m),
            [kept, kept],
            "the GC skips a removed entry"
        );
        assert_eq!(heap.children(s), [kept]);
        heap.sweep();
    }

    /// One key in, the oldest out: the block stays bounded by the live entries.
    #[test]
    fn a_queue_keeps_a_bounded_block() {
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        let m = MapData::default();
        for k in 0..10_000u64 {
            m.push(&heap, k, Value::int(k as i64), Value::nil());
            if k >= 10 {
                let at = m.candidates(k - 10).next().expect("the oldest key");
                m.remove_at(&heap, at);
                assert_eq!(m.len(), 10);
            }
            assert!(m.entries.capacity() <= 64, "{}", m.entries.capacity());
        }
        heap.sweep();
    }

    /// Removing a key and adding it back leaves no slot behind in the index, so its probe stays as
    /// short as on a fresh table.
    #[test]
    fn adding_a_removed_key_again_keeps_its_probe_short() {
        const N: u64 = 1000;
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        let m = MapData::default();
        for k in 0..N {
            m.push(&heap, k, Value::int(k as i64), Value::nil());
        }
        for i in 0..900 {
            let k = i % 3;
            let at = m.candidates(k).next().expect("the key is there");
            m.remove_at(&heap, at);
            m.push(&heap, k, Value::int(k as i64), Value::nil());
        }
        let before = super::slot_reads();
        for k in 0..N {
            assert_eq!(m.candidates(k).count(), 1, "key {k}");
        }
        let reads = super::slot_reads() - before;
        assert!(reads < 10 * N as usize, "{reads} slot reads for {N} probes");
        heap.sweep();
    }

    /// Keys that share a hash keep their insertion order as candidates (a user `eq` sees them in that
    /// order) when one of them goes, and every key of another hash in the same run of slots is still
    /// found: a remove closes the gap it leaves.
    #[test]
    fn a_remove_keeps_every_other_key_and_the_order_of_equal_hashes() {
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        let m = MapData::default();
        // Six keys per hash: long runs of slots that overlap and wrap around the table's end.
        let hash = |k: i64| (k as u64 / 6).wrapping_mul(0x51_7cc1_b727_220a);
        let mut live: Vec<i64> = (0..300).collect();
        for &k in &live {
            m.push(&heap, hash(k), Value::int(k), Value::nil());
        }
        for step in 0..600usize {
            let k = live.remove(step * 7919 % live.len());
            let at = (m.candidates(hash(k))).find(|&p| m.entry(p).1 == Value::int(k));
            m.remove_at(&heap, at.expect("a live key"));
            if step % 3 != 0 {
                m.push(&heap, hash(k), Value::int(k), Value::nil());
                live.push(k);
            }
            for h in 0..50 {
                let got: Vec<i64> = (m.candidates(hash(h * 6)))
                    .map(|p| m.entry(p).1.as_int())
                    .collect();
                let want: Vec<i64> = (live.iter().copied()).filter(|k| k / 6 == h).collect();
                assert_eq!(got, want, "step {step}, hash {h}");
            }
        }
        heap.sweep();
    }

    /// A snapshot of a struct key that holds a map builds the copy's blocks once: it retires
    /// nothing.
    #[test]
    fn snapshot_of_a_map_retires_nothing() {
        let _g = crate::vm::rvec::test_serial();
        let mut vm = crate::vm::Vm::new(Arc::new(crate::vm::tests::empty_program()));
        let m = MapData::from_entries(
            (0..10)
                .map(|k| (k, Value::int(k as i64), Value::nil()))
                .collect(),
        );
        let mh = vm.heap.alloc(Obj::Map(m));
        let key = vm.heap.alloc(Obj::Struct {
            tid: crate::base::op::TID_NONE,
            fields: Fields::from_vec(vec![Value::obj(mh)]),
        });
        let before = vm.heap.retired_len();
        let snap = vm.snapshot_key(Value::obj(key));
        assert_ne!(snap, Value::obj(key), "the key is copied");
        assert_eq!(vm.heap.retired_len(), before, "the copy retired no block");
    }

    /// One thread inserts 50k keys (growing the entry block and the index many times) while
    /// another probes. Every probe reads only live blocks; a hit names the key it was asked for.
    /// After both join, every key is found once.
    #[test]
    fn racing_insert_and_probe() {
        const N: u64 = 50_000;
        let _g = crate::vm::rvec::test_serial();
        let mut heap = Heap::new();
        let m = MapData::default();
        let done = AtomicBool::new(false);
        std::thread::scope(|s| {
            s.spawn(|| {
                for k in 0..N {
                    m.push(&heap, k, Value::int(k as i64), Value::int(-(k as i64)));
                }
                done.store(true, Ordering::Release);
            });
            s.spawn(|| {
                let mut k = 0u64;
                while !done.load(Ordering::Acquire) {
                    for p in m.candidates(k) {
                        if let Some((h, key, _)) = m.entry_at(p) {
                            assert!(h != k || key == Value::int(k as i64));
                        }
                    }
                    k = (k + 7919) % N;
                }
            });
        });
        for k in 0..N {
            let hits: Vec<usize> = m.candidates(k).collect();
            assert_eq!(hits, [k as usize], "key {k}");
            assert_eq!(m.value_at(hits[0]), Some(Value::int(-(k as i64))));
        }
        heap.sweep();
    }
}
