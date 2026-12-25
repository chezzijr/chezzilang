//! VM: print, builtin dispatch and arity errors, iterables, the conversion builtins.
//! Split out of `src/vm/stmt.rs`. `super::*` is the parent module.

use super::*;
use crate::base::builtin::Builtin;
use crate::base::builtin_method::NativeStatic;
use crate::base::hooks::Hook;

/// What a drain's source steps by ([`Vm::drain_source`]).
#[derive(Clone, Copy, PartialEq, Debug)]
enum DrainSource {
    Generator,
    Channel,
    Hooked,
    Items,
}

/// What a drain on the dispatch loop ([`Vm::drain_resume`]) feeds its drained list to.
#[derive(Clone, Copy, Debug)]
pub(super) enum DrainThen {
    /// `T.from_iter(it)`: the static runs on the list.
    Static(NativeStatic),
    /// A channel's `.iter()`: a cursor over the list.
    Cursor,
}

impl Vm {
    /// `print` joins the `argc` args on the stack top with `sep` and appends `end`: the one print
    /// routine. `custom`: the call's `sep` and `end` values sit above the args (`Op::CallPrintSep`).
    /// The args stay rooted on the operand stack while they render. Pushes `nil`. `flat` (the
    /// dispatch loop): a `str` hook an arg's render reaches runs as a frame
    /// ([`StrThen::Print`]), so a wait in it parks; a synchronous caller runs it nested.
    pub(super) fn do_print_sep(
        &mut self,
        argc: usize,
        custom: bool,
        sep: &str,
        end: &str,
        flat: bool,
        span: Span,
    ) -> Result<(), RuntimeError> {
        self.print_from(argc, custom, 0, String::new(), sep, end, flat, span)
    }

    /// Render args `i..` of a `print` onto `line`, then write it. An arg whose render parks keeps
    /// `[argc, i]` below its walk, and the walk keeps the line.
    #[allow(clippy::too_many_arguments)]
    fn print_from(
        &mut self,
        argc: usize,
        custom: bool,
        i: usize,
        mut line: String,
        sep: &str,
        end: &str,
        flat: bool,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let at = self.stack.len() - argc - if custom { 2 } else { 0 };
        let then = flat.then_some(StrThen::Print { custom });
        for i in i..argc {
            if i > 0 {
                line.push_str(sep);
            }
            let v = self.stack[at + i];
            let state = [Value::int(argc as i64), Value::int(i as i64)];
            if !self.str_walk(&mut line, v, false, 0, then, &state, span)? {
                return Ok(());
            }
        }
        self.stack.truncate(at);
        // ONE write (body + end joined): in stream mode that is ONE locked write, so a `print` is
        // line-atomic across tasks. Byte-identical in buffered mode.
        line.push_str(end);
        self.emit_out(&line);
        if let Some(halt) = self.print_halt(span) {
            return Err(halt); // stdout died (closed reader / unwritable): halt like `os.exit`
        }
        self.push(Value::nil());
        Ok(())
    }

    /// A `print` arg's render that parked ended with `line` (`[argc, i]` on the stack top): render
    /// the rest.
    pub(super) fn print_resume(
        &mut self,
        custom: bool,
        line: String,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let i = self.pop().as_int() as usize;
        let argc = self.pop().as_int() as usize;
        let program = Arc::clone(&self.program);
        let own;
        let (sep, end) = if custom {
            let m = self.stack.len();
            own = [m - 2, m - 1].map(|k| self.val_str(self.stack[k]).unwrap_or_default());
            (own[0].as_str(), own[1].as_str())
        } else {
            let [sep, end] = &program.print_defaults;
            (sep.as_str(), end.as_str())
        };
        self.print_from(argc, custom, i + 1, line, sep, end, true, span)
    }

    /// THE stamp of where a value was first made an error: an `!x` (its payload) or a caught
    /// fault's message string at a `recover` boundary. The first stamp wins, so a later `!e` of
    /// the same value keeps where it was made. A span inside the stdlib is not stamped (a
    /// coordinate the user cannot act on), so the user's own `!e` of a std error is its origin.
    /// An inline value (int, float, bool, `None`) carries no stamp; none satisfies `Error`.
    pub(super) fn stamp_err_span(&mut self, msg: Value, sp: Span) {
        if let Some(mh) = msg.as_obj()
            && !self.program.file_is_std(sp.source_file())
        {
            self.heap.set_err_span(mh, sp);
        }
    }

    /// The origin a `panic(msg)` re-raise should use: the stamp `msg` carries, if any, else `span`
    /// (the `panic` call site itself).
    pub(super) fn panic_origin(&self, arg: Option<Value>, span: Span) -> Span {
        arg.and_then(|v| v.as_obj())
            .and_then(|h| self.heap.err_span(h))
            .unwrap_or(span)
    }

