//! VM: GC roots: the one root walker (`RootView`) and the run's registry of boxed fiber contexts.
//!
//! Every place that roots an execution context (the live `Vm` fields, a generator's parked host,
//! a suspended generator, a parked fiber) builds a [`RootView`] and calls [`RootView::walk`], so a
//! root field is added in one place for all of them.
//!
//! The registry lists the M:N fiber contexts of one run, so the run's collector
//! (`Vm::collect_from`) roots the PARKED fibers too, not only the one live in a `Vm`.
//! `ReadyWorker::into_fiber` builds each fiber context through [`RootRegistry::register`]; it
//! leaves the registry when its [`CtxBox`] drops or [`CtxBox::into_inner`] takes it out.
//!
//! M3.3: a `Shared`/`RwShared` value is NOT listed, by one rule: the collector reaches it through
//! the box object that holds it (`Heap::children` reads the box's slot), as Go reaches a value
//! through its struct, so a dropped box's value dies in the same collection as the box.

use super::fxhash::FxHashMap;
use super::*;
use std::ptr::NonNull;

/// The root-holding fields of one execution context, borrowed. A context that lacks a field
/// leaves it empty (`RootView::default()`).
#[derive(Default)]
pub(super) struct RootView<'a> {
    /// The whole operand stack: every frame's local slots and any in-flight temporaries.
    pub(super) stack: &'a [Value],
    /// Each frame's home module, backing closure and pending `defer` calls.
    pub(super) frames: &'a [CallFrame],
    /// A not-yet-started fiber's task, launched on its first schedule.
    pub(super) start: Option<&'a PendingCall>,
    /// The module namespace objects (the run's, M3.1): every context roots them.
    pub(super) module_objs: Option<&'a super::module_table::ModuleTable>,
    /// The heap-keyed caches, `None` for a context that has none (a generator's).
    pub(super) caches: Option<HeapCaches<'a>>,
    /// `Vm::jit_saved_args`: the operands a `NewStruct` helper holds.
    #[cfg(feature = "jit")]
    pub(super) jit_saved_args: &'a [Value],
}

/// The heap-keyed caches of a context whose `GcRef`s are roots.
pub(super) struct HeapCaches<'a> {
    pub(super) str_intern: &'a FxHashMap<usize, GcRef>,
}

impl RootView<'_> {
    /// THE root walk of one execution context: append every root it holds to `out`.
    pub(super) fn walk(&self, out: &mut Vec<GcRef>) {
        // `child_gcref` roots boxed floats too, not just true `Obj`s.
        out.extend(self.stack.iter().filter_map(|v| v.child_gcref()));
        for f in self.frames {
            out.push(f.home);
            if let Some(c) = f.closure {
                out.push(c);
            }
            for d in &f.deferred {
                out.extend(d.roots());
            }
        }
        if let Some(task) = self.start {
            out.extend(task.roots());
        }
        if let Some(modules) = self.module_objs {
            out.extend(modules.iter());
        }
        #[cfg(feature = "jit")]
        out.extend(self.jit_saved_args.iter().filter_map(|v| v.child_gcref()));
        let Some(c) = &self.caches else {
            return;
        };
        // M19 Phase 3 — interned `ConstStr` handles are roots: they're cached for reuse across pushes
        // of the same op, so they must never be swept out from under a later push. Heap-keyed, so this
        // roots the cache for the heap this context indexes.
        out.extend(c.str_intern.values().copied());
    }
}

impl Vm {
    /// The live per-execution fields as one [`RootView`].
    pub(super) fn root_view(&self) -> RootView<'_> {
        RootView {
            stack: &self.stack,
            frames: &self.frames,
            start: None,
            module_objs: Some(&self.module_objs),
            caches: Some(HeapCaches {
                str_intern: &self.str_intern,
            }),
            #[cfg(feature = "jit")]
            jit_saved_args: &self.jit_saved_args,
        }
    }
}

impl GenCtx {
    /// A suspended generator holds its frame and its slots only.
    pub(super) fn root_view(&self) -> RootView<'_> {
        RootView {
            stack: &self.stack,
            frames: self.frame.as_slice(),
            ..RootView::default()
        }
    }
}

