//! VM: Shared, RwShared, Atomic methods, `finish_run`.
//! Split out of `src/vm/netio.rs`. `super::*` is the parent module.

use super::*;
use crate::ast::BinaryOp;
use crate::base::builtin_method::{
    AtomicIntMethod, AtomicMethod, RwSharedMethod, RwSharedPrim, SharedMethod,
};

/// A `RwShared[T]` method: one its decl declares, or a `_` container primitive
/// (`std.concurrency.collection` calls them), as the method table names it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RwCall {
    Method(RwSharedMethod),
    Prim(RwSharedPrim),
}

impl RwCall {
    fn name(self) -> &'static str {
        match self {
            RwCall::Method(m) => m.name(),
            RwCall::Prim(p) => p.name(),
        }
    }
}

/// A box method that runs a closure on the box's value under its guard: the `RetAction::Box`
/// frame's job when the closure returns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum BoxCall {
    /// `Shared.update(f)`: the result becomes the value.
    Update,
    /// `Shared.read(f)`: the result is returned.
    Read,
    /// `RwShared.read(f)`, under the read guard: the result is returned.
    RwRead,
    /// `RwShared.write(f)`: the result becomes the value.
    RwWrite,
}

impl BoxCall {
    fn mode(self) -> GuardMode {
        match self {
            BoxCall::RwRead => GuardMode::Read,
            BoxCall::Update | BoxCall::Read | BoxCall::RwWrite => GuardMode::Write,
        }
    }
}

/// The slots a box-closure frame keeps below it on the caller's operand stack: `[box, f]`. The
/// stack roots them across the guard's wait and the call.
const BOX_SLOTS: usize = 2;