    /// `Op::ErrorOrigin` — `Error.origin`'s engine seam (`std/prelude.chz`'s `_origin_of`). The
    /// receiver's [`Self::stamp_err_span`] stamp as `Some(Location(line, col, file))`, `file` the
    /// display path `lexer::render_span` prints for an uncaught fault; `None` for a receiver never
    /// stamped, or stamped with a span that has no file coordinate (`file` 0: a synthesized span, or
    /// the standalone test graph's entry), so `Location.file` is a path.
    pub(super) fn error_origin(&mut self, recv: Value) -> Value {
        let at = recv
            .as_obj()
            .and_then(|r| self.heap.err_span(r))
            .and_then(|sp| {
                let path = self.program.file_path(sp.source_file())?;
                Some((
                    sp,
                    crate::lexer::display_path(path)
                        .to_string_lossy()
                        .into_owned(),
                ))
            });
        match at {
            Some((sp, path)) => {
                let file = self.alloc_str(path);
                let tid = self.struct_tid(&self.program.location_key);
                let fields = vec![Value::int(sp.line as i64), Value::int(sp.col as i64), file];
                let loc = self.heap.alloc(Obj::Struct {
                    tid,
                    fields: Fields::from_vec(fields),
                });
                self.alloc_enum("Option", "Some", &[Value::obj(loc)])
            }
            None => self.alloc_enum("Option", "None", &[]),
        }
    }

    /// The error `panic(msg)` raises: the SAME recoverable `RuntimeError` (`self.err`) the runtime
    /// uses for overflow/OOB/decode, so it unwinds (running `defer`s) to the nearest `recover` as
    /// `Err(e)` with `e.error() == msg`, else aborts. The checker guarantees a single `str` arg;
    /// a non-str falls back to the value's type name. Shared by the direct call and the value call.
    pub(super) fn builtin_panic(&mut self, args: &[Value], span: Span) -> RuntimeError {
        let message = match args.first().copied() {
            Some(v) => match v.as_obj().map(|h| self.heap.get(h)) {
                Some(Obj::Str(s)) => s.to_string(),
                _ => self.type_name(v).to_string(),
            },
            None => String::new(),
        };
        let sp = self.panic_origin(args.first().copied(), span);
        self.err(message, sp).raised_by_panic()
    }

    pub(super) fn do_builtin(
        &mut self,
        b: Builtin,
        argc: usize,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let at = self.stack.len() - argc;
        let args: Vec<Value> = self.stack.split_off(at);
        let result = match b {
            // Unwinds instead of pushing a value.
            Builtin::Panic => return Err(self.builtin_panic(&args, span)),
            Builtin::Ord => self.builtin_ord(&args, span)?,
            Builtin::Chr => self.builtin_chr(&args, span)?,
            // A call on a builtin type's name makes the empty or zero value; the checker admits no
            // argument.
            Builtin::Int => Value::int(0),
            Builtin::Float => self.make_float(0.0),
            Builtin::Bool => Value::bool(false),
            Builtin::Str => self.alloc_str(String::new()),
            Builtin::Bytes => Value::obj(self.heap.alloc(Obj::Bytes(Box::default()))),
            Builtin::Set => Value::obj(self.heap.alloc(Obj::Set(SetData::default()))),
            Builtin::List => Value::obj(self.heap.alloc(Obj::List(Vec::new().into()))),
            Builtin::Map => Value::obj(self.heap.alloc(Obj::Map(MapData::default()))),
            Builtin::ByteArray => Value::obj(self.heap.alloc(Obj::ByteArray(RVec::new()))),
            // `Lowering::Print` and `Lowering::Opcode` builtins have opcodes of their own.
            Builtin::Print
            | Builtin::Channel
            | Builtin::Shared
            | Builtin::RwShared
            | Builtin::Atomic
            | Builtin::AtomicInt => unreachable!("{} has its own opcode", b.name()),
        };
        self.push(result);
        Ok(())
    }

    pub(super) fn arity_err(
        &self,
        name: &str,
        args: &[Value],
        n: usize,
        span: Span,
    ) -> Result<(), RuntimeError> {
        if args.len() == n {
            Ok(())
        } else {
            Err(self.err(
                format!("{name}() expects {n} argument(s), got {}", args.len()),
                span,
            ))
        }
    }

