//! The items of a list, and the one owner of how its block holds them.
//!
//! An [`Items`] is one atomic pointer to an [`RVec`](super::rvec::RVec) block, with the same rules for
//! a race, a grow and a retired block (the doc of `vm/rvec.rs`). The block has one of three layouts:
//!
//! | layout | the list holds | after the 16-byte header |
//! |---|---|---|
//! | [`Words`](Layout::Words) | any values | one `Value` per item |
//! | [`Bytes`](Layout::Bytes) | `bool` | the item count, the side table, then one byte per item |
//! | [`Units`](Layout::Units) | `()` | the item count, the side table |
//!
//! - The layout is in the top two bits of the header's `cap`, and a block never changes it. A reader
//!   loads the pointer once and reads the layout, the count and the items of that block, so it never
//!   pairs a layout with the data of another block.
//! - The items pick the layout, not the compiler: an empty list takes the layout of the next item put
//!   in it, also when it has room reserved. An op that adds an item that does not fit moves the list to
//!   a word block, as a grow does, and it stays one until it is empty.
//! - A set by index never moves the list: two tasks that write different slots of a list whose length is
//!   fixed do not race, and a move would lose the other task's write. A value that does not fit goes to
//!   the block's side table: a word block with one slot per item, made by the first such set. In a byte
//!   block the item's byte then says [`IN_TABLE`]; in a unit block with a table every item is in it.
//!   So two slots never share memory. The next op that adds or removes an item moves the list to words
//!   (`pop` only lowers the count).
//! - A write to the table stores the word (Release), then the byte (Release). A reader loads the byte
//!   (Acquire), then the word, so it sees that word or a later one. The word it loads never names a
//!   freed object. A reader holds no value over a safepoint, and at one every byte `IN_TABLE` has its
//!   word traced. A `bool` stored over such a byte leaves a stale word that is not traced, but no byte
//!   leads to it: the next `IN_TABLE` is stored after a new word.
//! - An index can be past the end of a unit block's table only when a push raced with the set that made
//!   the table. A read gives `()` there, and a set moves the list to words.
//! - A retired block with no table gets [`EMPTY`] as its table, so that no late set can add one that
//!   nothing would free.
//! - A list that never held an item points to [`EMPTY`], one block without slots for all of them, so no
//!   access tests for a missing block. Nothing writes to it, and nothing frees it.
//! - A packed block keeps the header's `len` at 0, and its count is the word after the header. The
//!   bounds test of compiled code reads `len`, so every access to a packed list leaves the path of a
//!   word list there (`vm/jit_access.rs`, `vm/jit_map.rs`). Only this file and those two read the raw header
//!   of a list.

use super::heap::Heap;
use super::rvec::{self, AllocFailed, Elem, Header, sealed};
use super::value::Value;
use std::marker::PhantomData;
use std::ptr::{self, NonNull};
use std::sync::atomic::{AtomicPtr, AtomicU8, AtomicU64, Ordering};

/// Where the layout starts in a header's `cap`. No block is big enough for its own `cap` to reach it.
const LAYOUT_SHIFT: u32 = 62;

/// How a block holds its items (see the module doc). The number is the one in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    Words = 0,
    Bytes = 1,
    Units = 2,
}

impl Layout {
    /// The layout a list of `v` alone has.
    #[inline(always)]
    fn of(v: Value) -> Layout {
        if v.as_bool().is_some() {
            Layout::Bytes
        } else if v.is_nil() {
            Layout::Units
        } else {
            Layout::Words
        }
    }

    /// The layout that holds each of `xs`. It stops at the first item that needs a word.
    fn of_all(xs: &[Value]) -> Layout {
        let mut it = xs.iter().map(|&v| Layout::of(v));
        let first = it.next().unwrap_or(Layout::Words);
        if first == Layout::Words || it.all(|l| l == first) {
            first
        } else {
            Layout::Words
        }
    }
}

/// What one slot of a layout holds.
trait Item: Elem {
    const LAYOUT: Layout;
    /// `v` as an item of this layout, or `None` when it does not fit.
    fn of(v: Value) -> Option<Self>;
    /// Item `i` of block `h`.
    ///
    /// # Safety
    ///
    /// `h` is a live block of these items, and `i` is below its slots, or an item takes none.
    unsafe fn value_at(h: *mut Header, i: usize) -> Value;
}

impl Item for Value {
    const LAYOUT: Layout = Layout::Words;
    #[inline(always)]
    fn of(v: Value) -> Option<Value> {
        Some(v)
    }
    #[inline(always)]
    unsafe fn value_at(h: *mut Header, i: usize) -> Value {
        // SAFETY: the caller's contract.
        unsafe { rvec::load(h, i) }
    }
}

/// One item of a byte block: a `bool` as 0 or 1, or [`IN_TABLE`].
#[derive(Clone, Copy)]
struct Byte(u8);

/// The byte of an item whose value is in the block's side table.
const IN_TABLE: Byte = Byte(2);