impl FiberCtx {
    /// A fiber context as one [`RootView`]: the fields `Vm::swap_ctx` moves, plus `start`.
    pub(super) fn root_view(&self) -> RootView<'_> {
        RootView {
            stack: &self.stack,
            frames: &self.frames,
            start: self.start.as_ref(),
            module_objs: Some(&self.module_objs),
            caches: Some(HeapCaches {
                str_intern: &self.str_intern,
            }),
            // A compiled frame never parks, so a parked fiber holds no saved call arguments.
            #[cfg(feature = "jit")]
            jit_saved_args: &[],
        }
    }

    /// The GC roots this parked fiber context holds (tests read them).
    #[cfg(test)]
    pub(super) fn roots(&self) -> Vec<GcRef> {
        let mut out = Vec::new();
        self.root_view().walk(&mut out);
        out
    }
}

/// The run's stable callback identities: a process-unique callback token -> the rooted closure or
/// function `Value`'s `GcRef`. The cffi trampoline cache keys on the token (never a bare `GcRef`
/// slot, which the collector could reuse after a sweep) and the root keeps each closure and its
/// captures alive for the run/cache lifetime. Shared (not copied) with every worker `Vm` by
/// [`Vm::spawn_worker`]; walked by [`Vm::gc_roots`].
#[derive(Default)]
pub(super) struct CallbackRoots {
    by_token: FxHashMap<u64, GcRef>,
    token_of: FxHashMap<GcRef, u64>,
}

impl CallbackRoots {
    /// The stable token for callback closure `g`, allocating one on first sight.
    pub(super) fn intern(&mut self, g: GcRef) -> u64 {
        if let Some(&token) = self.token_of.get(&g) {
            return token;
        }
        let token = crate::native::cffi::next_callback_id();
        self.by_token.insert(token, g);
        self.token_of.insert(g, token);
        token
    }

    /// Every rooted callback closure (GC roots).
    pub(super) fn roots(&self) -> impl Iterator<Item = GcRef> + '_ {
        self.by_token.values().copied()
    }
}

/// The run's explicit `ffi.pin` table: a process-unique pin id -> the rooted callback closure `GcRef`.
/// Shared (not copied) with every worker `Vm` by [`Vm::spawn_worker`], just like [`CallbackRoots`],
/// and walked by [`Vm::gc_roots`]. `pin` keeps the closure and its captures alive while C may hold
/// the trampoline pointer; `unpin` removes the root (the trampoline is poisoned and leaked by the
/// cffi registry, never freed — C may still hold the code pointer). Keyed by `GcRef` only while the
/// pin is live: a `GcRef` slot can be reused after a sweep, and the pin's root prevents that slot
/// from being swept in the meantime.
#[derive(Default)]
pub(super) struct PinnedCallbacks {
    by_pin: FxHashMap<u64, GcRef>,
    pin_of: FxHashMap<GcRef, u64>,
}

impl PinnedCallbacks {
    /// Pin callback closure `g`, allocating a process-unique pin id. A second pin of the same
    /// callback is a recoverable error (`ffi.pin` is not reference-counted).
    pub(super) fn pin(&mut self, g: GcRef) -> Result<u64, String> {
        if self.pin_of.contains_key(&g) {
            return Err(
                "ffi.pin: this callback is already pinned; unpin it before pinning it again".into(),
            );
        }
        let pin = crate::native::cffi::next_callback_id();
        self.by_pin.insert(pin, g);
        self.pin_of.insert(g, pin);
        Ok(pin)
    }

    /// Unpin callback closure `g`, returning the pin id whose trampolines must be poisoned. An
    /// unpinned/unknown callback is a recoverable error.
    pub(super) fn unpin(&mut self, g: GcRef) -> Result<u64, String> {
        let Some(pin) = self.pin_of.remove(&g) else {
            return Err("ffi.unpin: this callback is not pinned".into());
        };
        self.by_pin.remove(&pin);
        Ok(pin)
    }

    /// The live pin id for callback closure `g`, if any (`Host::pinned_callback_id`).
    pub(super) fn pin_of(&self, g: GcRef) -> Option<u64> {
        self.pin_of.get(&g).copied()
    }

