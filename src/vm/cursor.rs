//! VM: the cursor (`Obj::Iter`), the one way a built-in collection gives its items, and the two ops of
//! a `for` (`IterInit`, `IterNext`).
//! `super::*` is the parent module.

use super::heap::ITER_DONE;
use super::*;
use crate::base::hooks::Hook;
use crate::base::method_table::{MethodEntry, MethodId};
use crate::base::op::Op;

/// What a cursor gives next ([`Vm::cursor_step`]).
pub(super) enum Step {
    Item(Value),
    End,
    /// The next item is the next value of this channel; the caller receives it, because that can
    /// wait.
    Recv(Value),
}

impl Vm {
    /// `Op::IterInit`.
    pub(super) fn iter_init(&mut self, span: Span) -> Result<(), RuntimeError> {
        let v = self.pop();
        if self.push_hook_frame(Hook::Iter, v, &[], RetAction::Push, span)? {
            return Ok(());
        }
        let Some(it) = self.iterator_of(v) else {
            return Err(self.err(format!("cannot iterate over {}", self.type_name(v)), span));
        };
        self.push(it);
        Ok(())
    }

    /// The iterator a `for` steps for `v`, a value with no `iter` hook; `None` when there is none.
    pub(super) fn iterator_of(&mut self, v: Value) -> Option<Value> {
        let own = matches!(
            self.heap.get(v.as_obj()?),
            Obj::Iter { .. } | Obj::Generator(_)
        ) || self.hook_of(v, Hook::Next);
        if own { Some(v) } else { self.cursor_over(v) }
    }

    /// `Op::IterNext`.
    #[inline]
    pub(super) fn iter_next(
        &mut self,
        slot: usize,
        exit: usize,
        next: MethodId,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let it = self.stack[self.cur_base + slot];
        let h = it.as_gcref();
        if matches!(self.heap.get(h), Obj::Iter { .. }) {
            match self.cursor_step(h) {
                Step::Item(v) => self.push(v),
                Step::End => self.leave_for(exit),
                Step::Recv(ch) => return self.for_recv(ch.as_gcref(), exit, span),
            }
            return Ok(());
        }
        // User code runs: its frame names the `for` as its caller, not the iterable. The next op, the
        // item's store, has that position.
        let f = self.frames.last().expect("the loop's frame");
        let span = self.program.protos[f.proto].lines[f.ip];
        if matches!(self.heap.get(h), Obj::Generator(_)) {
            return self.gen_resume(h, GenThen::ForStep, span);
        }
        let MethodEntry::Proto { proto, home } = self.method_entry(it, next) else {
            // A field has the name too.
            let pushed = self.push_hook_frame(Hook::Next, it, &[], RetAction::ForStep, span)?;
            debug_assert!(pushed, "`IterInit` found the next hook");
            return Ok(());
        };
        let home = self.module_obj(home as usize);
        self.push_proto_frame(proto as ProtoId, home, it, &[], RetAction::ForStep, span)
    }

    /// One step of a `for` over the channel `ch`. An empty open channel parks the fiber as `recv` does,
    /// and the op runs again when it wakes.
    fn for_recv(&mut self, ch: GcRef, exit: usize, span: Span) -> Result<(), RuntimeError> {
        self.sched_seed_point();
        match self.recv_step_or_demote(ch, span)? {
            RecvStep::Got(v) | RecvStep::Filled(v) => self.push(v),
            RecvStep::ClosedEmpty => self.leave_for(exit),
            // The park pushed the channel for an op that takes it from the stack; this one reads its slot.
            RecvStep::Parked => {
                self.pop();
            }
        }
        self.abort_halts(span)
    }

    /// The frame of a `for` step returned to the loop with the step's `Option` on the stack top.
    pub(super) fn for_step(&mut self, span: Span) -> Result<(), RuntimeError> {
        let out = self.pop();
        if let Some(v) = self.next_item(out, span)? {
            self.push(v);
            return Ok(());
        }
        let f = self.frames.last().expect("the loop's frame");
        let Op::IterNext { exit, .. } = self.program.protos[f.proto].code[f.ip - 1] else {
            unreachable!("a `for` step returns past its `IterNext`")
        };
        self.leave_for(exit);
        Ok(())
    }

    /// The iterator of the top frame's `for` ended: go on at `exit`, compiled if the step left
    /// compiled code.
    fn leave_for(&mut self, exit: usize) {
        let f = self.frames.last_mut().expect("the loop's frame");
        f.ip = exit;
        #[cfg(feature = "jit")]
        if f.jit_resume != NO_RESUME {
            let pid = f.proto;
            let resume = self.jit_resume_after(pid, exit - 1);
            self.frames.last_mut().expect("the loop's frame").jit_resume = resume;
        }
    }

