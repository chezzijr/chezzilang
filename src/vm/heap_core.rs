//! The shared half of the GC heap: slots, free list, mark bits, and the GC counters.
//!
//! A [`HeapCore`] holds the state that every runner thread of one run shares (M1.7), behind an
//! `Arc`: `Vm::new` makes the run's core, and `Vm::spawn_worker` gives every other `Vm` of the run
//! a handle on it (`Heap::attach`). `Heap` (`vm/heap.rs`) is the per-`Vm` handle: it keeps a small
//! cache of free slots and the counts it has not yet added to the run-wide trigger.
//!
//! The counters are atomics, not fields under a lock: `alloc` reads `mem_cap`, and
//! `should_collect` (every instruction) reads `next_gc` and `mem_cap` each time its handle's
//! cached threshold (`Heap.gc_check_at`) is reached. A lock there would cost a lock round trip. A
//! `Relaxed` atomic load is a plain load. The free list and the slab append share
//! one lock (`alloc_lock`). A handle takes it once per refill of its free-slot cache: up to 64
//! freed slots, or up to 64 new slots (one new slot per lock below slot 64).
//!
//! Pacing is run-wide: `allocs` and `bytes` count what every handle allocated and charged since the
//! last sweep. A handle adds its own count at most every `FLUSH_EVERY` allocations
//! (`Heap::should_collect`) and when it drops, and asks for a collection when the run's count
//! reaches `next_gc` (twice the objects the last sweep kept, or the live bytes without text payloads
//! counted in objects, at least 256: `record_live`), or when the run's charged bytes reach the byte
//! goal: with the cap off the live bytes of the last sweep, at least 16 MiB (the shape of Go's
//! GOGC=100), and under a `--max-heap` cap a quarter of the cap. A third trigger reads the retired
//! `RVec` bytes that wait for a sweep (this handle's list and the run's):
//! it fires when they reach the live bytes of the last sweep, at least 1 MiB, so a grow loop that
//! allocates no object frees its old blocks long before the byte goal.

use super::fxhash::FxHashMap;
use super::heap::{Fields, Obj};
use super::heap_slab::{BLOCK, Slab, SlabAppend, Slot, SlotBits};
use super::rvec::RetireList;
use super::value::{GcRef, Value};
use crate::base::hooks::{Hook, Unhooked};
use crate::base::method_table::MethodEntry;
use crate::base::op::{Program, VID_OK, VID_SOME};
use crate::lexer::Span;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard};

/// Whether `o` is a handle on an `Arc` core: its state lives outside every heap, so dropping the
/// handle can drop the core (and run its destructor: take a lock, close an fd), which the sweep
/// defers to its graveyard. M5d: no such drop writes to an fd (a dropped `buffered` writer
/// discards its tail), and none can block.
fn is_arc_core(o: &Obj) -> bool {
    match o {
        Obj::Cffi(_)
        | Obj::Channel(_)
        | Obj::Shared(_)
        | Obj::RwShared(_)
        | Obj::Atomic(_)
        | Obj::AtomicInt(_)
        | Obj::Fd(_) => true,
        Obj::Str(_)
        | Obj::Bytes(_)
        | Obj::BigInt(_)
        | Obj::FloatBox(_)
        | Obj::Ptr(_)
        | Obj::Func { .. }
        | Obj::Native { .. }
        | Obj::Builtin(_)
        | Obj::Tuple(_)
        | Obj::Enum { .. }
        | Obj::ByteArray(_)
        | Obj::Iter { .. }
        | Obj::List(_)
        | Obj::Map(_)
        | Obj::Set(_)
        | Obj::Struct { .. }
        | Obj::Cell(_)
        | Obj::Closure { .. }
        | Obj::Module(_)
        | Obj::Generator(_) => false,
    }
}

/// Smallest GC threshold — don't collect until at least this many objects have been allocated
/// since the last collection (avoids thrashing on tiny programs).
const MIN_GC_THRESHOLD: usize = 256;

/// How many bytes may be allocated between two samples of a live `--max-heap` cap: a quarter of the
/// cap bounds the overshoot, and the 64 KB floor stops a tiny cap from GC-ing per store.
pub(super) fn cap_step(cap: usize) -> usize {
    (cap / 4).max(64 * 1024)
}