    /// The rooted closure for pin id `pin`, if the pin is still live.
    pub(super) fn closure(&self, pin: u64) -> Option<GcRef> {
        self.by_pin.get(&pin).copied()
    }

    /// Every rooted pinned callback closure (GC roots).
    pub(super) fn roots(&self) -> impl Iterator<Item = GcRef> + '_ {
        self.by_pin.values().copied()
    }
}

/// A registered context's address. Only [`RootRegistry::roots`] reads through it.
struct CtxPtr(NonNull<FiberCtx>);

// SAFETY: sending the address to another thread is sound because the only read through it,
// `RootRegistry::roots`, holds the exclusivity argument written there.
unsafe impl Send for CtxPtr {}

// A walk and an unattached thread (the deadlock reporter, the netpoller's atomic store) may each
// hold `&FiberCtx` at once, so shared access must be sound too.
const _: fn() = || {
    fn s<T: Send + Sync>() {}
    s::<FiberCtx>();
};

#[derive(Default)]
struct Slots {
    ctxs: Vec<Option<CtxPtr>>,
    free: Vec<usize>,
    /// The cleanups of the running tests, first registered first, each with its test. One list, so
    /// what registered last runs first when a test ends with a nested one cut.
    cleanups: Vec<(Arc<super::test_run::TestRec>, GcRef)>,
}

/// The run's registry of fiber contexts. Shared (not copied) with every worker `Vm` by
/// [`Vm::spawn_worker`], and per-run for the same reason [`Vm::exec_registry`] is.
#[derive(Clone, Default)]
pub(super) struct RootRegistry(Arc<Mutex<Slots>>);

impl RootRegistry {
    /// Box `ctx` and list it here until the returned [`CtxBox`] drops.
    pub(super) fn register(&self, ctx: FiberCtx) -> CtxBox {
        let ptr = NonNull::from(Box::leak(Box::new(ctx)));
        let mut s = super::heap_core::lock(&self.0);
        let slot = match s.free.pop() {
            Some(i) => {
                s.ctxs[i] = Some(CtxPtr(ptr));
                i
            }
            None => {
                s.ctxs.push(Some(CtxPtr(ptr)));
                s.ctxs.len() - 1
            }
        };
        drop(s);
        CtxBox {
            ptr,
            reg: Some((self.clone(), slot)),
        }
    }

    /// Every root of every registered context.
    ///
    /// Contract: no `&mut FiberCtx` to a registered context exists during the walk. It holds
    /// because:
    /// 1. `CtxBox` owns its context through a raw pointer, so a `&mut Fiber` is no `&mut FiberCtx`.
    ///    One exists only for the length of a `CtxBox::deref_mut` borrow.
    /// 2. Only a fiber's runner thread (attached to the GC) calls `deref_mut` on a registered
    ///    context: `run_one_fiber`'s `swap_task` and `start` take. A thread that is not attached
    ///    writes no registered context: the netpoller sets `poll_timed_out` (an atomic) through
    ///    `&`, and `record_deadlocked` takes the context out with [`CtxBox::into_inner`] first.
    /// 3. The run's collector (`Vm::collect_from`) calls this only inside a stop of the world
    ///    (`GcCoord`, `vm/gc_coord.rs`), where every attached thread is parked at a safepoint,
    ///    between two such borrows, or from a `Vm` whose heap handle is its core's only one (no
    ///    other thread runs the run's code).
    ///
    /// A new mutable use of a parked context from a thread that is not attached breaks point 2.
    pub(super) fn roots(&self) -> Vec<GcRef> {
        let s = super::heap_core::lock(&self.0);
        let mut out = Vec::new();
        for p in s.ctxs.iter().flatten() {
            // SAFETY: a registered pointer came from `Box::leak` in `register` and stays valid until
            // `CtxBox::leave` removes it under this same lock (before the box is freed or taken), so
            // it is live here. The contract above rules out a concurrent `&mut`.
            unsafe { p.0.as_ref() }.root_view().walk(&mut out);
        }
        out.extend(s.cleanups.iter().map(|(_, f)| *f));
        out
    }