impl sealed::Sealed for Byte {}
impl Elem for Byte {
    type Slot = AtomicU8;
    const EXTRA_WORDS: usize = 2;
    #[inline(always)]
    fn load(slot: &AtomicU8) -> Byte {
        Byte(slot.load(Ordering::Acquire))
    }
    #[inline(always)]
    fn store(slot: &AtomicU8, Byte(b): Byte) {
        slot.store(b, Ordering::Release);
    }
    #[inline(always)]
    fn new_slot(Byte(b): Byte) -> AtomicU8 {
        AtomicU8::new(b)
    }
}
impl Item for Byte {
    const LAYOUT: Layout = Layout::Bytes;
    #[inline(always)]
    fn of(v: Value) -> Option<Byte> {
        v.as_bool().map(|b| Byte(b.into()))
    }
    #[inline(always)]
    unsafe fn value_at(h: *mut Header, i: usize) -> Value {
        // SAFETY: the caller's contract.
        let Byte(b) = unsafe { rvec::load(h, i) };
        if b < IN_TABLE.0 {
            Value::bool(b != 0)
        } else {
            // SAFETY: as above.
            unsafe { in_table(h, i) }
        }
    }
}

impl sealed::Sealed for () {}
impl Elem for () {
    type Slot = ();
    const EXTRA_WORDS: usize = 2;
    #[inline(always)]
    fn load(_: &()) {}
    #[inline(always)]
    fn store(_: &(), _: ()) {}
    #[inline(always)]
    fn new_slot(_: ()) {}
}
impl Item for () {
    const LAYOUT: Layout = Layout::Units;
    #[inline(always)]
    fn of(v: Value) -> Option<()> {
        v.is_nil().then_some(())
    }
    #[inline(always)]
    unsafe fn value_at(h: *mut Header, i: usize) -> Value {
        // SAFETY: the caller's contract.
        unsafe { in_table(h, i) }
    }
}

/// `$body` with the type `$T` of a slot of `$layout`.
macro_rules! by_layout {
    ($layout:expr, $T:ident => $body:expr) => {
        match $layout {
            Layout::Words => {
                type $T = Value;
                $body
            }
            Layout::Bytes => {
                type $T = Byte;
                $body
            }
            Layout::Units => {
                type $T = ();
                $body
            }
        }
    };
}

/// Whether an item takes no slot, so a block of any number of them has the same size.
const fn no_slot<T: Item>() -> bool {
    size_of::<T>() == 0
}

/// Write the layout of a new block of `T`s into its header.
///
/// # Safety
///
/// `h` is a block of `T`s that no other thread has seen.
unsafe fn tag<T: Item>(h: *mut Header) -> *mut Header {
    // SAFETY: the caller's contract.
    let cap = unsafe { &mut (*h).cap };
    debug_assert!(*cap >> LAYOUT_SHIFT == 0);
    *cap |= (T::LAYOUT as u64) << LAYOUT_SHIFT;
    h
}

/// The layout of block `h`.
///
/// # Safety
///
/// `h` is a live block of an [`Items`].
#[inline(always)]
unsafe fn layout_of(h: *mut Header) -> Layout {
    // SAFETY: the caller's contract; `cap` is never written once a block is shared.
    match unsafe { (*h).cap } >> LAYOUT_SHIFT {
        0 => Layout::Words,
        1 => Layout::Bytes,
        _ => Layout::Units,
    }
}

/// The slots of block `h`; 0 for a block of units, which needs none.
///
/// # Safety
///
/// As for [`layout_of`].
#[inline(always)]
unsafe fn cap_of(h: *mut Header) -> usize {
    // SAFETY: as in `layout_of`.
    (unsafe { (*h).cap } & !(!0 << LAYOUT_SHIFT)) as usize
}

/// The item count of block `h`.
///
/// # Safety
///
/// As for [`layout_of`]; the returned reference does not outlive the block.
#[inline(always)]
unsafe fn count<'a>(h: *mut Header, layout: Layout) -> &'a AtomicU64 {
    match layout {
        // SAFETY: the caller's contract.
        Layout::Words => unsafe { &(*h).len },
        // SAFETY: the caller's contract: a packed block has two words after its header, and they were
        // zeroed (`Elem::EXTRA_WORDS`).
        Layout::Bytes | Layout::Units => unsafe { &*h.add(1).cast::<AtomicU64>() },
    }
}

/// The side table of the packed block `h`: null for none.
///
/// # Safety
///
/// `h` is a live packed block; the returned reference does not outlive the block.
#[inline(always)]
unsafe fn table<'a>(h: *mut Header) -> &'a AtomicPtr<Header> {
    // SAFETY: the caller's contract, as in `count`: the second word, null at first.
    unsafe {
        &*h.add(1)
            .cast::<AtomicU64>()
            .add(1)
            .cast::<AtomicPtr<Header>>()
    }
}

/// The value of item `i` in the side table of the packed block `h`: `()` when it has none.
///
/// # Safety
///
/// `h` is a live packed block.
#[inline(always)]
unsafe fn in_table(h: *mut Header, i: usize) -> Value {
    // SAFETY: the caller's contract. The table lives as long as its block.
    unsafe {
        let t = table(h).load(Ordering::Acquire);
        if t.is_null() || i >= cap_of(t) {
            return Value::nil();
        }
        rvec::load(t, i)
    }
}