    /// D6c — the `timeout_ms: int? = None` argument (index `idx`) of a net socket op. The call site
    /// fills an omitted `None` from the decl, so the argument is always there. `Ok(None)` for `None`
    /// (park until done). `Ok(Some(Timeout))` for an int: `poll_once` is true iff `ms <= 0` (`0`
    /// polls once and never parks; a negative saturates to it), and `deadline` is `now + ms`,
    /// saturated to a far-future deadline for a pathological `ms` (centuries) rather than panicking
    /// the worker on `Instant` overflow (mirrors `sleep_ms`). `Err` for a missing or non-`int?`
    /// argument (the checker rejects both; this is the runtime backstop).
    pub(super) fn parse_timeout_ms(
        &self,
        args: &[Value],
        idx: usize,
        span: Span,
    ) -> Result<Option<SockTimeout>, RuntimeError> {
        let bad = || self.err("timeout_ms expects an int? (milliseconds)".into(), span);
        let Some(&v) = args.get(idx) else {
            return Err(bad());
        };
        let Some(ms) = self.copy_arg(v).opt_int(idx).map_err(|_| bad())? else {
            return Ok(None);
        };
        let poll_once = ms <= 0;
        let ms = ms.max(0) as u64;
        let dur = std::time::Duration::from_millis(ms);
        let deadline = std::time::Instant::now()
            .checked_add(dur)
            .unwrap_or_else(|| {
                std::time::Instant::now() + std::time::Duration::from_secs(86_400 * 365)
            });
        Ok(Some(SockTimeout {
            poll_once,
            deadline,
        }))
    }

    /// `Op::IterableToCursor` (the `for` lowering), the one-time `Iterable` → cursor conversion: a
    /// struct or enum with the `iter` hook becomes its cursor by running `iter(self)` as a frame;
    /// EVERYTHING else passes through unchanged (so it is safe to call on any value). `iter` wins
    /// over `next`: a type with both hooks is iterated through `iter`. Pushes the cursor.
    pub(super) fn iterable_to_cursor(&mut self, v: Value, span: Span) -> Result<(), RuntimeError> {
        if !self.push_hook_frame(Hook::Iter, v, &[], RetAction::Push, span)? {
            self.push(v);
        }
        Ok(())
    }

    /// `Op::ConstStr`: the literal's interned heap value. One `Obj::Str` per site, reused on every
    /// later push (strings are immutable and have no identity operator); the cached handle is
    /// GC-rooted. The key is the literal's own `String` (one per op site, stable in the
    /// `Arc<Program>`), not its data pointer: every empty `String` shares one dangling pointer, and
    /// a handle shared across sites would share its stamped error origin too.
    pub(super) fn const_str(&mut self, s: &String) -> Value {
        let key = std::ptr::from_ref(s) as usize;
        let h = match self.str_intern.get(&key) {
            Some(&h) => h,
            None => {
                let h = self.heap.alloc(Obj::Str(s.as_str().into()));
                self.str_intern.insert(key, h);
                h
            }
        };
        Value::obj(h)
    }

    /// `Op::ListClone`: snapshot an iterand into a fresh list. The `for` lowering's one snapshot
    /// rule, shared by the interpreter arm and the JIT helper (which deopts for a non-list).
    pub(super) fn list_clone(&mut self, v: Value, span: Span) -> Result<Value, RuntimeError> {
        let Some(items) = v
            .as_obj()
            .and_then(|h| self.builtin_items::<RVec<Value>>(h))
        else {
            return Err(self.err(format!("cannot iterate over {}", self.type_name(v)), span));
        };
        let nh = self.heap.alloc(Obj::List(items));
        Ok(Value::obj(nh))
    }

    /// A list's element count, or `None` for any other value. `Op::ArrLen` treats `None` as the
    /// compiler-invariant break it always was; the JIT helper deopts instead.
    pub(super) fn list_len(&self, v: Value) -> Option<i64> {
        let h = v.as_obj()?;
        self.heap.get(h).as_list().map(|items| items.len() as i64)
    }

    /// The three lazy-iterand kind tests the `for` prologue emits. Each is a pure heap-kind read,
    /// shared by the interpreter arm and the JIT helper.
    pub(super) fn value_is_channel(&self, v: Value) -> bool {
        matches!(v.as_obj(), Some(h) if matches!(self.heap.get(h), Obj::Channel(_)))
    }

    pub(super) fn value_is_generator(&self, v: Value) -> bool {
        matches!(v.as_obj(), Some(h) if matches!(self.heap.get(h), Obj::Generator(_)))
    }

    pub(super) fn value_is_cursor(&self, v: Value) -> bool {
        matches!(v.as_obj(), Some(h) if matches!(self.heap.get(h), Obj::Iter { .. }))
    }

