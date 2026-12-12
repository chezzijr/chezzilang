//! VM: field and index reads and writes, slices, match arms.
//! Split out of `src/vm/stmt.rs`. `super::*` is the parent module.

use super::*;
use crate::base::hooks::Hook;

impl Vm {
    /// Stack `[obj]` → `[value]`.
    pub(super) fn get_field(
        &mut self,
        name: &str,
        ic: u32,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let obj = self.pop();
        let v = self.get_field_value(obj, name, ic, span)?;
        self.push(v);
        Ok(())
    }

    /// The value of field `name` on `obj`. The stack wrapper above is the interpreter's one form;
    /// the JIT helper arm calls this with a word that never went through `vm.stack`, so the caller
    /// owns every stack effect and this function must stay stack-neutral.
    pub(super) fn get_field_value(
        &mut self,
        obj: Value,
        name: &str,
        ic: u32,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let Some(h) = obj.as_obj() else {
            return Err(self.err(
                format!("cannot read field '{name}' of {}", self.type_name(obj)),
                span,
            ));
        };
        // M19 Phase 5b — inline-cache fast path: a hit collapses the struct name-probe to one pure-int
        // `tid` compare (the struct's layout id). Same `tid` ⇒ same field order ⇒ the cached `idx` is
        // the right slot, so the field-name re-verify is unnecessary. `cell.tid == TID_NONE` (empty or
        // an unregistered struct) never matches, forcing the probe below. `fields.get` stays bounds-
        // safe (defensive; same `tid` guarantees in-range). Worst case on a miss: a re-probe + refill.
        if ic != NO_IC {
            let cell = self.field_ic[ic as usize];
            if cell.tid != TID_NONE
                && let Obj::Struct { tid, fields, .. } = self.heap.get(h)
                && *tid == cell.tid
                && let Some(v) = fields.get(cell.idx as usize)
            {
                return Ok(v);
            }
        }
        match self.heap.get(h) {
            // `t.0`, `t.1`, … — tuple element access. The field name is the element index.
            Obj::Tuple(items) => {
                let v = name
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| items.get(i).copied());
                match v {
                    Some(v) => Ok(v),
                    None => Err(self.err(
                        format!("tuple has no element '.{name}' (len {})", items.len()),
                        span,
                    )),
                }
            }
            Obj::Struct { tid, fields, .. } => {
                // Positional layout: the field name->index map lives in the StructDef (declaration
                // order), not the instance. Resolve the slot there, then index the flat `fields`
                // Vec. Capture both index + layout `tid` so the IC can cache them (Value is Copy,
                // `tid` is a `u32`, so the heap borrow ends here, freeing `self` for the write).
                let tid = *tid;
                let sname = self.struct_name_of_tid(tid);
                let idx = self
                    .program
                    .structs
                    .get(sname)
                    .and_then(|d| d.fields.iter().position(|f| f == name));
                let found = idx.and_then(|i| fields.get(i).map(|v| (i, v)));
                match found {
                    Some((i, v)) => {
                        if ic != NO_IC {
                            self.field_ic[ic as usize] = IcCell { idx: i as u32, tid };
                        }
                        Ok(v)
                    }
                    None => {
                        let shown = self.display(obj);
                        Err(self.err(format!("no field '{name}' on {shown}"), span))
                    }
                }
            }
            Obj::Module(m) => {
                let slot = m.names().index.get(name).copied();
                match slot {
                    Some(i) => self.read_slot(h, i, span),
                    None => {
                        let msg = format!("module '{}' has no member '{name}'", m.names().name);
                        Err(self.err(msg, span))
                    }
                }
            }
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
            | Obj::Map(_)
            | Obj::Set(_)
            | Obj::Enum { .. }
            | Obj::Cell(_)
            | Obj::Func { .. }
            | Obj::Closure { .. }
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
            | Obj::Generator(_) => Err(self.err(
                format!("cannot read field '{name}' of {}", self.type_name(obj)),
                span,
            )),
        }
    }

    /// `obj[range]` read as a SLICE (TICKET-253): a copy of the elements of a list, `str`, `bytes` or
    /// `bytearray` that the `Range` value selects, or the result of a struct's `slice` hook. The
    /// shared `slice::range_indices` resolver owns all the clamp/step/reverse math. The checker chose
    /// this reading for the subscript; the VM does not choose again. `flat` as for [`Vm::arith`].
    pub(super) fn slice_range(&mut self, flat: bool, span: Span) -> Result<(), RuntimeError> {
        let key = self.pop();
        let obj = self.pop();
        let Some(h) = obj.as_obj() else {
            return Err(self.err(format!("cannot slice {}", self.type_name(obj)), span));
        };
        let Some(parts) = self.as_range(key) else {
            return Err(self.err(
                format!("cannot slice by {}: expected a Range", self.type_name(key)),
                span,
            ));
        };
        // Snapshot the result kind without holding the heap borrow across the alloc / method call.
        enum Sliced {
            List(Vec<Value>),
            Str(String),
            Bytes(Vec<u8>),
            ByteArray(Vec<u8>),
            Struct,
        }
        let sliced = match self.heap.get(h) {
            // M3.0a — one snapshot of the block answers both the bounds and the reads: another
            // thread can shrink a shared list between two.
            Obj::List(items) => {
                let v = items.view();
                let idxs = crate::slice::range_indices(&parts, v.len())
                    .map_err(|m| self.err(m.to_string(), span))?;
                Sliced::List(idxs.iter().map(|&i| v.get(i)).collect())
            }
            // ASCII arm: a byte index IS a codepoint index. The `None` arm stays O(n) per slice for
            // non-ASCII text (DEC-072).
            Obj::Str(string) => match string.ascii_bytes() {
                Some(b) => {
                    let idxs = crate::slice::range_indices(&parts, b.len())
                        .map_err(|m| self.err(m.to_string(), span))?;
                    Sliced::Str(idxs.iter().map(|&i| b[i] as char).collect())
                }
                None => {
                    let chars: Vec<char> = string.chars().collect();
                    let idxs = crate::slice::range_indices(&parts, chars.len())
                        .map_err(|m| self.err(m.to_string(), span))?;
                    Sliced::Str(idxs.iter().map(|&i| chars[i]).collect())
                }
            },
            // `bytes[r]` slices over BYTE offsets and yields a new `bytes`.
            Obj::Bytes(b) => {
                let idxs = crate::slice::range_indices(&parts, b.len())
                    .map_err(|m| self.err(m.to_string(), span))?;
                Sliced::Bytes(idxs.iter().map(|&i| b[i]).collect())
            }
            // `bytearray[r]` slices over BYTE offsets and yields a NEW `bytearray` (mutable copy).
            Obj::ByteArray(b) => {
                let v = b.view();
                let idxs = crate::slice::range_indices(&parts, v.len())
                    .map_err(|m| self.err(m.to_string(), span))?;
                Sliced::ByteArray(idxs.iter().map(|&i| v.get(i)).collect())
            }
            Obj::Struct { .. } | Obj::Enum { .. } => Sliced::Struct,
            Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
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
            | Obj::Generator(_) => {
                return Err(self.err(format!("cannot slice {}", self.type_name(obj)), span));
            }
        };
        match sliced {
            Sliced::List(slice) => {
                // Root the source across the alloc: the new list shares its element handles, which
                // are otherwise unreachable (the source was popped) and could be collected by a GC.
                self.push(obj);
                let nh = self.heap.alloc(Obj::List(slice.into()));
                self.pop();
                self.push(Value::obj(nh));
            }
            Sliced::Str(sub) => {
                let nh = self.heap.alloc(Obj::Str(sub.into()));
                self.push(Value::obj(nh));
            }
            Sliced::Bytes(sub) => {
                let nh = self.heap.alloc(Obj::Bytes(sub.into_boxed_slice()));
                self.push(Value::obj(nh));
            }
            Sliced::ByteArray(sub) => {
                let nh = self.heap.alloc(Obj::ByteArray(sub.into()));
                self.push(Value::obj(nh));
            }
            Sliced::Struct => {
                if !self.hook_op(flat, Hook::Slice, obj, &[key], RetAction::Push, span)? {
                    return Err(self.err(format!("cannot slice {}", self.type_name(obj)), span));
                }
            }
        }
        Ok(())
    }

    /// `flat` as for [`Vm::arith`].
    pub(super) fn get_index(&mut self, flat: bool, span: Span) -> Result<(), RuntimeError> {
        // The index is NOT pre-validated as int (the `AsInt` was removed so map keys can be
        // str/bool): pop it as a Value and validate per object kind.
        let key = self.pop();
        let obj = self.pop();
        let Some(h) = obj.as_obj() else {
            return Err(self.err(format!("cannot index {}", self.type_name(obj)), span));
        };
        // M19 Tier-2 — Int-key fast path. A `List` or `Map` indexed by an `Int` needs no rooting:
        // `scalar_hash` on an int allocates nothing, can't GC, can't re-enter user code, so the
        // `hash_key_rooted` push/pop the general Map arm does is pure waste. The `candidates` +
        // `values_equal` probe is unchanged, so an Int key still matches a `values_equal` `Float`
        // key. `Str`/`Struct` (and any non-Int key) fall through to the general match below.
        if let Some(n) = key.as_int_inline() {
            match self.heap.get(h) {
                // M3.0a — one snapshot answers the bound and the read (see `slice_range`).
                Obj::List(_) => {
                    let v = self.list_index(obj, key, span)?;
                    self.push(v);
                    return Ok(());
                }
                // `bytes[i]`/`bytearray[i]` → `int` (0–255); out-of-range faults recoverably.
                Obj::Bytes(b) => {
                    return match crate::slice::norm_index(n, b.len()).map(|i| b[i] as i64) {
                        Some(v) => {
                            self.push(Value::int(v));
                            Ok(())
                        }
                        None => {
                            Err(self
                                .err(format!("index {n} out of bounds (len {})", b.len()), span))
                        }
                    };
                }
                Obj::ByteArray(b) => {
                    let s = b.view();
                    return match crate::slice::norm_index(n, s.len()).map(|i| s.get(i) as i64) {
                        Some(v) => {
                            self.push(Value::int(v));
                            Ok(())
                        }
                        None => {
                            Err(self
                                .err(format!("index {n} out of bounds (len {})", s.len()), span))
                        }
                    };
                }
                Obj::Map(_) => {
                    let hk = self.scalar_hash(key);
                    return match self.map_lookup(h, hk, key, span)? {
                        Some(v) => {
                            self.push(v);
                            Ok(())
                        }
                        // Int fast path: `key` is already the plain `n` popped above, so no
                        // rendering call (and no rooting) is needed to name it.
                        None => Err(self.err(format!("key not found: {n}"), span)),
                    };
                }
                Obj::Str(_)
                | Obj::BigInt(_)
                | Obj::FloatBox(_)
                | Obj::Iter { .. }
                | Obj::Tuple(_)
                | Obj::Set(_)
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
                | Obj::Generator(_) => {}
            }
        }
        // Require an int index for list/str (the message matches the old `AsInt` exactly, for parity).
        let int_idx = |vm: &Vm| -> Result<i64, RuntimeError> {
            match vm.int_val(key) {
                Some(n) => Ok(n),
                None => Err(vm.err(format!("expected int, found {}", vm.type_name(key)), span)),
            }
        };
        match self.heap.get(h) {
            Obj::List(_) => {
                let v = self.list_index(obj, key, span)?;
                self.push(v);
                Ok(())
            }
            Obj::Str(s) => {
                let idx = int_idx(self)?;
                // ASCII arm: a byte index IS a codepoint index, so this is O(1) per subscript.
                // The `None` arm is the pre-change code verbatim and stays O(n) per subscript.
                let (c, n) = match s.ascii_bytes() {
                    Some(b) => {
                        let n = b.len();
                        #[cfg(test)]
                        super::STR_INDEX_CHARS.with(|c| c.set(c.get() + 1));
                        (crate::slice::norm_index(idx, n).map(|i| b[i] as char), n)
                    }
                    None => {
                        let chars: Vec<char> = s.chars().collect();
                        let n = chars.len();
                        #[cfg(test)]
                        super::STR_INDEX_CHARS.with(|c| c.set(c.get() + n));
                        (crate::slice::norm_index(idx, n).map(|i| chars[i]), n)
                    }
                };
                match c {
                    Some(c) => {
                        let nh = self.alloc_char(c);
                        self.push(nh);
                        Ok(())
                    }
                    None => Err(self.err(format!("index {idx} out of bounds (len {n})"), span)),
                }
            }
            Obj::Bytes(b) => {
                let idx = int_idx(self)?;
                match crate::slice::norm_index(idx, b.len()).map(|i| b[i] as i64) {
                    Some(v) => {
                        self.push(Value::int(v));
                        Ok(())
                    }
                    None => {
                        Err(self.err(format!("index {idx} out of bounds (len {})", b.len()), span))
                    }
                }
            }
            Obj::ByteArray(b) => {
                let idx = int_idx(self)?;
                let s = b.view();
                match crate::slice::norm_index(idx, s.len()).map(|i| s.get(i) as i64) {
                    Some(v) => {
                        self.push(Value::int(v));
                        Ok(())
                    }
                    None => {
                        Err(self.err(format!("index {idx} out of bounds (len {})", s.len()), span))
                    }
                }
            }
            Obj::Map(_) => {
                let hk = self.hash_key_rooted(key, &[obj, key], span)?;
                match self.map_lookup(h, hk, key, span)? {
                    Some(v) => {
                        self.push(v);
                        Ok(())
                    }
                    None => self.key_not_found(flat, key, span),
                }
            }
            // A struct or enum with the `index` hook dispatches `obj[k]` to `index(self, k)`.
            Obj::Struct { .. } | Obj::Enum { .. } => {
                if !self.hook_op(flat, Hook::Index, obj, &[key], RetAction::Push, span)? {
                    return Err(self.err(format!("cannot index {}", self.type_name(obj)), span));
                }
                Ok(())
            }
            Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::Tuple(_)
            | Obj::Set(_)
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
            | Obj::Generator(_) => {
                Err(self.err(format!("cannot index {}", self.type_name(obj)), span))
            }
        }
    }

    /// `list[i]` as a value: the one list-index rule (the `norm_index` bound and the exact fault
    /// texts) that `Op::GetIndex`'s list arms and the JIT helper both call. A non-list receiver is
    /// the interpreter's `cannot index` fault here too; the JIT helper deopts on any error so the
    /// interpreter raises it at the op's span.
    pub(super) fn list_index(
        &self,
        obj: Value,
        key: Value,
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let Some(h) = obj.as_obj() else {
            return Err(self.err(format!("cannot index {}", self.type_name(obj)), span));
        };
        let Obj::List(items) = self.heap.get(h) else {
            return Err(self.err(format!("cannot index {}", self.type_name(obj)), span));
        };
        let Some(idx) = self.int_val(key) else {
            return Err(self.err(format!("expected int, found {}", self.type_name(key)), span));
        };
        let s = items.view();
        match crate::slice::norm_index(idx, s.len()).map(|i| s.get(i)) {
            Some(v) => Ok(v),
            None => Err(self.err(format!("index {idx} out of bounds (len {})", s.len()), span)),
        }
    }

    /// Stack `[obj, value]` → `[]`.
    pub(super) fn set_field(
        &mut self,
        name: &str,
        ic: u32,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let val = self.pop();
        let obj = self.pop();
        self.set_field_value(obj, val, name, ic, span)
    }

    /// Write `val` to field `name` of `obj`. The stack wrapper above is the interpreter's one
    /// form; the JIT helper arm calls this with words that never went through `vm.stack`, so the
    /// caller owns every stack effect and this function must stay stack-neutral.
    pub(super) fn set_field_value(
        &mut self,
        obj: Value,
        val: Value,
        name: &str,
        ic: u32,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let Some(h) = obj.as_obj() else {
            return Err(self.err(
                format!("cannot assign field '{name}' of {}", self.type_name(obj)),
                span,
            ));
        };
        // M19 Phase 5b — IC fast path (see [`Vm::get_field`]): a hit on the `tid` guard writes straight
        // to the cached index (no field-name re-verify); a miss falls through to the probe + cache-fill.
        if ic != NO_IC {
            let cell = self.field_ic[ic as usize];
            // TICKET-262: a value outside the field's width skips the fast path; the probe path
            // below raises the fault. The result matters only on a `tid` hit, so an IC miss on a
            // struct of another layout never faults here.
            let fits =
                cell.tid == TID_NONE || self.field_fits(cell.tid, cell.idx as usize, val).is_ok();
            if cell.tid != TID_NONE
                && fits
                && let Obj::Struct { tid, fields, .. } = self.heap.write(h).get(h)
                && *tid == cell.tid
                && fields.set(cell.idx as usize, val)
            {
                return Ok(());
            }
        }
        // Positional layout: resolve the field name->index from the StructDef (declaration order)
        // BEFORE the mutable heap borrow, then write the flat `fields` slot by index.
        let stid = match self.heap.get(h) {
            Obj::Struct { tid, .. } => Some(*tid),
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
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
        };
        let idx = stid
            .map(|t| self.struct_name_of_tid(t))
            .and_then(|n| self.program.structs.get(n))
            .and_then(|d| d.fields.iter().position(|f| f == name));
        if let (Some(t), Some(i)) = (stid, idx) {
            self.field_fits(t, i, val).map_err(|m| self.err(m, span))?;
        }
        let found;
        match self.heap.write(h).get(h) {
            Obj::Struct { tid, fields, .. } => {
                let tid = *tid;
                match idx.filter(|&i| fields.set(i, val)) {
                    Some(i) => {
                        found = (i as u32, tid);
                    }
                    None => {
                        let shown = self.display(obj);
                        return Err(self.err(format!("no field '{name}' on {shown}"), span));
                    }
                }
            }
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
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
            | Obj::Generator(_) => {
                return Err(self.err(
                    format!("cannot assign field '{name}' of {}", self.type_name(obj)),
                    span,
                ));
            }
        }
        if ic != NO_IC {
            self.field_ic[ic as usize] = IcCell {
                idx: found.0,
                tid: found.1,
            };
        }
        Ok(())
    }

    /// Stack `[k0, v0, …, k(n-1), v(n-1)]` → `[map]`: the one `NewMap` rule, shared by the
    /// interpreter's `Op::NewMap` arm and the JIT helper. Build an insertion-ordered hash map with
    /// last-key-wins upsert. Phase 1 hashes every key while ALL operands are still rooted on the
    /// stack (a struct key's `hash()` re-enters the VM and can GC); phase 2 dedups against the
    /// half-built LOCAL map, which since M23 may dispatch a user `eq` (another re-entry) — both
    /// phases read keys/values from the still-rooted stack, so the operands survive either
    /// collection.
    pub(super) fn new_map(&mut self, count: usize, span: Span) -> Result<(), RuntimeError> {
        let at = self.stack.len() - 2 * count;
        let mut hashes = Vec::with_capacity(count);
        for j in 0..count {
            let k = self.stack[at + 2 * j];
            hashes.push(self.hash_value(k, span)?);
            // Snapshot a struct/enum key (Go value-key model) and overwrite its still-rooted stack
            // slot, so phase 2 stores the snapshot (a later mutation of the caller's original can't
            // corrupt the map). Landing it in the rooted slot keeps it alive across the NEXT
            // element's re-entrant `hash_value` GC; values (odd slots) are left by-reference.
            let snap = self.snapshot_key(k);
            self.stack[at + 2 * j] = snap;
        }
        let map = MapData::default();
        for (j, &hk) in hashes.iter().enumerate() {
            let (k, v) = (self.stack[at + 2 * j], self.stack[at + 2 * j + 1]);
            let pos = self.map_slot(&map.entries, map.candidates(hk), k, span)?;
            if pos.and_then(|p| map.set_value(p, v)).is_none() {
                map.push(&self.heap, hk, k, v);
            }
        }
        self.stack.truncate(at);
        let h = self.heap.alloc(Obj::Map(map));
        self.push(Value::obj(h));
        Ok(())
    }

    /// `flat` as for [`Vm::arith`].
    pub(super) fn set_index(&mut self, flat: bool, span: Span) -> Result<(), RuntimeError> {
        let val = self.pop();
        // The index is NOT pre-validated as int (AsInt removed for map keys): pop as a Value.
        let key = self.pop();
        let obj = self.pop();
        let Some(h) = obj.as_obj() else {
            return Err(self.err(format!("cannot index {}", self.type_name(obj)), span));
        };
        // M19 Tier-2 — Int-key fast path for a Map write: `scalar_hash` on an int needs no rooting
        // (it can't GC or re-enter, unlike a struct key's `hash()`), so skip `hash_key_rooted`. Same
        // `candidates`/`values_equal`/`push` as the general Map arm → byte-identical behavior. A
        // `Struct` with an Int key still falls through to its `set_index` protocol dispatch below.
        if self.is_integral(key) && matches!(self.heap.get(h), Obj::Map(_)) {
            let hk = self.scalar_hash(key);
            // `val` is an in-flight Rust local: `map_probe` roots the map + key itself, but a user
            // `eq` on a stored key could otherwise collect the value being written.
            let pos = self.with_roots(&[val], |vm| vm.map_probe(h, hk, key, span))?;
            let heap = self.heap.write(h);
            let Obj::Map(m) = heap.get(h) else {
                unreachable!()
            };
            // M3.0a — a position the entry block no longer holds (another thread removed entries
            // after the probe) is a miss: the key is inserted.
            if pos.and_then(|i| m.set_value(i, val)).is_none() {
                m.push(heap, hk, key, val);
            }
            return Ok(());
        }
        // For a map, hash the key (rooting the map/key/value across a struct key's re-entrant
        // hash()), locate the entry, then mutate — updating the side index on insert.
        if matches!(self.heap.get(h), Obj::Map(_)) {
            let hk = self.hash_key_rooted(key, &[obj, key, val], span)?;
            let pos = self.with_roots(&[val], |vm| vm.map_probe(h, hk, key, span))?;
            // On INSERT only, snapshot a struct/enum key so a later mutation of the
            // caller's live value can't corrupt the map (Go value-key model). An UPDATE reuses the
            // stored key and pays no clone. `snapshot_key` is pure alloc (no GC), so no rooting.
            // M3.0a — a position the entry block no longer holds is a miss (see above).
            let updated = pos.and_then(|i| {
                let Obj::Map(m) = self.heap.write(h).get(h) else {
                    unreachable!()
                };
                m.set_value(i, val)
            });
            if updated.is_none() {
                // Snapshot a struct/enum key on INSERT only (Go value-key model); pure
                // alloc (no GC), so `h`/`val` stay valid across it and no rooting is needed.
                let key = self.snapshot_key(key);
                let heap = self.heap.write(h);
                let Obj::Map(m) = heap.get(h) else {
                    unreachable!()
                };
                m.push(heap, hk, key, val);
            }
            return Ok(());
        }
        // A struct or enum with the `set_index` hook dispatches `obj[k] = v` to it.
        if matches!(self.heap.get(h), Obj::Struct { .. } | Obj::Enum { .. }) {
            if !self.hook_op(
                flat,
                Hook::SetIndex,
                obj,
                &[key, val],
                RetAction::Discard,
                span,
            )? {
                return Err(self.err(format!("cannot index-assign {}", self.type_name(obj)), span));
            }
            return Ok(());
        }
        let idx = match self.int_val(key) {
            Some(n) => n,
            None => {
                return Err(self.err(format!("expected int, found {}", self.type_name(key)), span));
            }
        };
        // `bytearray[i] = x` — the NEW mutable capability `bytes` lacks. The value must be an `int`
        // in 0..=255 (validated BEFORE the in-place write); the index must be in range. Both are
        // distinct recoverable faults. Mutation flows through the heap slot, so two bindings to the
        // same `bytearray` observe it (like `list`). Validate the value up front, before the
        // write door below.
        if matches!(self.heap.get(h), Obj::ByteArray(_)) {
            let byte = match self.int_val(val) {
                Some(n) if (0..=255).contains(&n) => n as u8,
                Some(n) => {
                    return Err(self.err(
                        format!("byte value {n} out of range (must be 0..=255)"),
                        span,
                    ));
                }
                None => {
                    return Err(
                        self.err(format!("expected int, found {}", self.type_name(val)), span)
                    );
                }
            };
            let Obj::ByteArray(b) = self.heap.write(h).get(h) else {
                unreachable!()
            };
            // M3.0a — one snapshot answers the bound and the store (see `slice_range`).
            let s = b.view();
            let len = s.len();
            return match crate::slice::norm_index(idx, len) {
                Some(i) => {
                    s.set(i, byte);
                    Ok(())
                }
                None => Err(self.err(format!("index {idx} out of bounds (len {len})"), span)),
            };
        }
        match self.heap.write(h).get(h) {
            Obj::List(items) => {
                let s = items.view();
                let len = s.len();
                match crate::slice::norm_index(idx, len) {
                    Some(i) => {
                        s.set(i, val);
                        Ok(())
                    }
                    None => Err(self.err(format!("index {idx} out of bounds (len {len})"), span)),
                }
            }
            Obj::Str(_)
            | Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::Tuple(_)
            | Obj::Map(_)
            | Obj::Set(_)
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
            | Obj::Generator(_) => {
                Err(self.err(format!("cannot index {}", self.type_name(obj)), span))
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn match_arm(
        &mut self,
        scrut: usize,
        variant: &str,
        variant_id: u32,
        enum_name: Option<&str>,
        nbind: usize,
        bind_start: usize,
        next: usize,
        span: Span,
    ) -> Result<(), RuntimeError> {
        let v = self.stack[self.base() + scrut];
        let h = match v.as_obj() {
            Some(h) => h,
            None => unreachable!("scrutinee ensured to be an enum"),
        };
        // M19 lever #2 — dispatch is a pure-int compare of the instance's stamped `variant_id` against
        // the arm's compile-time id (no variant-name string compare). `variant` is only the cold error.
        let (mut matches, vid, payload) = match self.heap.get(h).as_enum() {
            Some((vid, payload)) => (vid == variant_id, vid, payload.to_vec()),
            None => unreachable!("scrutinee ensured to be an enum"),
        };
        // SCRUTINEE-DRIVEN fallback on an id MISS. The compile-time `variant_id` can be the WRONG
        // module's id when a bare match-pattern enum qualifier (`Color.Red`) is reachable only via a
        // whole-module import and TWO whole-imported modules declare the same-named enum — the
        // construction side baked the scrutinee's correct id, but the pattern side may have guessed
        // the other module's id. Resolve from the SCRUTINEE's own `(enum_key, variant)` identity:
        // it matches iff the arm names that variant in the same (bare) enum. Built-in arms carry
        // `enum_name: None` and never enter this branch (pure-int dispatch — zero behavior change).
        if !matches && let Some(en) = enum_name {
            let (ekey, vname) = self.enum_names(vid);
            // Compare the bare display name without allocating (hot match path): strip the
            // `<module-key>::` prefix in place rather than via `bare_display`'s owned String.
            matches = vname == variant && ekey.rsplit("::").next().unwrap_or(ekey) == en;
        }
        if !matches {
            self.jump(next);
            return Ok(());
        }
        if payload.len() != nbind {
            return Err(self.err(
                format!(
                    "pattern '{variant}' binds {nbind} value(s) but variant carries {}",
                    payload.len()
                ),
                span,
            ));
        }
        let base = self.base();
        for (k, pv) in payload.into_iter().enumerate() {
            self.stack[base + bind_start + k] = pv;
        }
        Ok(())
    }

    // ----- builtins / print -----
}