/// Store `v` as item `i` in the side table of the packed block `h`, which gets one of `cap` slots when
/// it has none. `false` when the table has no slot `i`.
///
/// # Safety
///
/// `h` is a live packed block.
unsafe fn put_in_table(h: *mut Header, cap: usize, i: usize, v: Value) -> bool {
    // SAFETY: the caller's contract. The table lives as long as its block.
    unsafe {
        let mut t = table(h).load(Ordering::Acquire);
        if t.is_null() {
            let new = new_block(Layout::Words, cap);
            (0..cap).for_each(|k| rvec::store(new, k, Value::nil()));
            t = match table(h).compare_exchange(t, new, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => new,
                Err(theirs) => {
                    free(new);
                    theirs
                }
            };
        }
        let fits = i < cap_of(t);
        if fits {
            rvec::store(t, i, v);
        }
        fits
    }
}

/// Write `v` into slot `i` of `h`, or give `false` when it does not fit the layout.
///
/// # Safety
///
/// `h` is a live block of `T`s with a slot `i`.
#[inline(always)]
unsafe fn put<T: Item>(h: *mut Header, i: usize, v: Value) -> bool {
    let item = T::of(v);
    if let Some(item) = item {
        // SAFETY: the caller's contract.
        unsafe { rvec::store(h, i, item) };
    }
    item.is_some()
}

/// Write `xs` into the slots of `h` from `at` on, or give `false` at the first that does not fit.
///
/// # Safety
///
/// `h` is a live block of `T`s with a slot for each of `xs`.
#[must_use]
unsafe fn fill<T: Item>(h: *mut Header, at: usize, xs: impl Iterator<Item = Value>) -> bool {
    if no_slot::<T>() {
        return true;
    }
    for (k, v) in xs.enumerate() {
        // SAFETY: the caller's contract.
        if !unsafe { put::<T>(h, at + k, v) } {
            return false;
        }
    }
    true
}

/// A new block of `layout` with `cap` slots and no items.
fn new_block(layout: Layout, cap: usize) -> *mut Header {
    by_layout!(layout, T => {
        let cap = if no_slot::<T>() { 0 } else { cap };
        // SAFETY: a new block of `T`s, which no other thread has seen.
        unsafe { tag::<T>(rvec::alloc_block::<T>(cap)) }
    })
}

/// A new block of `layout` with `cap` slots that holds the items of `from`, at most `cap`. A word block
/// when one of them does not fit: another thread can set such an item during the copy.
fn copy_block(layout: Layout, cap: usize, from: &View<'_>) -> *mut Header {
    let h = new_block(layout, cap);
    // One loop per pair of layouts, so a grow of a word list tests no layout per item.
    // SAFETY: `h` is a new block with a slot for each item, and `from` shows a live block.
    unsafe {
        let fits = by_layout!(from.layout, S => {
            let items = (0..from.len).map(|i| S::value_at(from.h, i));
            by_layout!(layout, T => fill::<T>(h, 0, items))
        });
        // The items of a unit block are not looked at.
        if !fits || (layout == Layout::Units && from.has_table()) {
            free(h);
            return copy_block(Layout::Words, cap.max(from.len), from);
        }
        count(h, layout).store(from.len as u64, Ordering::Release);
    }
    h
}

/// The block of a list that never held an item: a word block with no slots, and the word that a packed
/// block has for its count, which compiled code can read before it knows the layout.
#[repr(C)]
struct Empty(Header, AtomicU64);
static EMPTY: Empty = Empty(
    Header {
        cap: 0,
        len: AtomicU64::new(0),
    },
    AtomicU64::new(0),
);

/// The address of [`EMPTY`].
#[inline(always)]
fn empty() -> *mut Header {
    ptr::from_ref(&EMPTY).cast::<Header>().cast_mut()
}

/// The growable items of a list (see the module doc).
pub struct Items {
    /// Never null.
    ptr: AtomicPtr<Header>,
}

impl Default for Items {
    fn default() -> Self {
        Self::new()
    }
}

/// Where compiled code finds an item, a count and a layout (`vm/jit_access.rs`): the block pointer in
/// an [`Items`], and the rest from the start of the block. A word block is read as an `RVec`'s.
#[cfg(feature = "jit")]
impl Items {
    pub(super) const BLOCK: usize = std::mem::offset_of!(Items, ptr);
    /// The word whose top bits are the layout: `word >> LAYOUT_SHIFT`.
    pub(super) const LAYOUT: usize = std::mem::offset_of!(Header, cap);
    pub(super) const LAYOUT_SHIFT: u32 = LAYOUT_SHIFT;
    pub(super) const WORDS: u8 = Layout::Words as u8;
    pub(super) const BYTES: u8 = Layout::Bytes as u8;
    /// The item count of a packed block.
    pub(super) const COUNT: usize = size_of::<Header>();
    /// The first item of a byte block: 0 or 1 in one byte.
    pub(super) const FIRST_BYTE: usize = rvec::data_offset::<Byte>();
}

impl Items {
    /// No items and no block of its own.
    pub fn new() -> Self {
        Self::from_block(empty())
    }

    fn from_block(h: *mut Header) -> Self {
        Items {
            ptr: AtomicPtr::new(h),
        }
    }

    /// No items, with room for `cap` words.
    pub fn with_capacity(cap: usize) -> Self {
        if cap == 0 {
            return Self::new();
        }
        Self::from_block(new_block(Layout::Words, cap))
    }