impl Vm {
    /// `Shared[T]` methods: `get`, `set`, `update(f)`, `read(f)`. M3.3: the box holds ONE value by
    /// handle; every method takes the box's guard (its lock, [`Vm::take_update_guard`]) and works
    /// on the live value in this task. The receiver and the arguments are popped by the dispatcher,
    /// so they are rooted on the operand stack ([`Vm::with_method_rooted`]) across the guard's wait
    /// and the closure call. `update` / `read` run `f` as a frame ([`Vm::box_frame`]) and return
    /// `None`, the frame's return pushes the result.
    pub(super) fn shared_method(
        &mut self,
        h: GcRef,
        which: SharedMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Option<Value>, RuntimeError> {
        let method = which.name();
        let call = match which {
            SharedMethod::Update => BoxCall::Update,
            SharedMethod::Read => BoxCall::Read,
            SharedMethod::Get | SharedMethod::Set => {
                let r = self
                    .with_method_rooted(h, args, |vm| {
                        vm.shared_method_rooted(h, which == SharedMethod::Set, args, span)
                    })
                    .map(Some);
                return self.rewind_if_parked(h, args, r);
            }
        };
        self.arity_err(method, args, 1, span)?;
        let r = self.box_frame(h, call, args[0], span);
        self.rewind_if_parked(h, args, r)
    }

    /// A box method `h.m(args)` whose guard wait parked the fiber (`guard_suspend`, set with the
    /// sentinel `Err` of [`Vm::take_update_guard`]): put the receiver and the arguments back and
    /// rewind, so the `CallMethod` re-runs on resume (as a parked `recv` does,
    /// [`Vm::park_recv`]). `Ok(None)`: no result push.
    fn rewind_if_parked(
        &mut self,
        h: GcRef,
        args: &[Value],
        r: Result<Option<Value>, RuntimeError>,
    ) -> Result<Option<Value>, RuntimeError> {
        if r.is_err() && self.guard_suspend.is_some() {
            self.push(Value::obj(h));
            for &a in args {
                self.push(a);
            }
            self.rewind_op();
            return Ok(None);
        }
        r
    }

    /// The box `h`'s lock, for `call`.
    fn box_lock(&self, call: BoxCall, h: GcRef) -> Arc<core::BoxLock> {
        match call {
            BoxCall::Update | BoxCall::Read => Arc::clone(&self.shared_core(h).lock),
            BoxCall::RwRead | BoxCall::RwWrite => Arc::clone(&self.rwshared_core(h).lock),
        }
    }

    /// The live value of the box `h`.
    fn box_get(&self, call: BoxCall, h: GcRef) -> Value {
        match call {
            BoxCall::Update | BoxCall::Read => self.shared_core(h).v.get(),
            BoxCall::RwRead | BoxCall::RwWrite => self.rwshared_core(h).v.get(),
        }
    }

    /// Run box method `call`'s closure `f` on `h`'s value as a frame (`RetAction::Box`): take the
    /// guard as this task and keep it in the task's state (`Vm::held_guards`), so a wait in `f`
    /// parks the task holding it. The frame's return ([`Vm::box_done`]) or its unwind
    /// ([`Vm::drop_ret`]) releases it. A native that can wait runs as a step frame
    /// ([`Vm::push_callback_frame`]); a callee with no frame runs nested, under the same hold.
    fn box_frame(
        &mut self,
        h: GcRef,
        call: BoxCall,
        f: Value,
        span: Span,
    ) -> Result<Option<Value>, RuntimeError> {
        let base = self.stack.len();
        self.push(Value::obj(h));
        self.push(f);
        let lock = self.box_lock(call, h);
        let guard = match self.box_guard(&lock, call.mode(), span) {
            Ok(g) => g,
            Err(e) => {
                self.stack.truncate(base);
                return Err(e);
            }
        };
        self.held_guards.push(guard);
        let cur = self.box_get(call, h);
        let r = match self.push_callback_frame(f, &[cur], RetAction::Box(call), span) {
            Ok(true) => return Ok(None),
            Ok(false) => self.box_closure(f, cur, span),
            Err(e) => Err(e),
        };
        self.box_done(call, r).map(Some)
    }

    /// A box closure finished with `r`: store it (`update` / `write`) under the guard, drop the
    /// slots, release the guard. The method's result: `nil` for a store, else `r`. A fault leaves
    /// the value as `f` left it.
    pub(super) fn box_done(
        &mut self,
        call: BoxCall,
        r: Result<Value, RuntimeError>,
    ) -> Result<Value, RuntimeError> {
        let base = self.stack.len() - BOX_SLOTS;
        let h = self.stack[base].as_obj().expect("a box slot holds the box");
        let out = r.map(|r| match call {
            BoxCall::Update => {
                self.shared_core(h).v.set(r);
                Value::nil()
            }
            BoxCall::RwWrite => {
                self.rwshared_core(h).v.set(r);
                Value::nil()
            }
            BoxCall::Read | BoxCall::RwRead => r,
        });
        self.stack.truncate(base);
        self.box_release();
        out
    }

    /// THE cut of this task's held guards: each releases `CUT` (a task the deadlock verdict
    /// drops at a per-test verdict in `chezzi test`).
    pub(super) fn cut_held_guards(&mut self) {
        if self.held_guards.is_empty() {
            return;
        }
        super::core::cut_all(&mut self.held_guards);
    }

    /// Release the innermost guard a box-closure frame holds (LIFO: box frames nest). The guard
    /// releases as cut when [`Vm::cut_held_guards`] marked it.
    pub(super) fn box_release(&mut self) {
        drop(self.held_guards.pop().expect("a box frame holds a guard"));
    }

    /// Run a box method `f` with its popped receiver `h` and `args` rooted on the operand stack.
    /// M1.8 — the receiver is a box's root: the box value is reachable through its handles only
    /// (`Heap::children`), so a method that waits for the guard detached (`Vm::gc_blocking`) keeps
    /// its handle in this `Vm`'s published roots.
    fn with_method_rooted<T>(
        &mut self,
        h: GcRef,
        args: &[Value],
        f: impl FnOnce(&mut Vm) -> Result<T, RuntimeError>,
    ) -> Result<T, RuntimeError> {
        let mut roots = Vec::with_capacity(args.len() + 1);
        roots.push(Value::obj(h));
        roots.extend_from_slice(args);
        self.with_roots(&roots, f)
    }

    /// Take the guard `lock` in `mode`, as this task.
    fn box_guard(
        &mut self,
        lock: &Arc<core::BoxLock>,
        mode: GuardMode,
        span: Span,
    ) -> Result<core::UpdateGuard, RuntimeError> {
        let what = match mode {
            GuardMode::Write => "a Shared/RwShared write guard",
            GuardMode::Read => "a RwShared read guard",
        };
        self.take_update_guard(GuardKey { lock, mode }, what, span)
    }

    /// Run the callee `f` of a box method that has no frame ([`Vm::push_callback_frame`]'s `false`)
    /// on the live value `cur`, in this task, under the guard the caller holds. A blocking op inside
    /// `f` demotes the worker (`Vm::reentered`), so the guard stays with this task until `f` returns.
    fn box_closure(&mut self, f: Value, cur: Value, span: Span) -> Result<Value, RuntimeError> {
        self.reentered(|vm| vm.invoke_value(f, vec![cur], span))
    }

    /// `get` (`set == false`) or `set`. Each takes the guard first (the process-global wait-for
    /// graph), so a same-box re-entry from the box's own closure faults (the length-1 cycle), and a
    /// cross-box wait cycle faults.
    fn shared_method_rooted(
        &mut self,
        h: GcRef,
        set: bool,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let core = self.shared_core(h);
        if set {
            self.arity_err("set", args, 1, span)?;
            let _guard = self.box_guard(&core.lock, GuardMode::Write, span)?;
            core.v.set(args[0]);
            return Ok(Value::nil());
        }
        self.arity_err("get", args, 0, span)?;
        let _guard = self.box_guard(&core.lock, GuardMode::Write, span)?;
        Ok(core.v.get())
    }

    /// `RwShared[T]` methods. M3.3: one value by handle, behind a two-mode guard.
    ///
    /// - `write(f)` / `set` and the single-entry writers (`_set_key`, `_remove_key`,
    ///   `_get_or_insert`, `_add`, `_remove`, `_push`) take the WRITE guard and work on the live
    ///   value ([`Vm::rwshared_mutate`]): a writer is the plain `Map` / `Set` / `List` operation.
    /// - `get`, `read(f)` and the read views (`_len`, `_at`, `_slice`, `_contains`, `_has`,
    ///   `_get_key`) take the READ guard ([`Vm::rwshared_read`]) and return values by handle.
    ///   `read`'s closure, and a key's `eq`, run under it: a `write` nested inside them faults
    ///   (`already holds the read guard`).
    ///
    /// The receiver and the arguments are popped by the dispatcher, so they are rooted here across
    /// every user call (`hash`, `eq`, the closure). `read(f)` / `write(f)` run `f` as a frame, as
    /// [`Vm::shared_method`] does.
    pub(super) fn rwshared_method(
        &mut self,
        h: GcRef,
        call: RwCall,
        args: &[Value],
        span: Span,
    ) -> Result<Option<Value>, RuntimeError> {
        if let RwCall::Method(which @ (RwSharedMethod::Read | RwSharedMethod::Write)) = call {
            self.arity_err(call.name(), args, 1, span)?;
            let call = if which == RwSharedMethod::Read {
                BoxCall::RwRead
            } else {
                BoxCall::RwWrite
            };
            let r = self.box_frame(h, call, args[0], span);
            return self.rewind_if_parked(h, args, r);
        }
        let r = self
            .with_method_rooted(h, args, |vm| vm.rwshared_method_rooted(h, call, args, span))
            .map(Some);
        self.rewind_if_parked(h, args, r)
    }

    /// The `Option` value a RwShared map primitive returns (`_set_key` the value it replaced,
    /// `_remove_key` the value it removed, `_at` / `_get_key` the value found).
    fn option_of(&mut self, v: Option<Value>) -> Value {
        match v {
            Some(v) => self.alloc_enum("Option", "Some", &[v]),
            None => self.alloc_enum("Option", "None", &[]),
        }
    }

    /// The ONE reader of a `RwShared` value: run `pick` on the live value under the read guard.
    fn rwshared_read<R>(
        &mut self,
        core: &Arc<RwSharedCore>,
        span: Span,
        pick: impl FnOnce(&mut Vm, Value) -> Result<R, RuntimeError>,
    ) -> Result<R, RuntimeError> {
        let _guard = self.box_guard(&core.lock, GuardMode::Read, span)?;
        let cur = core.v.get();
        pick(self, cur)
    }

    /// The ONE single-entry writer of a `RwShared` container: run `op` on the live value under the
    /// write guard. `op` is the plain `Map` / `Set` / `List` operation.
    fn rwshared_mutate<R>(
        &mut self,
        core: &Arc<RwSharedCore>,
        span: Span,
        op: impl FnOnce(&mut Vm, Value) -> Result<R, RuntimeError>,
    ) -> Result<R, RuntimeError> {
        let _guard = self.box_guard(&core.lock, GuardMode::Write, span)?;
        let cur = core.v.get();
        op(self, cur)
    }

    /// `"list"` / `"map"` / `"set"` for a container value, else `""`.
    fn elem_kind(&self, v: Value) -> &'static str {
        match v.as_obj().map(|h| self.heap.get(h)) {
            Some(Obj::List(_)) => "list",
            Some(Obj::Map(_)) => "map",
            Some(Obj::Set(_)) => "set",
            _ => "",
        }
    }