    /// A new cursor over the collection or channel `v`, or `None` for any other value. It reads no
    /// item.
    pub(super) fn cursor_over(&mut self, v: Value) -> Option<Value> {
        let src = v.as_obj()?;
        let limit = match self.heap.get(src) {
            Obj::List(items) => items.len() as u64,
            Obj::ByteArray(b) => b.len() as u64,
            Obj::Map(m) => m.version(),
            Obj::Set(s) => s.version(),
            Obj::Str(s) => s.len() as u64,
            Obj::Bytes(b) => b.len() as u64,
            Obj::Channel(_) => 0,
            Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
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
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Fd(_)
            | Obj::Generator(_) => return None,
        };
        Some(Value::obj(self.heap.alloc(Obj::Iter {
            src,
            pos: RCell::new(0),
            last: RCell::new(0),
            limit,
        })))
    }

    /// `Op::RangeCursor`: a cursor over the values of the `Range` `r`, which `Range.iter`
    /// (`std/prelude.chz`) gives only with both bounds and a step.
    pub(super) fn range_cursor(&mut self, r: Value, span: Span) -> Result<Value, RuntimeError> {
        let Some((start, count)) = self.as_range(r).and_then(|parts| parts.counted()) else {
            return Err(self.err("a range with no bounds has no cursor".to_string(), span));
        };
        Ok(Value::obj(self.heap.alloc(Obj::Iter {
            src: r.as_gcref(),
            pos: RCell::new(0),
            last: RCell::new(start as u64),
            limit: count,
        })))
    }

    /// The channel that `v`, a cursor over one, receives from.
    pub(super) fn cursor_channel(&self, v: Value) -> Option<Value> {
        let Obj::Iter { src, .. } = self.heap.get(v.as_obj()?) else {
            return None;
        };
        matches!(self.heap.get(*src), Obj::Channel(_)).then(|| Value::obj(*src))
    }

    /// One step of the cursor `c`. A finished cursor stays finished. The rule of each
    /// collection (docs/reference/syntax/04-function-values-and-control-flow.md):
    /// - a list or `bytearray` gives the items it holds now, up to its length at the start;
    /// - a map gives `(key, value)` and a set its elements, each entry it had at the start that is
    ///   not removed yet, once;
    /// - a `str` gives its characters and a `bytes` its ints;
    /// - a `Range` gives the values it held when the cursor was made ([`Vm::range_cursor`]).
    ///
    /// M3.0a: each read checks the bound it uses, so a racing step or change can repeat or skip an
    /// item, as in Go, and nothing worse.
    #[inline]
    pub(super) fn cursor_step(&mut self, c: GcRef) -> Step {
        let Obj::Iter {
            src,
            pos,
            last,
            limit,
        } = self.heap.get(c)
        else {
            unreachable!("cursor_step on a non-cursor")
        };
        let at = pos.get();
        let live = (at as u64) < *limit;
        let item = match self.heap.get(*src) {
            Obj::List(items) => items.try_get(at).filter(|_| live),
            Obj::ByteArray(b) => (b.try_get(at).filter(|_| live)).map(|x| Value::int(x.into())),
            Obj::Bytes(b) => b.get(at).map(|&x| Value::int(x.into())),
            Obj::Str(s) => {
                let Some(ch) = s.get(at..).and_then(|rest| rest.chars().next()) else {
                    pos.set(ITER_DONE);
                    return Step::End;
                };
                pos.set(at + ch.len_utf8());
                return Step::Item(self.alloc_char(ch));
            }
            Obj::Map(m) if at != ITER_DONE => match m.resume(at, last.get(), *limit) {
                Some((place, number, (_, k, v))) => {
                    pos.set(place + 1);
                    last.set(number);
                    return Step::Item(Value::obj(self.heap.alloc(Obj::Tuple(vec![k, v]))));
                }
                None => None,
            },
            Obj::Set(s) if at != ITER_DONE => match s.resume(at, last.get(), *limit) {
                Some((place, number, (_, e))) => {
                    pos.set(place + 1);
                    last.set(number);
                    return Step::Item(e);
                }
                None => None,
            },
            Obj::Map(_) | Obj::Set(_) => None,
            Obj::Channel(_) => return Step::Recv(Value::obj(*src)),
            Obj::Struct { fields, .. } => {
                let step = fields.get(2).and_then(|s| self.int_val(s));
                let Some(step) = step.filter(|_| live) else {
                    pos.set(ITER_DONE);
                    return Step::End;
                };
                pos.set(at + 1);
                // `at < limit`, so the value is inside the bounds: a wrapped product and sum give it.
                let v = (last.get() as i64).wrapping_add((at as i64).wrapping_mul(step));
                return Step::Item(self.make_int(v));
            }
            Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::Tuple(_)
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Func { .. }
            | Obj::Closure { .. }
            | Obj::Module(_)
            | Obj::Native { .. }
            | Obj::Builtin(_)
            | Obj::Cffi(_)
            | Obj::Ptr(_)
            | Obj::Shared(_)
            | Obj::RwShared(_)
            | Obj::Atomic(_)
            | Obj::AtomicInt(_)
            | Obj::Fd(_)
            | Obj::Generator(_) => unreachable!("cursor_over makes no cursor that steps over this"),
        };
        match item {
            Some(v) => {
                pos.set(at + 1);
                Step::Item(v)
            }
            None => {
                pos.set(ITER_DONE);
                Step::End
            }
        }
    }
}