    /// The items `xs`, in the smallest layout that holds them, at exactly their number.
    pub fn from_slice(xs: &[Value]) -> Self {
        if xs.is_empty() {
            return Self::new();
        }
        let layout = Layout::of_all(xs);
        let h = new_block(layout, xs.len());
        // SAFETY: a new block with a slot for each of `xs`, and each fits the layout.
        unsafe {
            let fits = by_layout!(layout, T => fill::<T>(h, 0, xs.iter().copied()));
            debug_assert!(fits);
            count(h, layout).store(xs.len() as u64, Ordering::Release);
        }
        Self::from_block(h)
    }

    /// One snapshot of the block and its count. Do not hold it across a safepoint, as for
    /// [`RVec::view`](super::rvec::RVec::view).
    #[inline]
    pub fn view(&self) -> View<'_> {
        let h = self.ptr.load(Ordering::Acquire);
        // SAFETY: a block this list pointed to is live until a stop, and this thread holds it only until
        // its next safepoint.
        let (len, layout) = unsafe {
            let layout = layout_of(h);
            (count(h, layout).load(Ordering::Acquire) as usize, layout)
        };
        View {
            h,
            len,
            layout,
            _v: PhantomData,
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.view().len
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Whether the block has no slot for a value that can name an object.
    pub fn is_leaf(&self) -> bool {
        let v = self.view();
        v.layout != Layout::Words && !v.has_table()
    }

    /// The bytes of the slots of the block and of its side table, used or not.
    pub fn heap_bytes(&self) -> usize {
        let v = self.view();
        let slots = by_layout!(v.layout, T => v.cap() * size_of::<T>());
        slots + v.table_cap() * size_of::<Value>()
    }

    /// Item `i`. Panics when `i` is at or past the count.
    #[inline]
    pub fn get(&self, i: usize) -> Value {
        self.view().get(i)
    }

    /// Item `i`, or `None` when `i` is at or past the count (one snapshot answers both).
    #[inline]
    pub fn try_get(&self, i: usize) -> Option<Value> {
        let v = self.view();
        // SAFETY: `i < len` of the snapshot.
        (i < v.len).then(|| unsafe { v.load(i) })
    }

    /// The items of one snapshot.
    pub fn iter(&self) -> Iter<'_> {
        self.view().into_iter()
    }

    /// A copy of the items of one snapshot.
    pub fn to_vec(&self) -> Vec<Value> {
        self.iter().collect()
    }

    /// Swap the block that `old` shows for a new one of `layout`, with its items and at least
    /// `min_cap` slots. Only the thread whose swap wins retires the old block, on `heap`'s list; a
    /// loser frees its own block. Either way the caller takes a new view.
    #[cold]
    fn rebuild(&self, heap: &Heap, old: &View<'_>, layout: Layout, min_cap: usize) {
        // An empty list can change its layout with each item: it takes a block for what it needs, so that
        // a big old capacity is not allocated again each time.
        let had = if old.len == 0 { 0 } else { old.cap() };
        let cap = match layout {
            Layout::Words if had < min_cap => rvec::grown_cap::<Value>(had, min_cap),
            Layout::Bytes if had < min_cap => rvec::grown_cap::<Byte>(had, min_cap),
            Layout::Words | Layout::Bytes | Layout::Units => had,
        };
        let new = copy_block(layout, cap, old);
        match self
            .ptr
            .compare_exchange(old.h, new, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => retire(heap, old.h),
            // SAFETY: the swap failed, so no list points to `new` and no thread saw it.
            Err(_) => unsafe { free(new) },
        }
    }

    /// Replace item `i`, and touch no other item (see the module doc). Panics when `i` is at or past
    /// the count.
    #[inline]
    pub fn set(&self, heap: &Heap, i: usize, v: Value) {
        let done = self.set_at(heap, |_| Some(i), v);
        debug_assert!(done.is_ok());
    }

    /// [`set`](Items::set) at the index that `at` gives for the count, or that count as an error when
    /// it gives none. One snapshot answers both.
    #[inline]
    pub fn set_at(
        &self,
        heap: &Heap,
        at: impl Fn(usize) -> Option<usize>,
        v: Value,
    ) -> Result<(), usize> {
        loop {
            let s = self.view();
            if s.set(at(s.len).ok_or(s.len)?, v) {
                return Ok(());
            }
            self.rebuild(heap, &s, Layout::Words, s.len);
        }
    }