/// A value that holds no data, by its type: a run has one object for each that can be shared
/// ([`EmptyTable`]).
#[derive(Clone, Copy)]
pub(super) enum Empty {
    /// A struct with no fields.
    Struct(u32),
    /// A variant with no payload.
    Variant(u32),
    /// `?()`: `Ok` or `Some` around `()`.
    Unit(u32),
}

impl Empty {
    /// What `obj` is, or `None` when it holds data or its type is not registered (`TID_NONE`,
    /// `VID_NONE`): two such types would share one id.
    #[inline(always)]
    pub(super) fn of(obj: &Obj) -> Option<Empty> {
        let empty = if let Obj::Struct { tid, fields } = obj {
            fields.is_empty().then_some(Empty::Struct(*tid))
        } else if let Obj::Enum {
            variant_id,
            payload,
        } = obj
        {
            match payload.len() {
                0 => Some(Empty::Variant(*variant_id)),
                1 if matches!(*variant_id, VID_OK | VID_SOME)
                    && payload.get(0).is_some_and(Value::is_nil) =>
                {
                    Some(Empty::Unit(*variant_id))
                }
                _ => None,
            }
        } else {
            None
        };
        empty.filter(|e| e.id() != u32::MAX)
    }

    fn id(self) -> u32 {
        match self {
            Empty::Struct(id) | Empty::Variant(id) | Empty::Unit(id) => id,
        }
    }

    /// Whether a program can tell two objects of this value apart, so that each needs its own:
    /// - the type has an `error` method, its own or a protocol's default, so `!x` can stamp the value
    ///   with its line (`Vm::stamp_err_span`);
    /// - the type writes its own `eq`, which can answer `false` for two equal values. A container looks
    ///   at identity first, so one object would hide that answer. Equality by fields is no such method.
    pub(super) fn has_identity(self, program: &Program) -> bool {
        let methods = &program.methods;
        let entry = |name| match (methods.names().get(name), self) {
            (Some(id), Empty::Struct(tid)) => methods.of_struct(tid, id),
            (Some(id), Empty::Variant(vid) | Empty::Unit(vid)) => methods.of_enum(vid, id),
            (None, _) => MethodEntry::Miss,
        };
        entry(Unhooked::Error.method()) != MethodEntry::Miss
            || matches!(entry(Hook::Eq.method()), MethodEntry::Proto { .. })
    }

    /// A new object of this value.
    pub(super) fn object(self) -> Obj {
        match self {
            Empty::Struct(tid) => Obj::Struct {
                tid,
                fields: Fields::from_slice(&[]),
            },
            Empty::Variant(variant_id) => Obj::Enum {
                variant_id,
                payload: Fields::from_slice(&[]),
            },
            Empty::Unit(variant_id) => Obj::Enum {
                variant_id,
                payload: Fields::from_slice(&[Value::nil()]),
            },
        }
    }
}

/// What the run knows of one [`Empty`] value.
#[derive(Clone, Copy, Debug, Default)]
pub(super) enum Share {
    /// Not made yet.
    #[default]
    Unknown,
    /// An object per value ([`Empty::has_identity`]).
    Never,
    /// The one object.
    One(GcRef),
}

/// The [`Share`] of each [`Empty`] value made so far. It grows on use, because the interactive mode
/// adds types to a run.
#[derive(Debug, Default)]
pub(super) struct EmptyTable {
    slots: Vec<Share>,
}

impl EmptyTable {
    fn at(e: Empty) -> usize {
        let shape = match e {
            Empty::Struct(_) => 0,
            Empty::Variant(_) => 1,
            Empty::Unit(_) => 2,
        };
        e.id() as usize * 3 + shape
    }

    #[inline]
    pub(super) fn get(&self, e: Empty) -> Share {
        self.slots.get(Self::at(e)).copied().unwrap_or_default()
    }

    pub(super) fn set(&mut self, e: Empty, share: Share) {
        let at = Self::at(e);
        if self.slots.len() <= at {
            self.slots.resize(at + 1, Share::Unknown);
        }
        self.slots[at] = share;
    }

    /// The shared objects.
    pub(super) fn iter(&self) -> impl Iterator<Item = GcRef> + '_ {
        self.slots.iter().filter_map(|s| match s {
            Share::One(h) => Some(*h),
            Share::Unknown | Share::Never => None,
        })
    }
}

/// How many free slots a handle takes from the core at once.
const FREE_BATCH: usize = 64;

/// Process-wide source for [`HeapCore::id`]: one fresh id per core, never reused.
static NEXT_HEAP_ID: AtomicU64 = AtomicU64::new(1);