    /// Register cleanup `f` of `test`, rooted here until it runs. `false`: the test's last cleanup
    /// ran already.
    pub(super) fn push_cleanup(&self, test: &Arc<super::test_run::TestRec>, f: GcRef) -> bool {
        let mut s = super::heap_core::lock(&self.0);
        if test.closed.load(Ordering::Relaxed) {
            return false;
        }
        s.cleanups.push((Arc::clone(test), f));
        true
    }

    /// Take the next cleanup `test` runs: the last registered one of it or of a test nested in it.
    /// `None` closes the test, in the same hold of the lock, so no cleanup registers and never runs.
    pub(super) fn pop_cleanup(&self, test: &Arc<super::test_run::TestRec>) -> Option<GcRef> {
        let mut s = super::heap_core::lock(&self.0);
        match s.cleanups.iter().rposition(|(t, _)| t.within(test)) {
            Some(i) => Some(s.cleanups.remove(i).1),
            None => {
                test.closed.store(true, Ordering::Relaxed);
                None
            }
        }
    }

    /// Does a cleanup of any test wait to run?
    pub(super) fn owes_cleanup(&self) -> bool {
        !super::heap_core::lock(&self.0).cleanups.is_empty()
    }

    /// How many slots the registry holds, listed or free.
    #[cfg(test)]
    fn slot_count(&self) -> usize {
        super::heap_core::lock(&self.0).ctxs.len()
    }
}

/// An owned, boxed `FiberCtx` that never moves, listed in a [`RootRegistry`] while it lives. It
/// holds the box as a raw pointer rather than a `Box`: moving a `Box` asserts unique access and
/// would invalidate the registry's alias, while a raw pointer keeps both valid.
pub(super) struct CtxBox {
    ptr: NonNull<FiberCtx>,
    /// The registry and slot this context is listed at; `None` for an unlisted test fixture.
    reg: Option<(RootRegistry, usize)>,
}

// SAFETY: `CtxBox` owns its `FiberCtx` exactly as a `Box<FiberCtx>` does, and `FiberCtx: Send`
// (asserted above). The registry's alias is covered by `RootRegistry::roots`.
unsafe impl Send for CtxBox {}

impl CtxBox {
    /// A boxed context listed in no registry.
    #[cfg(test)]
    pub(super) fn unlisted(ctx: FiberCtx) -> Self {
        CtxBox {
            ptr: NonNull::from(Box::leak(Box::new(ctx))),
            reg: None,
        }
    }

    /// Leave the registry, if listed. Runs BEFORE the box is freed or taken, so a walk never reads
    /// a context it no longer owns.
    fn leave(&mut self) {
        if let Some((reg, slot)) = self.reg.take() {
            let mut s = super::heap_core::lock(&reg.0);
            s.ctxs[slot] = None;
            s.free.push(slot);
        }
    }

    /// Take the context out of its box. It leaves the registry first, so any thread may then
    /// change it.
    pub(super) fn into_inner(mut self) -> FiberCtx {
        self.leave();
        let ptr = self.ptr;
        // `reg` is `None` now, so forgetting `self` leaks nothing; the box is freed below.
        std::mem::forget(self);
        // SAFETY: `ptr` came from `Box::leak`, is no longer listed, and `forget` above skips the
        // `drop` that would free it a second time.
        *unsafe { Box::from_raw(ptr.as_ptr()) }
    }
}

#[cfg(test)]
impl Default for CtxBox {
    fn default() -> Self {
        CtxBox::unlisted(FiberCtx::default())
    }
}

impl std::ops::Deref for CtxBox {
    type Target = FiberCtx;
    fn deref(&self) -> &FiberCtx {
        // SAFETY: `ptr` came from `Box::leak` and is freed only in `drop`; `&self` gives shared
        // access, and the registry reads only under its contract.
        unsafe { self.ptr.as_ref() }
    }
}

impl std::ops::DerefMut for CtxBox {
    fn deref_mut(&mut self) -> &mut FiberCtx {
        // SAFETY: as in `deref`; `&mut self` is the one owner's exclusive access.
        unsafe { self.ptr.as_mut() }
    }
}