    /// A block with room for `extra` more items, each of which fits `want`. An empty list takes that
    /// layout; a list of another layout or with a side table moves to words.
    fn room(&self, heap: &Heap, extra: usize, want: Layout) -> View<'_> {
        loop {
            let v = self.view();
            let need = (v.len.checked_add(extra)).unwrap_or_else(|| rvec::capacity_overflow());
            let tabled = v.has_table();
            let layout = if v.len == 0 || (v.layout == want && !tabled) {
                want
            } else {
                Layout::Words
            };
            let fits = layout == Layout::Units || need <= v.cap();
            if v.layout == layout && fits && !tabled {
                return v;
            }
            self.rebuild(heap, &v, layout, need);
        }
    }

    /// Append `v`; a grow or a change of layout retires the old block on `heap` (this thread's
    /// handle).
    #[inline]
    pub fn push(&self, heap: &Heap, v: Value) {
        let h = self.ptr.load(Ordering::Acquire);
        // SAFETY: a block this list pointed to is live until a stop. Its `len` is not 0 only when it
        // holds words, and its `cap` is then the plain number of slots.
        unsafe {
            let len = (*h).len.load(Ordering::Acquire);
            if len != 0 && len < (*h).cap {
                rvec::store(h, len as usize, v);
                (*h).len.store(len + 1, Ordering::Release);
                return;
            }
        }
        self.push_slow(heap, v);
    }

    /// [`push`](Items::push) on an empty, a packed or a full list.
    #[inline(never)]
    fn push_slow(&self, heap: &Heap, v: Value) {
        let mut s = self.view();
        let want = Layout::of(v);
        // A packed block with a free slot, before the general case.
        if s.layout != want || want == Layout::Words || s.len >= s.cap() || s.has_table() {
            s = self.room(heap, 1, want);
        }
        // SAFETY: `room` left a slot at `len`, and `v` fits the layout.
        unsafe {
            s.store_new(s.len, v);
            s.set_count(s.len + 1);
        }
    }

    pub fn pop(&self) -> Option<Value> {
        let s = self.view();
        let last = s.len.checked_sub(1)?;
        // SAFETY: `last < len` of the snapshot.
        unsafe {
            let v = s.load(last);
            s.set_count(last);
            Some(v)
        }
    }

    /// Insert `v` at `i`, shifting the tail right, or at the end when `i` is past it, as Python's
    /// `insert` clamps (another thread can shrink the list after the caller read its length).
    pub fn insert(&self, heap: &Heap, i: usize, v: Value) {
        let s = self.room(heap, 1, Layout::of(v));
        let i = i.min(s.len);
        // SAFETY: `room` left a slot at `len`, `i <= len`, and `v` fits the layout.
        unsafe {
            by_layout!(s.layout, T => rvec::open_gap::<T>(s.h, i, s.len));
            s.store_new(i, v);
            s.set_count(s.len + 1);
        }
    }

    /// Remove and return item `i`, shifting the tail left, or `None` when `i` is at or past the count
    /// (one snapshot answers both).
    pub fn remove(&self, heap: &Heap, i: usize) -> Option<Value> {
        loop {
            let s = self.view();
            if i >= s.len {
                return None;
            }
            if s.has_table() {
                self.rebuild(heap, &s, Layout::Words, s.len);
                continue;
            }
            // SAFETY: `i < len` of the snapshot.
            unsafe {
                let v = s.load(i);
                by_layout!(s.layout, T => rvec::close_gap::<T>(s.h, i, s.len));
                s.set_count(s.len - 1);
                return Some(v);
            }
        }
    }

    /// Remove every item; frees nothing.
    #[cfg(test)]
    pub fn clear(&self) {
        let s = self.view();
        if s.len > 0 {
            // SAFETY: a list with an item has a block of its own.
            unsafe { s.set_count(0) };
        }
    }

    /// Append `xs`; a grow or a change of layout retires the old block on `heap`.
    pub fn extend_from_slice(&self, heap: &Heap, xs: &[Value]) {
        if xs.is_empty() {
            return;
        }
        let s = self.room(heap, xs.len(), Layout::of_all(xs));
        // SAFETY: `room` left a slot for each of `xs`, and each fits the layout.
        unsafe {
            let fits = by_layout!(s.layout, T => fill::<T>(s.h, s.len, xs.iter().copied()));
            debug_assert!(fits);
            s.set_count(s.len + xs.len());
        }
    }

    /// Replace every item with `xs`: a new block, swapped in; the old block retires on `heap`.
    pub fn replace(&self, heap: &Heap, xs: &[Value]) {
        let new = (Self::from_slice(xs).ptr).swap(empty(), Ordering::Relaxed);
        retire(heap, self.ptr.swap(new, Ordering::AcqRel));
    }
}

/// Put `old`, a block that no list points to any more, on `heap`'s retire list.
fn retire(heap: &Heap, old: *mut Header) {
    if old != empty() {
        // SAFETY: the caller swapped `old` out in this step, so it is live until the next stop, and its
        // side table with it.
        unsafe {
            let layout = layout_of(old);
            if layout != Layout::Words {
                let none = ptr::null_mut();
                let t =
                    table(old).compare_exchange(none, empty(), Ordering::AcqRel, Ordering::Acquire);
                if let Err(t) = t {
                    retire(heap, t);
                }
            }
            by_layout!(layout, T => rvec::retire::<T>(heap, old, cap_of(old)));
        }
    }
}

/// Free block `h` and its side table at once.
///
/// # Safety
///
/// `h` is a block of an [`Items`], not [`EMPTY`], that no thread can reach any more.
unsafe fn free(h: *mut Header) {
    let p = NonNull::new(h.cast::<u8>()).expect("a block is not null");
    // SAFETY: the caller's contract; the layout and `cap` are those the block was allocated with.
    unsafe {
        let layout = layout_of(h);
        if layout != Layout::Words {
            let t = table(h).load(Ordering::Acquire);
            if !t.is_null() && t != empty() {
                free(t);
            }
        }
        let cap = cap_of(h);
        let mem = by_layout!(layout, T => rvec::block_layout::<T>(cap));
        rvec::free_block(p, mem);
    }
}