/// What `alloc_lock` guards: the free slots and the right to append to the slab.
#[derive(Debug)]
struct AllocState {
    free: FreeList,
    append: SlabAppend,
}

/// The free slots, and which blocks of [`BLOCK`] slots hold any other slot. A sweep walks those blocks
/// only: slots are never given back, so a sweep of the whole slab made a loop that ran after 500k objects
/// died walk 500k empty slots once per 256 allocations.
#[derive(Debug, Default)]
struct FreeList {
    /// Slot numbers, used as a stack: the last freed is the first reused.
    stack: Vec<u32>,
    /// Every block of the slab.
    blocks: Vec<Block>,
    /// Every block with a slot that is not on `stack` (it holds an object, or a handle caches it),
    /// and blocks that became free since the last sweep. Each block is here once at most: a sweep that
    /// met a block twice would free its live objects.
    in_use: Vec<u32>,
}

#[derive(Debug, Clone)]
struct Block {
    /// How many of its slots are on the stack.
    free: u8,
    /// Whether it is in `in_use`.
    listed: bool,
}

impl FreeList {
    /// The slab now has `slots` slots; the new ones are not on the stack.
    fn cover(&mut self, slots: usize) {
        let blocks = slots.div_ceil(BLOCK);
        self.in_use.extend(self.blocks.len() as u32..blocks as u32);
        self.blocks.resize(
            blocks,
            Block {
                free: 0,
                listed: true,
            },
        );
    }

    /// Move up to `n` slots from the top of the stack to `cache`, in order.
    fn move_top(&mut self, n: usize, cache: &mut Vec<u32>) {
        let from = self.stack.len().saturating_sub(n);
        for run in self.stack[from..].chunk_by(|a, b| *a as usize / BLOCK == *b as usize / BLOCK) {
            let at = run[0] as usize / BLOCK;
            let block = &mut self.blocks[at];
            block.free -= run.len() as u8;
            if !std::mem::replace(&mut block.listed, true) {
                self.in_use.push(at as u32);
            }
        }
        cache.extend(self.stack.drain(from..));
    }

    /// Put the slots of `cache` on top of the stack, in order.
    fn give_back(&mut self, cache: &mut Vec<u32>) {
        for &idx in &*cache {
            self.blocks[idx as usize / BLOCK].free += 1;
        }
        self.stack.append(cache);
    }

    /// Take the blocks whose slots are all on the stack out of `in_use`.
    fn unlist_free_blocks(&mut self) {
        let blocks = &mut self.blocks;
        self.in_use.retain(|&at| {
            let block = &mut blocks[at as usize];
            block.listed = (block.free as usize) < BLOCK;
            block.listed
        });
    }
}