impl Drop for CtxBox {
    fn drop(&mut self) {
        self.leave();
        // SAFETY: `ptr` came from `Box::leak`, is no longer listed, and is freed exactly once here.
        drop(unsafe { Box::from_raw(self.ptr.as_ptr()) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sorted(roots: Vec<GcRef>) -> Vec<u32> {
        let mut v: Vec<u32> = roots.into_iter().map(|h| h.0).collect();
        v.sort_unstable();
        v
    }

    /// Three registered contexts with distinct roots: the walker sees all three sets; drop one and
    /// it sees the other two; drop the rest and it sees nothing.
    #[test]
    fn registry_lists_live_ctxs_and_forgets_dropped() {
        let reg = RootRegistry::default();
        let ctx = |n: u32| FiberCtx {
            module_objs: Arc::new(super::super::module_table::ModuleTable::of(&[
                GcRef(n),
                GcRef(n + 1),
            ])),
            ..FiberCtx::default()
        };
        let a = reg.register(ctx(10));
        let b = reg.register(ctx(20));
        let c = reg.register(ctx(30));
        assert_eq!(sorted(reg.roots()), [10, 11, 20, 21, 30, 31]);
        drop(b);
        assert_eq!(sorted(reg.roots()), [10, 11, 30, 31]);
        // The slot `b` freed is reused (the slot count stays 3), and it lists only the new context.
        let d = reg.register(ctx(40));
        assert_eq!(
            reg.slot_count(),
            3,
            "a register after a drop reuses the freed slot"
        );
        assert_eq!(sorted(reg.roots()), [10, 11, 30, 31, 40, 41]);
        drop((a, c, d));
        assert!(reg.roots().is_empty());
    }

    #[test]
    fn pinned_callbacks_root_until_unpin_and_reject_double_or_unknown() {
        let mut pins = PinnedCallbacks::default();
        let pin = pins.pin(GcRef(31)).expect("first pin");
        assert_eq!(pins.pin_of(GcRef(31)), Some(pin));
        assert_eq!(pins.closure(pin), Some(GcRef(31)));
        assert_eq!(sorted(pins.roots().collect()), [31]);
        let err = pins.pin(GcRef(31)).expect_err("double pin is recoverable");
        assert!(err.contains("already pinned"), "{err}");
        let err = pins
            .unpin(GcRef(77))
            .expect_err("unknown unpin is recoverable");
        assert!(err.contains("not pinned"), "{err}");
        assert_eq!(pins.unpin(GcRef(31)), Ok(pin));
        assert!(pins.roots().next().is_none(), "unpin removes the root");
        assert_eq!(pins.closure(pin), None);
        assert_eq!(pins.pin_of(GcRef(31)), None);
        let err = pins
            .unpin(GcRef(31))
            .expect_err("second unpin is recoverable");
        assert!(err.contains("not pinned"), "{err}");
    }

    #[test]
    fn callback_roots_intern_one_stable_token_per_closure() {
        let mut roots = CallbackRoots::default();
        let a = roots.intern(GcRef(11));
        let b = roots.intern(GcRef(22));
        assert_ne!(a, b, "distinct closures get distinct identities");
        assert_eq!(
            roots.intern(GcRef(11)),
            a,
            "the same closure keeps its token"
        );
        assert_eq!(roots.intern(GcRef(22)), b);
        let listed = sorted(roots.roots().collect());
        assert_eq!(listed, [11, 22]);
    }

    /// A context taken out of its box leaves the registry first, so a thread that is not attached to
    /// the GC can then change it while a walk runs.
    #[test]
    fn into_inner_leaves_the_registry() {
        let reg = RootRegistry::default();
        let b = reg.register(FiberCtx {
            module_objs: Arc::new(super::super::module_table::ModuleTable::of(&[GcRef(7)])),
            ..FiberCtx::default()
        });
        let ctx = b.into_inner();
        assert!(
            reg.roots().is_empty(),
            "the taken context is no longer listed"
        );
        assert_eq!(ctx.module_objs.iter().collect::<Vec<_>>(), vec![GcRef(7)]);
    }
}