impl Drop for Items {
    /// As for an `RVec`: no reader is left.
    fn drop(&mut self) {
        let h = *self.ptr.get_mut();
        if h != empty() {
            // SAFETY: `&mut self`: no other thread reaches this list.
            unsafe { free(h) };
        }
    }
}

impl Clone for Items {
    /// A new block in the same layout, at exactly the snapshot's count.
    fn clone(&self) -> Self {
        let v = self.view();
        if v.len == 0 {
            return Self::new();
        }
        Self::from_block(copy_block(v.layout, v.len, &v))
    }
}

impl std::fmt::Debug for Items {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl From<Vec<Value>> for Items {
    fn from(xs: Vec<Value>) -> Self {
        Self::from_slice(&xs)
    }
}

impl<'a> IntoIterator for &'a Items {
    type Item = Value;
    type IntoIter = Iter<'a>;
    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

/// See [`Items::view`].
#[derive(Clone, Copy)]
pub struct View<'a> {
    h: *mut Header,
    len: usize,
    layout: Layout,
    _v: PhantomData<&'a Items>,
}

impl<'a> View<'a> {
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// The slots of the block; 0 for one of units.
    #[inline]
    fn cap(&self) -> usize {
        // SAFETY: the snapshot's block is live until the next safepoint.
        unsafe { cap_of(self.h) }
    }

    /// The slots of the block's side table; 0 with none.
    fn table_cap(&self) -> usize {
        if !self.has_table() {
            return 0;
        }
        // SAFETY: a packed block, live until the next safepoint, and its table with it.
        unsafe { cap_of(table(self.h).load(Ordering::Acquire)) }
    }

    /// Whether the block has a side table, or was retired ([`retire`]).
    #[inline(always)]
    fn has_table(&self) -> bool {
        // SAFETY: a packed block, live until the next safepoint.
        self.layout != Layout::Words && unsafe { !table(self.h).load(Ordering::Acquire).is_null() }
    }

    /// Read item `i`.
    ///
    /// # Safety
    ///
    /// `i` is below the snapshot's `len`.
    #[inline(always)]
    unsafe fn load(&self, i: usize) -> Value {
        // SAFETY: `i < len <= cap` in the snapshot's block, live until the next safepoint.
        by_layout!(self.layout, T => unsafe { T::value_at(self.h, i) })
    }

    /// Write `v`, which fits the layout, into slot `i` for a new item.
    ///
    /// # Safety
    ///
    /// The snapshot's block has a slot `i`.
    #[inline(always)]
    unsafe fn store_new(&self, i: usize, v: Value) {
        // SAFETY: the caller's contract; the block is live until the next safepoint.
        let fits = by_layout!(self.layout, T => unsafe { put::<T>(self.h, i, v) });
        debug_assert!(fits);
    }

    /// Publish `n` items (Release: the slots below `n` are written first).
    ///
    /// # Safety
    ///
    /// The snapshot has a block with `n` slots.
    #[inline(always)]
    unsafe fn set_count(&self, n: usize) {
        // SAFETY: the caller's contract; the block is live until the next safepoint.
        unsafe { count(self.h, self.layout) }.store(n as u64, Ordering::Release);
    }

    /// Item `i` of the snapshot. Panics when `i` is at or past its `len`.
    #[inline]
    pub fn get(&self, i: usize) -> Value {
        assert!(i < self.len, "index out of range: {i} >= {}", self.len);
        // SAFETY: `i < len`.
        unsafe { self.load(i) }
    }

    /// Replace item `i` of the snapshot, and touch no other item. `false` when the block has no place
    /// for `v` (see the module doc on a unit block); a word block always has. Panics when `i` is at or
    /// past its `len`.
    #[inline]
    pub fn set(&self, i: usize, v: Value) -> bool {
        assert!(i < self.len, "index out of range: {i} >= {}", self.len);
        // SAFETY: `i < len <= cap` in the snapshot's block, live until the next safepoint.
        unsafe {
            match self.layout {
                Layout::Words => rvec::store(self.h, i, v),
                Layout::Bytes => match Byte::of(v) {
                    Some(b) => rvec::store(self.h, i, b),
                    None => {
                        if !put_in_table(self.h, self.cap(), i, v) {
                            return false;
                        }
                        rvec::store(self.h, i, IN_TABLE);
                    }
                },
                Layout::Units => {
                    if !v.is_nil() || self.has_table() {
                        return put_in_table(self.h, self.len, i, v);
                    }
                }
            }
        }
        true
    }

    /// The items of the snapshot `n` times over, in one block, or [`AllocFailed`] when it cannot be
    /// allocated.
    pub fn repeat(&self, n: usize) -> Result<Items, AllocFailed> {
        let words = self.layout == Layout::Units && self.has_table();
        self.repeat_in(if words { Layout::Words } else { self.layout }, n)
    }