/// The shared heap state. See the module doc.
#[derive(Debug)]
pub struct HeapCore {
    /// Private: [`get`](HeapCore::get), [`slot_mut`](HeapCore::slot_mut) and
    /// [`iter`](HeapCore::iter) are the only ways to a slot, and only `heap.rs` holds a core.
    slots: Slab,
    alloc_lock: Mutex<AllocState>,
    /// GC mark bits, one per slot. Two writers:
    /// - the collector (`mark`, `sweep_slots`) sets and clears bits with a load and a store, while
    ///   no handle allocates (the collector runs alone);
    /// - `reuse` clears the bit of the slot it hands out with `fetch_and`, because two handles can
    ///   reuse slots of one word at once.
    ///
    /// Post-sweep invariant: all bits of live slots 0 (survivors cleared). A free slot can keep a
    /// stray mark (see `reuse`).
    marks: SlotBits,
    /// A per-core identity, assigned once at construction from a process-wide counter. Tests read
    /// it (`Heap::id`) to prove every handle of a run shares one core.
    id: u64,
    /// A handle collects once the run's `allocs` reach this; grows with the live set after each
    /// collection (`record_live`).
    next_gc: AtomicUsize,
    /// Objects every handle allocated since the last sweep, as far as the handles added them
    /// (`flush_allocs`). The trigger compares it with `next_gc`.
    allocs: AtomicUsize,
    /// Bytes every handle charged since the last sweep (`flush_bytes`): the `--max-heap` byte
    /// trigger's run-wide count.
    bytes: AtomicUsize,
    /// Sweeps so far: tells two over-cap sweeps apart (`Vm::over_cap_abort`).
    sweeps: AtomicU32,
    /// Peak of `live_bytes()` sampled at each `sweep()`: the memory probe's high-water mark
    /// (reported behind `CHEZZI_HEAP_STATS=1`). The Phase-1 8B-`Value` gate compares this.
    peak_live_bytes: AtomicUsize,
    /// `chezzi test --max-heap`: the per-test live-heap cap in bytes (`0` = OFF, the default; the
    /// `chezzi run` engine never sets it). Checked once per `sweep()` against the `lb` already
    /// computed for `peak_live_bytes`, so it costs one `!= 0 &&` on the common (cap-off) path.
    mem_cap: AtomicUsize,
    /// Re-evaluated by every `sweep()` to `mem_cap != 0 && live_bytes() > mem_cap`. The VM reads it
    /// at its GC boundary to hard-abort the running test, re-observed each sweep like a cancel
    /// checkpoint (so a runaway `defer` during the abort unwind re-trips it); cleared per test by
    /// `clear_over_cap`.
    over_cap: AtomicBool,
    /// `live_bytes()` as of the last `sweep()`: the cap-off byte goal (`Heap::bytes_gc_threshold`).
    last_live_bytes: AtomicUsize,
    /// W8-22: the origin span of an error (its first `!x` or the `recover` that caught it), keyed
    /// on the RAW SLOT INDEX of the `Err` payload's `GcRef`. The key is a reused index (`alloc` reuses freed slots), so `sweep()`'s free branch
    /// is what makes this table sound: leaving an entry behind would hand a dead error's coordinates
    /// to whatever `alloc` reuses the slot for next.
    err_spans: Mutex<FxHashMap<u32, Span>>,
    /// The run's shared objects of values that hold no data, GC roots (`Vm::collect_from`). One table
    /// per run, so what a container finds by identity does not depend on the worker count.
    pub(super) empties: Mutex<EmptyTable>,
    /// M2: the `RVec` blocks the run's threads retired and handed in (`adopt_retired`). The
    /// sweep frees them with the world stopped (`vm/rvec.rs`).
    retired: RetireList,
}

/// `HeapCore` is shared by every handle of one core; a new `Cell` / `RefCell` in it must fail here.
const _: fn() = || {
    fn s<T: Sync + Send>() {}
    s::<HeapCore>();
};

/// Take `m`'s guard; a panic while it was held leaves the data whole, so poisoning is ignored.
pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Test-only count of the slots a sweep walked.
#[inline]
fn count_walked(_slots: usize) {
    #[cfg(test)]
    super::GC_WALKED_SLOTS.with(|c| c.set(c.get() + _slots));
}

impl Default for HeapCore {
    fn default() -> Self {
        let (slots, append) = Slab::new();
        HeapCore {
            slots,
            alloc_lock: Mutex::new(AllocState {
                free: FreeList::default(),
                append,
            }),
            marks: SlotBits::default(),
            id: NEXT_HEAP_ID.fetch_add(1, Ordering::Relaxed),
            next_gc: AtomicUsize::new(MIN_GC_THRESHOLD),
            allocs: AtomicUsize::new(0),
            bytes: AtomicUsize::new(0),
            sweeps: AtomicU32::new(0),
            peak_live_bytes: AtomicUsize::new(0),
            mem_cap: AtomicUsize::new(0),
            over_cap: AtomicBool::new(false),
            last_live_bytes: AtomicUsize::new(0),
            err_spans: Mutex::new(FxHashMap::default()),
            empties: Mutex::default(),
            retired: RetireList::default(),
        }
    }
}

impl HeapCore {
    /// See `Slab::segs`.
    #[cfg(feature = "jit")]
    pub(super) fn segs(&self) -> *const super::heap_slab::Segment {
        self.slots.segs()
    }

    /// Slot `h` (see `Slab::get`).
    #[inline]
    pub(super) fn get(&self, h: GcRef) -> &Slot {
        self.slots.get(h)
    }

    /// Slot `h`, writable.
    ///
    /// # Safety
    ///
    /// As for `Slab::slot_mut`: while the `&mut` lives, no other reference to slot `h` exists (a
    /// slot from the free list, an unpublished object, or a stopped world).
    #[inline]
    #[allow(clippy::mut_from_ref)]
    pub(super) unsafe fn slot_mut(&self, h: GcRef) -> &mut Slot {
        // SAFETY: the caller's contract is `Slab::slot_mut`'s; the gc_coord invariant (no sweep
        // while another handle runs, `vm/gc_coord.rs`) keeps the collector off the slot.
        unsafe { self.slots.slot_mut(h) }
    }