    fn rwshared_method_rooted(
        &mut self,
        h: GcRef,
        call: RwCall,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let method = call.name();
        let core = self.rwshared_core(h);
        let want_elem = |vm: &Vm, st: Value, want: &'static str| {
            if vm.elem_kind(st) == want {
                Ok(st.as_obj().expect("a container is a heap object"))
            } else {
                Err(vm.err(format!("RwShared.{method} requires a {want} element"), span))
            }
        };
        let prim = match call {
            RwCall::Prim(prim) => prim,
            RwCall::Method(which) => {
                return match which {
                    RwSharedMethod::Get => {
                        self.arity_err("get", args, 0, span)?;
                        self.rwshared_read(&core, span, |_, cur| Ok(cur))
                    }
                    RwSharedMethod::Read | RwSharedMethod::Write => {
                        unreachable!("`rwshared_method` runs `{method}` as a frame")
                    }
                    RwSharedMethod::Set => {
                        self.arity_err("set", args, 1, span)?;
                        self.rwshared_mutate(&core, span, |_, _| {
                            core.v.set(args[0]);
                            Ok(Value::nil())
                        })
                    }
                };
            }
        };
        match prim {
            RwSharedPrim::SetKey => {
                self.arity_err(method, args, 2, span)?;
                let qh = self.hash_value(args[0], span)?;
                let replaced = self.rwshared_mutate(&core, span, |vm, st| {
                    let mh = want_elem(vm, st, "map")?;
                    vm.map_upsert_in_heap(mh, qh, args[0], args[1], span)
                })?;
                Ok(self.option_of(replaced))
            }
            RwSharedPrim::RemoveKey => {
                self.arity_err(method, args, 1, span)?;
                let qh = self.hash_value(args[0], span)?;
                let removed = self.rwshared_mutate(&core, span, |vm, st| {
                    let mh = want_elem(vm, st, "map")?;
                    let Some(i) = vm.map_probe(mh, qh, args[0], span)? else {
                        return Ok(None);
                    };
                    let heap = vm.heap.write(mh);
                    let Obj::Map(m) = heap.get(mh) else {
                        unreachable!()
                    };
                    Ok(m.remove_at(heap, i).map(|e| e.2))
                })?;
                Ok(self.option_of(removed))
            }
            // Compound-atomic: the probe and the insert run under ONE write guard.
            RwSharedPrim::GetOrInsert => {
                self.arity_err(method, args, 2, span)?;
                let qh = self.hash_value(args[0], span)?;
                self.rwshared_mutate(&core, span, |vm, st| {
                    let mh = want_elem(vm, st, "map")?;
                    if let Some(v) = vm.map_lookup(mh, qh, args[0], span)? {
                        return Ok(v);
                    }
                    let k = vm.snapshot_key(args[0]);
                    let heap = vm.heap.write(mh);
                    let Obj::Map(m) = heap.get(mh) else {
                        unreachable!()
                    };
                    m.push(heap, qh, k, args[1]);
                    Ok(args[1])
                })
            }
            RwSharedPrim::Add | RwSharedPrim::Remove => {
                self.arity_err(method, args, 1, span)?;
                let qh = self.hash_value(args[0], span)?;
                let add = prim == RwSharedPrim::Add;
                let changed = self.rwshared_mutate(&core, span, |vm, st| {
                    let sh = want_elem(vm, st, "set")?;
                    let pos = vm.set_probe(sh, qh, args[0], span)?;
                    let e = vm.snapshot_key(args[0]);
                    let heap = vm.heap.write(sh);
                    let Obj::Set(s) = heap.get(sh) else {
                        unreachable!()
                    };
                    Ok(match pos {
                        None if add => {
                            s.push(heap, qh, e);
                            true
                        }
                        Some(i) if !add => s.remove_at(heap, i).is_some(),
                        _ => false,
                    })
                })?;
                Ok(Value::bool(changed))
            }
            RwSharedPrim::Push => {
                self.arity_err(method, args, 1, span)?;
                self.rwshared_mutate(&core, span, |vm, st| {
                    let lh = want_elem(vm, st, "list")?;
                    let heap = vm.heap.write(lh);
                    let Obj::List(items) = heap.get(lh) else {
                        unreachable!()
                    };
                    items.push(heap, args[0]);
                    Ok(())
                })?;
                Ok(Value::nil())
            }
            RwSharedPrim::Len => {
                self.arity_err(method, args, 0, span)?;
                let n = self.rwshared_read(&core, span, |vm, st| {
                    match st.as_obj().map(|h| vm.heap.get(h)) {
                        Some(Obj::List(items)) => Ok(items.len()),
                        Some(Obj::Map(m)) => Ok(m.entries.len()),
                        Some(Obj::Set(s)) => Ok(s.entries.len()),
                        _ => Err(vm.err("RwShared._len requires a container element".into(), span)),
                    }
                })?;
                Ok(self.make_int(n as i64))
            }
            // `at(i) -> Option[E]` — out of range is `None`, not a fault (the safe accessor, like
            // `get_key`). A negative index counts from the end (`norm_index`).
            RwSharedPrim::At => {
                self.arity_err(method, args, 1, span)?;
                let i = self.int_of(args[0]);
                let got = self.rwshared_read(&core, span, |vm, st| {
                    match st.as_obj().map(|h| vm.heap.get(h)) {
                        Some(Obj::List(items)) => {
                            Ok(crate::slice::norm_index(i, items.len()).map(|u| items.get(u)))
                        }
                        _ => Err(vm.err("RwShared._at requires a list element".into(), span)),
                    }
                })?;
                Ok(self.option_of(got))
            }
            // `slice(r)` returns a new list of the selected elements, by handle. The `Range` is
            // resolved against the length under the guard, with the same `range_indices` every
            // other slice site calls.
            RwSharedPrim::Slice => {
                self.arity_err(method, args, 1, span)?;
                let Some(parts) = self.as_range(args[0]) else {
                    return Err(self.err("RwShared._slice requires a Range".into(), span));
                };
                self.rwshared_read(&core, span, |vm, st| {
                    let picked: Vec<Value> = match st.as_obj().map(|h| vm.heap.get(h)) {
                        Some(Obj::List(items)) => {
                            let idxs = crate::slice::range_indices(&parts, items.len())
                                .map_err(|e| vm.err(e.to_string(), span))?;
                            idxs.into_iter().map(|i| items.get(i)).collect()
                        }
                        _ => {
                            return Err(
                                vm.err("RwShared._slice requires a list element".into(), span)
                            );
                        }
                    };
                    Ok(Value::obj(vm.heap.alloc(Obj::List(picked.into()))))
                })
            }
            // The probes: the hash runs first, then the one heap probe under the read guard (a
            // user `eq` runs there, as under Go's `RLock`).
            RwSharedPrim::Contains => {
                self.arity_err(method, args, 1, span)?;
                let qh = self.hash_value(args[0], span)?;
                let hit = self.rwshared_read(&core, span, |vm, st| {
                    let sh = want_elem(vm, st, "set")?;
                    vm.set_probe(sh, qh, args[0], span)
                })?;
                Ok(Value::bool(hit.is_some()))
            }
            RwSharedPrim::Has => {
                self.arity_err(method, args, 1, span)?;
                let qh = self.hash_value(args[0], span)?;
                let hit = self.rwshared_read(&core, span, |vm, st| {
                    let mh = want_elem(vm, st, "map")?;
                    vm.map_probe(mh, qh, args[0], span)
                })?;
                Ok(Value::bool(hit.is_some()))
            }
            RwSharedPrim::GetKey => {
                self.arity_err(method, args, 1, span)?;
                let qh = self.hash_value(args[0], span)?;
                let got = self.rwshared_read(&core, span, |vm, st| {
                    let mh = want_elem(vm, st, "map")?;
                    vm.map_lookup(mh, qh, args[0], span)
                })?;
                Ok(self.option_of(got))
            }
        }
    }

    /// `Atomic[T]` methods: `load`, `store`, `exchange` (swap, returns old), `cas(expected, new) ->
    /// bool` (swap iff the box equals `expected`), `add`/`sub` (numeric RMW, returns the new value).
    /// M3.2: the box holds the value itself, so a store and a load copy one word (Go
    /// `atomic.Value`). Each method is a single lock-op-unlock, so the RMW is atomic across threads —
    /// no user closure runs under the lock (unlike `Shared.update`), so no `update_lock` is needed.
    /// `add`/`sub` use the language's `checked_add`/`checked_sub` (int overflow faults, like the
    /// `+`/`-` operators) and plain float arithmetic.
    pub(super) fn atomic_method(
        &mut self,
        h: GcRef,
        which: AtomicMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let method = which.name();
        match which {
            AtomicMethod::Load => {
                self.arity_err("load", args, 0, span)?;
                Ok(self.atomic_core(h).load())
            }
            AtomicMethod::Store => {
                self.arity_err("store", args, 1, span)?;
                self.atomic_core(h).store(args[0]);
                Ok(Value::nil())
            }
            AtomicMethod::Exchange => {
                self.arity_err("exchange", args, 1, span)?;
                let core = self.atomic_core(h);
                let old = std::mem::replace(&mut *core.lock(), args[0]);
                Ok(old)
            }
            AtomicMethod::Cas => {
                self.arity_err("cas", args, 2, span)?;
                let core = self.atomic_core(h);
                // Hold the value lock across compare+swap so the CAS is atomic. `values_equal`
                // borrows `self`, not the guard (which borrows the cloned `Arc`), so the lock can
                // stay held while it runs. M3.0a / Q5: another thread may write the compared object
                // meanwhile — a racy result, no UB.
                let mut g = core.lock();
                let cur = *g;
                // Propagate a cyclic-operand depth fault (`?`) instead of swallowing it — consistent
                // with `==` and every container membership site. The `?` runs BEFORE the store, so a
                // fault leaves the box unchanged (the lock guard `g` drops on the early return).
                //
                // This is the ONE equality site that stays STRUCTURAL: the compare runs under
                // the value lock so the compare-and-swap is atomic, and a user `eq` re-entering the
                // VM here could touch the same `Atomic` and deadlock a non-reentrant mutex. The
                // checker rejects a payload type that REACHES a user `eq` (`reject_eq_atomic_payload`),
                // but that walk cannot see through a `Protocol` existential or an unresolved type
                // param — so the property is ENFORCED here, by turning the hook off for the window,
                // instead of being asserted from the checker's exhaustiveness. Cleared on the next
                // statement (no `?` in between), so an `Err` compare cannot leave it stuck on.
                self.eq_hook_off = true;
                let cmp = self.values_equal_guarded(cur, args[0], 0, span);
                self.eq_hook_off = false;
                let swapped = cmp?;
                if swapped {
                    *g = args[1];
                }
                Ok(Value::bool(swapped))
            }
            AtomicMethod::Add | AtomicMethod::Sub => {
                self.arity_err(method, args, 1, span)?;
                let delta = args[0];
                let core = self.atomic_core(h);
                let mut g = core.lock();
                let cur = *g;
                // An int or a boxed float result allocates under the lock: an allocation reaches no
                // safepoint, so no collection waits for this lock.
                let new = if self.is_integral(cur) && self.is_integral(delta) {
                    let op = if which == AtomicMethod::Add {
                        BinaryOp::Add
                    } else {
                        BinaryOp::Sub
                    };
                    let n = self.int_op(op, self.int_of(cur), self.int_of(delta), span)?;
                    self.make_int(n)
                } else if cur.is_float() && delta.is_float() {
                    let (a, b) = (self.float_of(cur), self.float_of(delta));
                    self.box_float(if which == AtomicMethod::Add {
                        a + b
                    } else {
                        a - b
                    })
                } else {
                    // The checker gates `add`/`sub` to numeric element types, so this is unreachable.
                    return Err(self.err(format!("type Atomic has no method '{method}'"), span));
                };
                *g = new;
                Ok(new)
            }
        }
    }

    /// `AtomicInt` methods: `load`, `store`, `exchange`, `cas(expected, new) -> bool`, `add`/`sub`
    /// (returns the NEW value). Backed by a raw lock-free `AtomicI64` — every op uses `SeqCst` ordering
    /// (matches the sequential consistency `Atomic`'s Mutex gave — every op still appears to happen
    /// in some single global order).
    /// `add`/`sub` KEEP the i64-overflow fault via a CHECKED `compare_exchange` CAS-loop (NOT raw
    /// `fetch_add`/`fetch_sub`, which wrap silently) — error string byte-identical to `atomic_method`'s.
    pub(super) fn atomic_int_method(
        &mut self,
        h: GcRef,
        which: AtomicIntMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        use std::sync::atomic::Ordering::SeqCst;
        let method = which.name();
        match which {
            AtomicIntMethod::Load => {
                self.arity_err("load", args, 0, span)?;
                let cur = self.atomic_int_core(h).v.load(SeqCst);
                Ok(self.make_int(cur))
            }
            AtomicIntMethod::Store => {
                self.arity_err("store", args, 1, span)?;
                let n = self.int_of(args[0]);
                self.atomic_int_core(h).v.store(n, SeqCst);
                Ok(Value::nil())
            }
            AtomicIntMethod::Exchange => {
                self.arity_err("exchange", args, 1, span)?;
                let n = self.int_of(args[0]);
                let old = self.atomic_int_core(h).v.swap(n, SeqCst);
                Ok(self.make_int(old))
            }
            AtomicIntMethod::Cas => {
                self.arity_err("cas", args, 2, span)?;
                let expected = self.int_of(args[0]);
                let new = self.int_of(args[1]);
                let swapped = self
                    .atomic_int_core(h)
                    .v
                    .compare_exchange(expected, new, SeqCst, SeqCst)
                    .is_ok();
                Ok(Value::bool(swapped))
            }
            AtomicIntMethod::Add | AtomicIntMethod::Sub => {
                self.arity_err(method, args, 1, span)?;
                let delta = self.int_of(args[0]);
                let core = self.atomic_int_core(h);
                let op = if which == AtomicIntMethod::Add {
                    BinaryOp::Add
                } else {
                    BinaryOp::Sub
                };
                // Checked compare_exchange CAS-loop: raw fetch_add/fetch_sub wrap silently (behavior
                // regression vs Atomic's Mutex + checked_add). Retry on a racing writer.
                loop {
                    let cur = core.v.load(SeqCst);
                    let new = self.int_op(op, cur, delta, span)?;
                    if core.v.compare_exchange(cur, new, SeqCst, SeqCst).is_ok() {
                        return Ok(self.make_int(new));
                    }
                }
            }
        }
    }

    /// TICKET-195 — THE end of a run, for every driver: `r` is what the run returned. An
    /// `Executor` no longer exists to drain; a daemon dies at `main`'s end (Go's exit rule).
    pub(crate) fn finish_run(&mut self, r: Result<(), RuntimeError>) -> Result<(), RuntimeError> {
        // Main's end, after every join it made. Every task but a daemon has ended then, unless a
        // hard halt (an exit, a `--timeout`) or main's own fault (Go: a panic in `main` exits with
        // goroutines running) dropped tasks unfinished.
        self.end_daemons();
        self.flush_finished_daemon_output();
        self.quiesce.awake.task_ended();
        let halt = self.quiesce.run_halt();
        debug_assert!(
            !(halt == RunHalt::Deadlock || (halt == RunHalt::Running && r.is_ok()))
                || self.timeout_ms != 0
                || self.quiesce.awake.drains(),
            "a run ended with tasks alive or awake"
        );
        r
    }

    /// Flush what a daemon that has ALREADY ended printed. `main`'s end joins no daemon (Go's exit
    /// rule), so a buffered run (a test helper, `chezzi test`) would otherwise drop those bytes. Never
    /// waits for a daemon still running: a live daemon is killed where it is.
    fn flush_finished_daemon_output(&mut self) {
        if let Some(core) = self.daemons.get()
            && let Some(sched) = core.sched()
        {
            self.take_daemon_streams(&sched);
        }
    }

    /// Main ended: its daemons die where they are ([`RunHalt::MainEnded`]). A run that started none
    /// keeps `Running`, so `finish_run`'s check that every task ended still covers it.
    fn end_daemons(&self) {
        if self.daemons.get().is_some() {
            self.quiesce.end_main();
            self.halt_run();
        }
    }
}