    /// [`repeat`](View::repeat) in a block of `layout`, or in one of words when an item does not fit.
    fn repeat_in(&self, layout: Layout, n: usize) -> Result<Items, AllocFailed> {
        let total = self.len.checked_mul(n).ok_or(AllocFailed)?;
        by_layout!(layout, T => {
            let cap = if no_slot::<T>() { 0 } else { total };
            // SAFETY: a new block of `T`s with `cap` slots, which no other thread has seen.
            unsafe {
                let h = tag::<T>(rvec::try_alloc_block::<T>(cap)?);
                if !fill::<T>(h, 0, self.into_iter().take(cap)) {
                    free(h);
                    return self.repeat_in(Layout::Words, n);
                }
                for i in self.len..cap {
                    rvec::copy_slot::<T>(h, i - self.len, i);
                }
                count(h, layout).store(total as u64, Ordering::Release);
                Ok(Items::from_block(h))
            }
        })
    }
}

impl<'a> IntoIterator for View<'a> {
    type Item = Value;
    type IntoIter = Iter<'a>;
    #[inline]
    fn into_iter(self) -> Iter<'a> {
        Iter { v: self, i: 0 }
    }
}

/// See [`Items::iter`].
pub struct Iter<'a> {
    v: View<'a>,
    i: usize,
}

impl Iterator for Iter<'_> {
    type Item = Value;

    #[inline(always)]
    fn next(&mut self) -> Option<Value> {
        if self.i >= self.v.len {
            return None;
        }
        // SAFETY: `i < len` of the snapshot.
        let v = unsafe { self.v.load(self.i) };
        self.i += 1;
        Some(v)
    }

    /// One loop per layout, so a walk of a whole list tests the layout once.
    #[inline(always)]
    fn fold<B, F: FnMut(B, Value) -> B>(self, init: B, mut f: F) -> B {
        let mut acc = init;
        by_layout!(self.v.layout, T => for i in self.i..self.v.len {
            // SAFETY: `i < len` of the snapshot.
            acc = f(acc, unsafe { T::value_at(self.v.h, i) });
        });
        acc
    }

    /// Exact: the snapshot's `len` is fixed.
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = self.v.len - self.i;
        (n, Some(n))
    }
}