    /// Every slot of the blocks in use, so every object. Holds `alloc_lock` while the iterator lives.
    pub(super) fn iter(&self) -> impl Iterator<Item = &Slot> {
        let st = lock(&self.alloc_lock);
        (0..st.free.in_use.len())
            .flat_map(move |i| self.slots.block(st.free.in_use[i] as usize))
            .flat_map(|(_, slots)| {
                count_walked(slots.len());
                slots
            })
    }

    /// This core's identity, stamped once at construction. Never reused: a fresh core (one per
    /// run) always gets a fresh id, even after the process has torn down other cores.
    #[inline]
    pub(super) fn id(&self) -> u64 {
        self.id
    }

    /// For a handle whose free cache is empty: take a slot for `obj` and refill `cache`. The slot
    /// is the TOP of the core's free stack, and the refill is the next `FREE_BATCH - 1` below it,
    /// kept in order. When none is free, the slot is the first of up to `FREE_BATCH` new empty
    /// slots (`Slab::push_holes`), and the rest are cached so that the lowest number pops first.
    /// Either way, the cache hands out slot numbers in the order a single free list and one-slot
    /// appends would.
    pub(super) fn alloc_slot(&self, cache: &mut Vec<u32>, obj: Obj) -> GcRef {
        let idx = {
            let mut st = lock(&self.alloc_lock);
            st.free.move_top(FREE_BATCH, cache);
            match cache.pop() {
                Some(idx) => idx,
                None => {
                    let holes = self.slots.push_holes(FREE_BATCH, &mut st.append);
                    st.free.cover(holes.end);
                    cache.extend((holes.start + 1..holes.end).rev().map(|i| i as u32));
                    holes.start as u32
                }
            }
        };
        // SAFETY (gc_coord invariant: no sweep while this handle runs, `vm/gc_coord.rs`): `idx`
        // came off the free list or the slab end under `alloc_lock` just now, so no
        // other handle holds it.
        unsafe { self.reuse(idx, obj) }
    }

    /// Put a handle's cached free slots back on top of the core's stack, in order.
    pub(super) fn give_back(&self, cache: &mut Vec<u32>) {
        if !cache.is_empty() {
            lock(&self.alloc_lock).free.give_back(cache);
        }
    }

    /// Put `obj` into the empty slot `idx` from a handle's cache, clearing the slot's mark so the new
    /// object does not inherit it. The mark is 0 after a normal sweep, but a
    /// collection that marks a dangling ref and then panics in `children` (caught by
    /// `call.rs`) leaves a mark on a free slot, which `sweep_slots` never visits.
    ///
    /// # Safety
    ///
    /// `idx` is an empty slot the caller took from the core (`alloc_slot`'s refill of its cache)
    /// and holds alone: no other handle reuses it and no reference to it is live.
    #[inline]
    pub(super) unsafe fn reuse(&self, idx: u32, obj: Obj) -> GcRef {
        let h = GcRef(idx);
        // SAFETY: the caller holds the empty slot `idx` alone (the contract above), and the gc_coord
        // invariant keeps a sweep off it while the caller's handle runs (`vm/gc_coord.rs`).
        unsafe { self.slots.slot_mut(h) }.obj = Some(obj);
        // Load first: the bit is almost always clear, and a clear bit needs no write. Only the
        // collector sets marks, and it does not run while a handle allocates.
        if self.marks.get(idx as usize) {
            self.marks.clear(idx as usize);
        }
        h
    }

    /// The block counts match the stack, and `in_use` holds each block with another slot, once.
    #[cfg(test)]
    pub(super) fn assert_free_list(&self) {
        let st = lock(&self.alloc_lock);
        let mut on_stack = vec![0; st.free.blocks.len()];
        for &idx in &st.free.stack {
            on_stack[idx as usize / BLOCK] += 1;
        }
        let mut listed = vec![0; st.free.blocks.len()];
        for &at in &st.free.in_use {
            listed[at as usize] += 1;
        }
        for (at, block) in st.free.blocks.iter().enumerate() {
            assert_eq!(block.free, on_stack[at], "free slots of block {at}");
            assert_eq!(listed[at], block.listed as usize, "listed: block {at}");
            assert!(block.listed || block.free as usize == BLOCK, "block {at}");
        }
    }