    /// What a builtin collection yields per step, as a snapshot: list and set elements, map
    /// `(key, value)` pairs, a str's 1-char strs, a bytes' or bytearray's ints (0-255), and a
    /// cursor's remaining items (not advanced). `None` for every other object. The one runtime row
    /// table: the `for` lowering (`Op::ListClone`), [`drain_iterable`](Self::drain_iterable) and the
    /// builtin `.iter()` all read it. Collected straight into the caller's container `C` (a
    /// `Vec` or a heap object's `RVec`), so a big list is copied once, not through a temporary.
    pub(super) fn builtin_items<C: FromIterator<Value>>(&mut self, h: GcRef) -> Option<C> {
        match self.heap.get(h) {
            Obj::List(items) => Some(items.iter().collect()),
            Obj::Set(s) => Some(s.entries.iter().map(|(_, e)| e).collect()),
            Obj::Map(_) => Some(self.map_pairs(h).into_iter().collect()),
            Obj::Bytes(b) => Some(b.iter().map(|&x| Value::int(x as i64)).collect()),
            Obj::ByteArray(b) => Some(b.iter().map(|x| Value::int(x as i64)).collect()),
            Obj::Str(s) => {
                let chars: Vec<char> = s.chars().collect();
                Some(chars.into_iter().map(|c| self.alloc_char(c)).collect())
            }
            Obj::Iter { items, pos } => Some(items.iter().skip(pos.get()).collect()),
            Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Tuple(_)
            | Obj::Struct { .. }
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Func { .. }
            | Obj::Closure { .. }
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Channel(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Socket(_)
            | Obj::Udp(_)
            | Obj::Listener(_)
            | Obj::Writer(_)
            | Obj::Reader(_)
            | Obj::Child(_)
            | Obj::Generator(_) => None,
        }
    }

    /// Drain a for-iterable that does not step into a `Vec<Value>` of its elements — the runtime
    /// peer of the checker's `iterable_elem` (the owner of "what `for x in X` yields"): a cursor's
    /// remaining items, or a built-in collection's [`builtin_items`](Self::builtin_items) row. The
    /// dispatch loop drains every source that runs user code or waits (a generator, a channel, an
    /// `iter` or `next` hook) on frames instead ([`Vm::drain_resume`]).
    pub(super) fn drain_iterable(
        &mut self,
        v: Value,
        span: Span,
    ) -> Result<Vec<Value>, RuntimeError> {
        // A cursor (`Obj::Iter`) is CONSUMED in place: clone its REMAINING items (`items[pos..]`),
        // then advance `pos` to the end so the same cursor yields nothing on a second drain — keeping
        // `List(it)`/`Set(it)`/`for` consistent with `.next()` (which also advances the shared cursor)
        // and with the docs ("reusing one exhausted cursor yields nothing on a second pass"). Lifted
        // OUT of the `match self.heap.get(h)` below so the write door arms the `pos` store.
        if let Some(h) = v.as_obj()
            && matches!(self.heap.get(h), Obj::Iter { .. })
        {
            let Obj::Iter { items, pos } = self.heap.write(h).get(h) else {
                unreachable!()
            };
            let drained = items.iter().skip(pos.get()).collect();
            pos.set(items.len());
            return Ok(drained);
        }
        // Built-in collections: copy directly, no re-entry.
        if let Some(items) = v.as_obj().and_then(|h| self.builtin_items(h)) {
            return Ok(items);
        }
        // Every source that steps (a generator, a channel, an `iter` or `next` hook) drains on frames
        // instead ([`Vm::drain_resume`]); nothing else iterates.
        Err(self.err(format!("cannot iterate over {}", self.type_name(v)), span))
    }

    /// The item a `next()` result carries: `Some(v)` → `v`, `None` → none, anything else faults.
    fn next_item(&self, res: Value, span: Span) -> Result<Option<Value>, RuntimeError> {
        let Some(rh) = res.as_obj() else {
            return Err(self.bad_next_value(res, span));
        };
        let Obj::Enum {
            variant_id,
            payload,
        } = self.heap.get(rh)
        else {
            return Err(self.bad_next_value(res, span));
        };
        match *variant_id {
            crate::base::op::VID_SOME => payload.try_get(0).map(Some).ok_or_else(|| {
                self.err(
                    "iterator next() returned a present value with no payload".to_string(),
                    span,
                )
            }),
            crate::base::op::VID_NONE_VARIANT => Ok(None),
            _ => Err(self.bad_next_value(res, span)),
        }
    }

    /// A drain on the dispatch loop (`T.from_iter(it)`, a channel's `.iter()`) over a generator, a
    /// channel, or a struct or enum `iter` or `next` hook: each step is a frame (a hook's, the
    /// generator body's, or a step frame's receive: [`RetAction::Drain`], [`GenThen::Drain`]), so a
    /// wait in it parks. `out` is the result of the step that just returned; the source and the
    /// drained list sit on the stack top. At the source's end the list feeds `then`.
    pub(super) fn drain_resume(
        &mut self,
        then: DrainThen,
        out: Option<Value>,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let base = self.stack.len() - 2;
        let r = self.drain_step(then, base, out, span);
        if r.is_err() {
            self.stack.truncate(base);
        }
        r
    }

    fn drain_step(
        &mut self,
        then: DrainThen,
        base: usize,
        out: Option<Value>,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let src = self.stack[base];
        let kind = self.drain_source(src);
        let Some(res) = out else {
            return self.drain_next(then, base, kind, true, span);
        };
        // An `iter` hook's result is the cursor the drain reads from here (`iter` wins over
        // `next`, as in `drain_iterable`); the checker makes it an `Iterator[T]`, which has no
        // `iter` hook. Every other step's result is a `next()` result.
        if kind == DrainSource::Hooked && self.hook_of(src, Hook::Iter) {
            self.stack[base] = res;
            let kind = self.drain_source(res);
            return self.drain_next(then, base, kind, false, span);
        }
        let Some(item) = self.next_item(res, span)? else {
            return self.drain_finish(then, base, span);
        };
        let h = self.stack[base + 1].as_obj().expect("the drained list");
        let heap = self.heap.write(h);
        if let Obj::List(buf) = heap.get(h) {
            buf.push(heap, item);
        }
        self.drain_next(then, base, kind, false, span)
    }

    /// What a drain's source `v` steps by: its own generator body or channel receive, or (a
    /// struct or enum) a hook, or nothing but its builtin items.
    #[inline]
    fn drain_source(&self, v: Value) -> DrainSource {
        let obj = v.as_obj().map(|h| self.heap.get(h));
        if matches!(obj, Some(Obj::Generator(_))) {
            DrainSource::Generator
        } else if matches!(obj, Some(Obj::Channel(_))) {
            DrainSource::Channel
        } else if matches!(obj, Some(Obj::Struct { .. } | Obj::Enum { .. })) {
            DrainSource::Hooked
        } else {
            DrainSource::Items
        }
    }

    /// Take the drain's next step from its source (of kind `kind`): a frame whose return runs
    /// [`Vm::drain_step`]. `convert`: the source is the drain's own, so an `iter` hook runs first.
    /// Always inlined: as a call it cost ~30 instructions per generator step (a 2M-item
    /// `List.from_iter(gen)` drain, measured 2026-11-19).
    #[inline(always)]
    fn drain_next(
        &mut self,
        then: DrainThen,
        base: usize,
        kind: DrainSource,
        convert: bool,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let src = self.stack[base];
        let ret = RetAction::Drain(then);
        if convert && kind == DrainSource::Hooked && self.hook_of(src, Hook::Iter) {
            let pushed = self.push_hook_frame(Hook::Iter, src, &[], ret, span)?;
            debug_assert!(pushed, "hook_of found the iter hook");
            return Ok(());
        }
        match kind {
            DrainSource::Generator => {
                // The per-step cancel point: this loop's back-edge (each arm that steps).
                self.guarded_checkpoint()?;
                self.gen_resume(src.as_gcref(), GenThen::Drain(then), span)
            }
            DrainSource::Channel => {
                self.guarded_checkpoint()?;
                self.push(src);
                self.push_step_frame(1, call::RECV_STEP, ret, span);
                Ok(())
            }
            DrainSource::Hooked if self.hook_of(src, Hook::Next) => {
                self.guarded_checkpoint()?;
                let pushed = self.push_hook_frame(Hook::Next, src, &[], ret, span)?;
                debug_assert!(pushed, "hook_of found the next hook");
                Ok(())
            }
            // An `iter` hook's builtin cursor (or a value with no step): `drain_iterable` reads
            // its items, or faults, without user code.
            DrainSource::Hooked | DrainSource::Items => {
                let items = self.drain_iterable(src, span)?;
                let h = self.stack[base + 1].as_obj().expect("the drained list");
                let heap = self.heap.write(h);
                if let Obj::List(buf) = heap.get(h) {
                    for item in items {
                        buf.push(heap, item);
                    }
                }
                self.drain_finish(then, base, span)
            }
        }
    }

    /// The drain's source is spent: replace its slots with the drained list fed to `then`.
    fn drain_finish(
        &mut self,
        then: DrainThen,
        base: usize,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let acc = self.stack[base + 1];
        match then {
            DrainThen::Static(which) => {
                self.stack.truncate(base);
                self.push(acc);
                self.do_native_static(which, 1, span)
            }
            DrainThen::Cursor => {
                let Obj::List(buf) = self.heap.get(acc.as_gcref()) else {
                    unreachable!("the drained list")
                };
                let items = buf.clone();
                let cursor = self.heap.alloc(Obj::Iter {
                    items,
                    pos: RCell::new(0),
                });
                self.stack.truncate(base);
                self.push(Value::obj(cursor));
                Ok(())
            }
        }
    }

    /// Run a builtin type's static method (`List.from_iter(xs)`) on the `argc` args on the stack
    /// top, which the checker matched to the decl. Pushes the result.
    pub(super) fn do_native_static(
        &mut self,
        which: NativeStatic,
        argc: usize,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let at = self.stack.len() - argc;
        let args: Vec<Value> = self.stack.split_off(at);
        let (ty, method) = which.key();
        // A fault names the call that faulted (`bytes.zeroed() size -1 must be non-negative`).
        let what = format!("{ty}.{method}");
        // Every argument is there: a direct call fills the decl's defaults at the call site, and the
        // static's value fills them in its prologue (`build_native_static_fn`).
        if args.len() != which.arity() {
            return Err(self.err(
                format!(
                    "{ty}.{method}() expects {} argument(s), got {}",
                    which.arity(),
                    args.len()
                ),
                span,
            ));
        }
        let arg = args[0];
        // A struct or enum iterator drains through frames (`iter` wins over `next`, as in
        // `drain_iterable`).
        let drains = match which {
            NativeStatic::ListFromIter
            | NativeStatic::SetFromIter
            | NativeStatic::MapFromIter
            | NativeStatic::BytesFromIter
            | NativeStatic::BytearrayFromIter => true,
            NativeStatic::BytesZeroed
            | NativeStatic::BytearrayZeroed
            | NativeStatic::IntFromBeBytes
            | NativeStatic::IntFromLeBytes => false,
        };
        let steps = matches!(
            arg.as_obj().map(|h| self.heap.get(h)),
            Some(Obj::Generator(_) | Obj::Channel(_))
        ) || self.hook_of(arg, Hook::Iter)
            || self.hook_of(arg, Hook::Next);
        if drains && steps {
            let acc = self.heap.alloc(Obj::List(RVec::new()));
            self.push(arg);
            self.push(Value::obj(acc));
            return self.drain_resume(DrainThen::Static(which), None, span);
        }
        let result = match which {
            NativeStatic::ListFromIter => {
                let items = self.drain_iterable(arg, span)?;
                Value::obj(self.heap.alloc(Obj::List(items.into())))
            }
            NativeStatic::SetFromIter => self.set_from_iter(arg, span)?,
            NativeStatic::MapFromIter => self.map_from_iter(arg, span)?,
            NativeStatic::BytesFromIter => {
                let bytes = self.bytes_from_iter(&what, arg, span)?;
                Value::obj(self.heap.alloc(Obj::Bytes(bytes.into_boxed_slice())))
            }
            NativeStatic::BytearrayFromIter => {
                let bytes = self.bytes_from_iter(&what, arg, span)?;
                Value::obj(self.heap.alloc(Obj::ByteArray(bytes.into())))
            }
            NativeStatic::BytesZeroed => {
                let n = self.int_val(arg).unwrap_or_default();
                let bytes = self.zero_filled(&what, n, span, super::rvec::try_zeroed_bytes)?;
                Value::obj(self.heap.alloc(Obj::Bytes(bytes)))
            }
            NativeStatic::BytearrayZeroed => {
                let n = self.int_val(arg).unwrap_or_default();
                let bytes = self.zero_filled(&what, n, span, RVec::try_zeroed)?;
                Value::obj(self.heap.alloc(Obj::ByteArray(bytes)))
            }
            NativeStatic::IntFromBeBytes | NativeStatic::IntFromLeBytes => {
                let Some(Obj::Bytes(b)) = arg.as_obj().map(|h| self.heap.get(h)) else {
                    return Err(self.err(format!("{what}() expects bytes"), span));
                };
                let Some(signed) = args[1].as_bool() else {
                    return Err(self.err(format!("{what}() expects a bool signed"), span));
                };
                let big = matches!(which, NativeStatic::IntFromBeBytes);
                match super::core_method::int_from_bytes(method, b, signed, big) {
                    Ok(n) => {
                        let nv = self.make_int(n);
                        self.alloc_enum("Result", "Ok", &[nv])
                    }
                    Err(text) => {
                        let msg = self.alloc_str(text);
                        self.alloc_enum("Result", "Err", &[msg])
                    }
                }
            }
        };
        self.push(result);
        Ok(())
    }

    /// `Set.from_iter(xs)` → a deduped hash set drained from ANY for-iterable.
    fn set_from_iter(&mut self, it: Value, span: Span) -> Result<Value, RuntimeError> {
        let src: Vec<Value> = self.drain_iterable(it, span)?;
        // Root the source elements (as a fresh PRIVATE heap list) so they survive a struct
        // element's re-entrant hash() GC. Phase 0 snapshots each struct/enum element IN
        // PLACE in that rooted list (Go value-key model — a later mutation of the caller's original
        // can't corrupt the set); the list is ours, so overwriting is safe, and rooting the
        // snapshots there keeps them alive across the phase-1 re-entrant hashes. Then hash (phase 1)
        // and build GC-free (phase 2), reading the snapshots from the list.
        let lh = self.heap.alloc(Obj::List(src.clone().into()));
        self.push(Value::obj(lh));
        let n = src.len();
        let built = (|| {
            for i in 0..n {
                let orig = {
                    let Obj::List(b) = self.heap.get(lh) else {
                        unreachable!()
                    };
                    b.get(i)
                };
                let snap = self.snapshot_key(orig);
                if let Obj::List(b) = self.heap.write(lh).get(lh) {
                    b.set(i, snap);
                }
            }
            let mut hashes = Vec::with_capacity(n);
            for i in 0..n {
                let v = {
                    let Obj::List(b) = self.heap.get(lh) else {
                        unreachable!()
                    };
                    b.get(i)
                };
                hashes.push(self.hash_value(v, span)?);
            }
            let set = SetData::default();
            for (i, &he) in hashes.iter().enumerate() {
                let v = {
                    let Obj::List(b) = self.heap.get(lh) else {
                        unreachable!()
                    };
                    b.get(i)
                };
                if self
                    .set_slot(&set.entries, set.candidates(he), v, span)?
                    .is_none()
                {
                    set.push(&self.heap, he, v);
                }
            }
            Ok(set)
        })();
        self.pop(); // unroot the source list
        Ok(Value::obj(self.heap.alloc(Obj::Set(built?))))
    }

    /// `Map.from_iter(it)` → a map from an iterable of 2-tuples `(k, v)` (last-wins on dup keys,
    /// like the `{k: v}` literal). A struct key's `hash()` re-enters the VM, so the in-flight
    /// key/value are rooted via `hash_key_rooted` while the building map is rooted.
    fn map_from_iter(&mut self, it: Value, span: Span) -> Result<Value, RuntimeError> {
        // `Map.from_iter(m)` over a map yields a COPY of it (a map iterates (K, V) pairs, but the copy
        // does not rebuild from them).
        if let Some(h) = it.as_obj()
            && let Obj::Map(inner) = self.heap.get(h)
        {
            let copy = inner.clone();
            return Ok(Value::obj(self.heap.alloc(Obj::Map(copy))));
        }
        let drained = self.drain_iterable(it, span)?;
        // Root the drained elements (as a fresh heap list) across the re-entrant hash() calls.
        let src_obj = Value::obj(self.heap.alloc(Obj::List(drained.clone().into())));
        self.push(src_obj);
        // Snapshot keys are rooted by pushing them onto the operand stack (the drained tuples may
        // ALIAS caller-held tuples, so they cannot be mutated in place). Everything above this base
        // is popped after the build, on both the Ok and Err path.
        let stack_base = self.stack.len();
        let built = (|| {
            let map = MapData::default();
            for elem in &drained {
                let (k, v) = match elem.as_obj().map(|eh| self.heap.get(eh)) {
                    Some(Obj::Tuple(parts)) if parts.len() == 2 => (parts[0], parts[1]),
                    _ => {
                        return Err(self.err(
                            format!(
                                "Map.from_iter() expects an iterable of (key, value) 2-tuples, got {}",
                                self.type_name(*elem)
                            ),
                            span,
                        ));
                    }
                };
                // Snapshot a struct/enum KEY on insert (Go value-key model); root it on the
                // operand stack for the rest of the build (the later `hash_key_rooted` re-enters the
                // VM → GC). Values stay by-reference (rooted via src_obj). The snapshot is `==` the
                // original, so its hash is unchanged.
                let k = self.snapshot_key(k);
                self.push(k);
                let hk = self.hash_key_rooted(k, &[v], span)?;
                // last-wins upsert (mirrors the map literal).
                let pos = self.map_slot(&map.entries, map.candidates(hk), k, span)?;
                if pos.and_then(|p| map.set_value(p, v)).is_none() {
                    map.push(&self.heap, hk, k, v);
                }
            }
            Ok(map)
        })();
        self.stack.truncate(stack_base); // unroot the snapshot keys (Ok or Err)
        self.pop(); // unroot the source list
        Ok(Value::obj(self.heap.alloc(Obj::Map(built?))))
    }

    /// Collect raw bytes from a byte-sequence-shaped argument: a `bytes`, a `bytearray` (copy), or a
    /// `List[int]` (each element 0..=255, else a recoverable fault). The `what` label names the call
    /// in error messages (`bytes.from_iter`, `extend`, `write_bytes`).
    pub(super) fn collect_bytes_arg(
        &self,
        what: &str,
        v: Value,
        span: Span,
    ) -> Result<Vec<u8>, RuntimeError> {
        match v.as_obj().map(|h| self.heap.get(h)) {
            Some(Obj::Bytes(b)) => Ok(b.to_vec()),
            Some(Obj::ByteArray(b)) => Ok(b.to_vec()),
            Some(Obj::List(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for e in items {
                    match self.int_val(e) {
                        Some(n) if (0..=255).contains(&n) => out.push(n as u8),
                        Some(n) => {
                            return Err(self.err(
                                format!("{what}() element {n} out of range (must be 0..=255)"),
                                span,
                            ));
                        }
                        None => {
                            return Err(self.err(
                                format!(
                                    "{what}() expects a list of int, got an element of type {}",
                                    self.type_name(e)
                                ),
                                span,
                            ));
                        }
                    }
                }
                Ok(out)
            }
            _ => Err(self.err(
                format!(
                    "{what}() expects a bytes, a bytearray, or a List[int], got {}",
                    self.type_name(v)
                ),
                span,
            )),
        }
    }

    /// The bytes of `bytes.from_iter(xs)` / `bytearray.from_iter(xs)`: a byte sequence or a list
    /// is read in place, any other iterable is drained to a list first. `what` names the type in
    /// a fault.
    fn bytes_from_iter(
        &mut self,
        what: &str,
        it: Value,
        span: Span,
    ) -> Result<Vec<u8>, RuntimeError> {
        let src = match it.as_obj().map(|h| self.heap.get(h)) {
            Some(Obj::Bytes(_) | Obj::ByteArray(_) | Obj::List(_)) => it,
            _ => {
                let items = self.drain_iterable(it, span)?;
                Value::obj(self.heap.alloc(Obj::List(items.into())))
            }
        };
        self.collect_bytes_arg(what, src, span)
    }

    /// The `n` zero bytes of `bytes.zeroed(n)` and `bytearray.zeroed(n)` (CPython's `bytes(n)` rule). A negative `n`
    /// faults. A block that cannot be allocated is a recoverable fault, not an abort, with no hard
    /// cap, so a large buffer still works; `alloc` zeroes the block, so no page is touched here.
    fn zero_filled<B>(
        &self,
        what: &str,
        n: i64,
        span: Span,
        alloc: impl FnOnce(usize) -> Result<B, AllocFailed>,
    ) -> Result<B, RuntimeError> {
        if n < 0 {
            return Err(self.err(format!("{what}() size {n} must be non-negative"), span));
        }
        alloc(n as usize).map_err(|AllocFailed| {
            self.err(format!("{what}() size {n} is too large to allocate"), span)
        })
    }

    /// `ord(s)` — codepoint of the ONE character of `s`.
    ///
    /// The length that matters is CHARACTERS, not bytes: `ord("é")` is 233 (one char, two bytes) and
    /// `ord("éa")` faults. A multi-char string used to return the first char's codepoint silently
    /// (measured: `ord("ab")` → 97), where CPython 3.14 raises `TypeError: ord() expected a
    /// character, but string of length 2 found` — a plausible wrong value with rc=0, so it faulted
    /// nothing and reported nothing. Now it faults like the ancestor (recoverably, via `recover`).
    pub(super) fn builtin_ord(
        &mut self,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        self.arity_err("ord", args, 1, span)?;
        let v = args[0];
        if let Some(h) = v.as_obj()
            && let Obj::Str(s) = self.heap.get(h)
        {
            return match only_char(s) {
                Some(c) => Ok(Value::int(c as i64)),
                None if s.is_empty() => Err(self.err("ord() of an empty string".to_string(), span)),
                None => {
                    let n = s.chars().count();
                    Err(self.err(
                        format!("ord() expects a 1-character str, got {n} characters"),
                        span,
                    ))
                }
            };
        }
        Err(self.err(
            format!("ord() expects a str, got {}", self.type_name(v)),
            span,
        ))
    }

    /// `chr(n)` — the 1-char str for codepoint `n`.
    pub(super) fn builtin_chr(
        &mut self,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        self.arity_err("chr", args, 1, span)?;
        let v = args[0];
        match self.int_val(v) {
            Some(n) => codepoint(n).map(|c| self.alloc_char(c)).ok_or_else(|| {
                self.err(format!("chr(): {n} is not a valid Unicode codepoint"), span)
            }),
            None => Err(self.err(
                format!("chr() expects an int, got {}", self.type_name(v)),
                span,
            )),
        }
    }

    // ----- module namespace helpers -----
}

/// The one character of `s`, or `None` for any other length (`ord`, `str.to_ord`).
pub(super) fn only_char(s: &str) -> Option<char> {
    let mut it = s.chars();
    it.next().filter(|_| it.next().is_none())
}

/// The character of codepoint `n`, or `None` when `n` is not one (`chr`, `int.to_chr`).
pub(super) fn codepoint(n: i64) -> Option<char> {
    u32::try_from(n).ok().and_then(char::from_u32)
}