impl ExactSizeIterator for Iter<'_> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::rvec::{test_counts, test_serial};

    fn of(xs: &[Value]) -> Items {
        let (heap, items) = (Heap::new(), Items::new());
        xs.iter().for_each(|&x| items.push(&heap, x));
        items
    }

    fn layout(items: &Items) -> Layout {
        items.view().layout
    }

    #[test]
    fn a_packed_list_holds_a_byte_or_nothing_per_item() {
        let bools = of(&[Value::bool(true); 1000]);
        assert!(bools.heap_bytes() <= 2048, "{}", bools.heap_bytes());
        let units = of(&[Value::nil(); 1000]);
        assert_eq!((units.len(), units.heap_bytes()), (1000, 0));
        assert_eq!(rvec::block_layout::<Byte>(1000).size(), 32 + 1000);
        assert_eq!(rvec::block_layout::<()>(0).size(), 32);
        assert_eq!(of(&[Value::int(1); 1000]).heap_bytes(), 8 * 1024);
    }

    /// Compiled code tests the header's `len` for a word list, so a packed block must fail that test.
    #[test]
    fn a_packed_block_has_no_len_in_its_header() {
        for v in [Value::bool(true), Value::nil()] {
            let items = of(&[v; 9]);
            // SAFETY: the list is live and has a block.
            let len = unsafe { (*items.view().h).len.load(Ordering::Acquire) };
            assert_eq!((len, items.len()), (0, 9));
        }
    }

    /// Every op on every layout, with an item that fits and one that does not, against a `Vec`.
    #[test]
    fn edits_match_a_vec() {
        let heap = Heap::new();
        let vals = [
            Value::bool(true),
            Value::bool(false),
            Value::nil(),
            Value::int(7),
        ];
        for a in vals {
            for b in vals {
                for n in 0..6 {
                    let start = vec![a; n];
                    let check = |what: &str, got: &Items, want: &[Value]| {
                        assert!(got.to_vec() == want, "{what} {a:?} x {n}, {b:?}: {got:?}");
                    };
                    let edit = |what: &str, on: &dyn Fn(&Items), to: &dyn Fn(&mut Vec<Value>)| {
                        let (got, mut want) = (Items::from_slice(&start), start.clone());
                        on(&got);
                        to(&mut want);
                        check(what, &got, &want);
                        // The copy keeps the items, and the list still takes any item.
                        check(what, &got.clone(), &want);
                        got.push(&heap, a);
                        got.push(&heap, b);
                        want.extend([a, b]);
                        check(what, &got, &want);
                    };
                    edit("push", &|i| i.push(&heap, b), &|v| v.push(b));
                    edit("insert", &|i| i.insert(&heap, n / 2, b), &|v| {
                        v.insert(n / 2, b)
                    });
                    edit("extend", &|i| i.extend_from_slice(&heap, &[b, a]), &|v| {
                        v.extend([b, a])
                    });
                    edit("replace", &|i| i.replace(&heap, &[b, b]), &|v| {
                        *v = vec![b, b]
                    });
                    edit("clear", &|i| i.clear(), &|v| v.clear());
                    edit("pop", &|i| assert!(i.pop() == (n > 0).then_some(a)), &|v| {
                        v.pop();
                    });
                    if n > 0 {
                        edit("set", &|i| i.set(&heap, n - 1, b), &|v| v[n - 1] = b);
                        edit(
                            "remove",
                            &|i| assert!(i.remove(&heap, 0) == Some(a)),
                            &|v| {
                                v.remove(0);
                            },
                        );
                        let mixed = Items::from_slice(&[a, b]).view().repeat(n);
                        check("repeat", &mixed.expect("fits"), &[a, b].repeat(n));
                    }
                }
            }
        }
    }

    #[test]
    fn an_empty_list_takes_the_layout_of_its_next_item() {
        let heap = Heap::new();
        let items = Items::with_capacity(100);
        for (v, want) in [
            (Value::bool(true), Layout::Bytes),
            (Value::int(1), Layout::Words),
            (Value::nil(), Layout::Units),
            (Value::bool(false), Layout::Bytes),
        ] {
            items.push(&heap, v);
            assert_eq!(layout(&items), want);
            assert!(items.pop() == Some(v));
        }
        items.extend_from_slice(&heap, &[Value::nil(); 3]);
        assert_eq!(layout(&items), Layout::Units);
        items.push(&heap, Value::bool(true));
        assert_eq!(layout(&items), Layout::Words);
        assert_eq!(
            layout(&Items::from_slice(&[Value::bool(true), Value::int(1)])),
            Layout::Words
        );
    }

    /// A set by index keeps the block, so it can lose no write to another item, and every reader of the
    /// list sees the value.
    #[test]
    fn a_set_keeps_the_block() {
        let heap = Heap::new();
        for start in [Value::bool(true), Value::nil()] {
            let items = Items::from_slice(&[start; 5]);
            let block = items.view().h;
            let mut want = vec![start; 5];
            for (i, v) in [
                (1, Value::int(7)),
                (3, Value::bool(false)),
                (4, Value::nil()),
                (1, Value::bool(true)),
                (0, Value::int(8)),
                (1, Value::int(9)),
                (3, start),
            ] {
                items.set(&heap, i, v);
                want[i] = v;
                assert!(items.view().h == block, "the block moved");
                assert!(items.to_vec() == want && (0..5).all(|k| items.get(k) == want[k]));
                let walked = items.iter().fold(Vec::new(), |mut seen, v| {
                    seen.push(v);
                    seen
                });
                assert!(walked == want);
                assert!(items.clone().to_vec() == want);
                let twice = items.view().repeat(2).expect("fits");
                assert!(twice.to_vec() == want.repeat(2));
            }
            assert!(!items.is_leaf());
            assert!(items.heap_bytes() >= 40, "the table is counted");
            // An op that changes the length keeps the values.
            assert!(items.pop() == want.pop());
            items.insert(&heap, 1, start);
            want.insert(1, start);
            assert!(items.to_vec() == want && layout(&items) == Layout::Words);
        }
    }

    #[test]
    fn a_remove_keeps_the_items_of_the_side_table() {
        let heap = Heap::new();
        for start in [Value::bool(true), Value::nil()] {
            let items = Items::from_slice(&[start; 4]);
            items.set(&heap, 2, Value::int(5));
            assert!(items.remove(&heap, 9).is_none());
            assert!(items.remove(&heap, 0) == Some(start));
            assert!(items.to_vec() == [start, Value::int(5), start]);
            items.insert(&heap, 9, Value::int(6));
            assert!(
                items.get(3) == Value::int(6),
                "an insert past the end appends"
            );
        }
    }

    /// A push that raced with the set that made a unit block's table leaves items past the table.
    #[test]
    fn an_item_past_the_side_table_reads_and_sets() {
        let heap = Heap::new();
        let items = Items::from_slice(&[Value::nil(); 3]);
        items.set(&heap, 0, Value::int(1));
        // SAFETY: a unit block has room for any count.
        unsafe { items.view().set_count(5) };
        assert!(items.get(4) == Value::nil() && items.iter().count() == 5);
        items.set(&heap, 4, Value::int(2));
        let want = [1, 0, 0, 0, 2].map(|n| if n == 0 { Value::nil() } else { Value::int(n) });
        assert!(items.to_vec() == want);
    }

    /// A list that is empty again and changes its layout does not take its old capacity again.
    #[test]
    fn an_empty_list_drops_its_old_capacity() {
        let heap = Heap::new();
        let items = Items::with_capacity(1000);
        items.push(&heap, Value::int(1));
        assert_eq!(items.view().cap(), 1000, "a reserved word block is used");
        items.clear();
        items.push(&heap, Value::bool(true));
        assert!(items.view().cap() < 10);
        items.clear();
        items.push(&heap, Value::int(1));
        assert!(items.view().cap() < 10);
    }

    /// Each block is freed once and with the size it was allocated with: the retired ones by the sweep,
    /// the current one by the drop.
    #[test]
    fn every_block_is_freed() {
        let _g = test_serial();
        let (made, freed) = test_counts();
        let mut heap = Heap::new();
        let items = Items::new();
        for v in [Value::nil(), Value::bool(true), Value::int(3)] {
            for _ in 0..20 {
                items.push(&heap, v);
            }
        }
        items.clear();
        items.push(&heap, Value::bool(true));
        assert_eq!(items.len(), 1);
        // Side tables: one retires with its block, one goes with the drop.
        for v in [Value::nil(), Value::bool(true)] {
            items.replace(&heap, &[v; 3]);
            items.set(&heap, 1, Value::int(4));
        }
        heap.sweep();
        drop(items);
        let (made_now, freed_now) = test_counts();
        assert!(made_now > made);
        assert_eq!(made_now - made, freed_now - freed);
    }
}