    /// Live (allocated, not freed) object count: the slots that hold an object. Derived, not
    /// counted at `alloc`: a shared counter would cost every allocation an atomic add.
    #[cfg(test)]
    pub(super) fn live(&self) -> usize {
        self.slots.iter().filter(|s| s.obj.is_some()).count()
    }

    #[inline]
    pub(super) fn next_gc(&self) -> usize {
        self.next_gc.load(Ordering::Relaxed)
    }

    /// Add `n` allocations of one handle to the run's count; returns the run's count since the
    /// last sweep.
    #[inline]
    pub(super) fn flush_allocs(&self, n: usize) -> usize {
        if n == 0 {
            self.allocs.load(Ordering::Relaxed)
        } else {
            self.allocs.fetch_add(n, Ordering::Relaxed) + n
        }
    }

    /// Add `n` charged bytes of one handle to the run's count; returns the run's count since the
    /// last sweep.
    #[inline]
    pub(super) fn flush_bytes(&self, n: usize) -> usize {
        if n == 0 {
            self.bytes.load(Ordering::Relaxed)
        } else {
            self.bytes.fetch_add(n, Ordering::Relaxed).saturating_add(n)
        }
    }

    /// Mark slot `i`; returns whether it was unmarked before.
    #[inline]
    pub(super) fn mark(&self, i: usize) -> bool {
        self.marks.set_owned(i)
    }

    pub(super) fn set_err_span(&self, r: GcRef, span: Span) {
        lock(&self.err_spans).entry(r.0).or_insert(span);
    }

    pub(super) fn err_span(&self, r: GcRef) -> Option<Span> {
        lock(&self.err_spans).get(&r.0).copied()
    }

    /// The slot half of a collection: free every unmarked object, clear the marks and zero the run's
    /// counts. Returns the number of survivors, for `record_live`. A freed slot's
    /// error span goes with it. The caller (`Heap::sweep`) gave its free
    /// cache back first and measures the live bytes after. The run's retired `RVec` blocks are
    /// freed too.
    ///
    /// Only the blocks in use are walked (`FreeList`). The slots in another
    /// handle's free cache are empty, so this skips them: it neither counts
    /// them live nor puts them on the free list a second time, and they stay with their handle.
    /// A freed object that owns an `Arc` core or a file goes to `graveyard`, and the caller drops it
    /// after the world restarts, through the GC door (`Vm::drop_graveyard`).
    ///
    /// # Safety
    ///
    /// As for `Slab::block_mut`: no other thread touches a slot while this runs. Every other
    /// handle of the core is stopped at a safepoint or detached (`vm/gc_coord.rs`), or the caller's
    /// handle is the core's only one. A detached thread reads no slot: its door body gets a
    /// `Detached` handle, which reaches no heap object (`vm/gc_door.rs`, M3.0a).
    pub(super) unsafe fn sweep_slots(&self, graveyard: &mut Vec<Obj>) -> usize {
        let mut live = 0usize;
        {
            let mut st = lock(&self.alloc_lock);
            let free = &mut st.free;
            let mut spans = lock(&self.err_spans);
            // In index order, so that the slots go on the stack in index order.
            free.in_use.sort_unstable();
            for &at in &free.in_use {
                let word = self.marks.block_word(at as usize);
                let before = free.stack.len();
                // SAFETY: the caller's contract above: the gc_coord invariant, every other handle
                // stopped or detached for the sweep (`vm/gc_coord.rs`), and a detached one holds only
                // a `Detached` handle, which reaches no slot (`vm/gc_door.rs`).
                for (start, slots) in unsafe { self.slots.block_mut(at as usize) } {
                    count_walked(slots.len());
                    for (idx, slot) in (start..).zip(slots) {
                        if slot.obj.is_none() {
                            continue;
                        }
                        let bit = 1u64 << (idx % BLOCK);
                        match word {
                            Some(w) if w.load(Ordering::Relaxed) & bit != 0 => {
                                w.store(w.load(Ordering::Relaxed) & !bit, Ordering::Relaxed);
                                live += 1;
                            }
                            Some(_) | None => {
                                // Drop a plain object in place: moving every dead `Obj` out to the
                                // stack first cost a store-forwarding stall per slot (M2.8 profile).
                                if slot.obj.as_ref().is_some_and(is_arc_core) {
                                    graveyard.extend(slot.obj.take());
                                } else {
                                    slot.obj = None;
                                }
                                free.stack.push(idx as u32);
                                if !spans.is_empty() {
                                    spans.remove(&(idx as u32));
                                }
                            }
                        }
                    }
                }
                free.blocks[at as usize].free += (free.stack.len() - before) as u8;
            }
            free.unlist_free_blocks();
        }
        // Every other handle handed in its retired blocks when it stopped, detached or dropped;
        // zeroing `bytes` below uncharges them.
        // SAFETY: the caller's contract above: the world is stopped (`vm/gc_coord.rs`).
        unsafe { self.retired.free_all() };
        self.allocs.store(0, Ordering::Relaxed);
        self.bytes.store(0, Ordering::Relaxed);
        live
    }

    /// Move a handle's retired `RVec` blocks to the run's list. Called when the handle's thread
    /// stops, detaches, leaves or sweeps, and when the handle drops. The bytes were charged at
    /// the retire (`vm/rvec.rs`).
    pub(super) fn adopt_retired(&self, from: &RetireList) {
        from.move_into(&self.retired);
    }

    /// The bytes of the blocks on the run's retire list.
    #[inline]
    pub(super) fn retired_bytes(&self) -> usize {
        self.retired.bytes()
    }

    /// Blocks on the run's retire list (tests only).
    #[cfg(test)]
    pub(super) fn retired_len(&self) -> usize {
        self.retired.len()
    }

    /// Retired blocks of `T`s on the run's retire list (tests only).
    #[cfg(test)]
    pub(super) fn retired_count_of<T: super::rvec::Elem>(&self) -> usize {
        self.retired.count_of::<T>()
    }

    /// Record what a sweep kept (`live` objects) and measured (`lb`, its `live_bytes()`, and
    /// `scanned`, that total without text and byte payloads): the next object goal, the last value,
    /// the peak and the cap verdict.
    ///
    /// The object goal lets the garbage grow to twice the live count or to the scanned bytes,
    /// whichever is more objects. The count alone made a big live list one object, so a loop beside a 200k list
    /// scanned all of it once per 256 allocations. Under a cap the scanned bytes count for one
    /// [`cap_step`] at most: an alloc does not charge its slot, so only this goal samples small objects.
    pub(super) fn record_live(&self, live: usize, lb: usize, scanned: usize) {
        let cap = self.mem_cap();
        let scanned = match cap {
            0 => scanned,
            cap => scanned.min(cap_step(cap)),
        };
        let goal = (live * 2)
            .max(scanned / size_of::<Obj>())
            .max(MIN_GC_THRESHOLD);
        self.next_gc.store(goal, Ordering::Relaxed);
        self.sweeps.fetch_add(1, Ordering::Relaxed);
        self.last_live_bytes.store(lb, Ordering::Relaxed);
        self.peak_live_bytes.fetch_max(lb, Ordering::Relaxed);
        // `--max-heap` runaway-alloc guard: off when `mem_cap == 0`, so `over_cap` stays false
        // forever on the common path.
        self.over_cap.store(cap != 0 && lb > cap, Ordering::Relaxed);
    }

    /// Bytes the handles added to the run's count since the last sweep (`flush_bytes`).
    #[inline]
    pub(super) fn charged_bytes(&self) -> usize {
        self.bytes.load(Ordering::Relaxed)
    }

    #[inline]
    pub(super) fn last_live_bytes(&self) -> usize {
        self.last_live_bytes.load(Ordering::Relaxed)
    }

    pub(super) fn peak_live_bytes(&self) -> usize {
        self.peak_live_bytes.load(Ordering::Relaxed)
    }

    #[inline]
    pub(super) fn mem_cap(&self) -> usize {
        self.mem_cap.load(Ordering::Relaxed)
    }

    /// Set the cap and clear the `over_cap` latch.
    pub(super) fn set_mem_cap(&self, cap: usize) {
        self.mem_cap.store(cap, Ordering::Relaxed);
        self.over_cap.store(false, Ordering::Relaxed);
    }

    pub(super) fn sweeps(&self) -> u32 {
        self.sweeps.load(Ordering::Relaxed)
    }

    pub(super) fn over_cap(&self) -> bool {
        self.over_cap.load(Ordering::Relaxed)
    }

    pub(super) fn clear_over_cap(&self) {
        self.over_cap.store(false, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use crate::vm::heap::{Heap, Obj};
    use crate::vm::items::Items;
    use crate::vm::value::GcRef;
    use std::collections::HashSet;

    /// Two handles on one core, on two threads, never get the same slot, and each handle reads back
    /// what both threads wrote.
    #[test]
    fn two_handles_alloc_disjoint_slots_concurrently() {
        const N: i64 = 100_000;
        let first = Heap::new();
        // SAFETY: each handle allocates its own slots and reads only after both threads joined.
        let second = unsafe { first.attach() };
        let run = |mut heap: Heap, tid: i64| {
            std::thread::spawn(move || {
                let refs: Vec<GcRef> = (0..N)
                    .map(|i| heap.alloc(Obj::BigInt(tid * N + i)))
                    .collect();
                (heap, refs)
            })
        };
        let (a, b) = (run(first, 0), run(second, 1));
        let (heap_a, refs_a) = a.join().unwrap();
        let (heap_b, refs_b) = b.join().unwrap();
        let all: HashSet<u32> = refs_a.iter().chain(&refs_b).map(|r| r.0).collect();
        assert_eq!(all.len(), 2 * N as usize, "every GcRef is distinct");
        for heap in [&heap_a, &heap_b] {
            for (tid, refs) in [(0, &refs_a), (1, &refs_b)] {
                for (i, r) in refs.iter().enumerate() {
                    match heap.get(*r) {
                        Obj::BigInt(n) => assert_eq!(*n, tid * N + i as i64),
                        other => panic!("slot {} holds {other:?}", r.0),
                    }
                }
            }
        }
    }

    /// M3.5 — the airlock's state is gone: a `Proto` has no private/deep slot masks (two `u64`),
    /// and a `HeapCore` has no copy bits (a `SlotBits` and its `AtomicBool`) and no copy-log
    /// registry (a `Mutex<Vec<_>>`).
    #[test]
    fn airlock_state_is_gone_from_proto_and_heap_core() {
        assert_eq!(std::mem::size_of::<super::HeapCore>(), 544);
        assert_eq!(std::mem::size_of::<crate::base::op::Proto>(), 136);
    }

    /// A mark left on a freed slot (the collector marks a dangling ref, then `children` panics on
    /// it and a `catch_unwind` resumes the run) must not survive into the object that reuses the
    /// slot: that object would look marked, and the next collection would skip its children.
    #[test]
    fn reused_slot_drops_a_stale_mark() {
        let mut heap = Heap::new();
        let x = heap.alloc(Obj::List(Items::new()));
        heap.sweep();
        assert!(heap.mark(x), "the freed slot takes a stray mark");
        let y = heap.alloc(Obj::List(Items::new()));
        assert_eq!(y, x, "the freed slot is reused");
        assert!(heap.mark(y), "the new object starts unmarked");
    }

    /// Two handles that reuse slots of one mark word at once must both clear their slot's mark: a
    /// load-then-store clear can lose the other thread's clear, and the next collection would then
    /// skip the new object's children. Slots `[64, 128)` share one word; every round marks all of
    /// them, then two threads reuse the even and the odd slots.
    #[test]
    fn concurrent_reuse_clears_every_mark_in_a_shared_word() {
        use std::sync::Barrier;
        const ROUNDS: usize = 20_000;
        let core = super::HeapCore::default();
        let mut cache = Vec::new();
        for i in 0..128 {
            core.alloc_slot(&mut cache, Obj::BigInt(i));
        }
        let start = Barrier::new(3);
        let done = Barrier::new(3);
        let lost = std::thread::scope(|s| {
            for parity in 0..2u32 {
                let (core, start, done) = (&core, &start, &done);
                s.spawn(move || {
                    for _ in 0..ROUNDS {
                        start.wait();
                        for idx in (64 + parity..128).step_by(2) {
                            // SAFETY: the two threads reuse disjoint slots (even and odd), and
                            // the main thread reads only the marks between the barriers.
                            unsafe { core.reuse(idx, Obj::BigInt(idx as i64)) };
                        }
                        done.wait();
                    }
                });
            }
            let mut lost = 0usize;
            for _ in 0..ROUNDS {
                for i in 64..128 {
                    core.marks.set_owned(i);
                }
                start.wait();
                done.wait();
                lost += (64..128).filter(|&i| core.marks.get(i)).count();
            }
            lost
        });
        assert_eq!(lost, 0, "a reuse lost another thread's mark clear");
    }
}
