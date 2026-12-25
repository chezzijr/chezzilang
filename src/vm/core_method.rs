//! VM: intrinsic protocol methods and the core methods of str, list, map, set, bytes and bytearray.
//! Split out of `src/vm/call.rs`. `super::*` is the parent module.

use super::builtins::{codepoint, only_char};
use super::call::py_blank;
use super::field_index::{byte_at, bytearray_at, bytearray_put, char_at, list_at, list_put};
use super::*;
use crate::ast::BinaryOp;
use crate::ast::consteval::{int_binop, int_neg};
use crate::base::builtin_method::{
    BytearrayMethod, BytesMethod, FloatMethod, IntMethod, ListMethod, MapMethod, SetMethod,
    StrMethod,
};
use crate::base::hooks::Hook;
use crate::base::method_table::{Intrinsic, NativeArm};

impl Vm {
    /// The answer of the intrinsic method `which` (a `MethodEntry::Intrinsic` of the method
    /// table, or the hook an `Op::CallHook` names) on `recv`, or `None` when it declines: a
    /// wrong argument count, or operands it cannot answer. The caller then faults with the
    /// receiver kind's miss text. The kind's own cursor and module entries are the dispatch loop's
    /// (`Vm::do_method_call`) and decline here.
    pub(super) fn intrinsic_proto_method(
        &mut self,
        recv: Value,
        which: Intrinsic,
        args: &[Value],
        span: Span,
    ) -> Result<Option<Value>, RuntimeError> {
        let hook = match which {
            Intrinsic::Hook(hook) => hook,
            Intrinsic::AsPath if args.is_empty() => return self.intrinsic_as_path(recv),
            Intrinsic::AsPath
            | Intrinsic::CollectionIter
            | Intrinsic::SelfIter
            | Intrinsic::CursorNext
            | Intrinsic::GenNext
            | Intrinsic::ModuleMember => return Ok(None),
        };
        // `Add`/`Sub`/`Mul`/`Div`/`Mod` → the binary-arith primitive.
        let bin = match hook {
            Hook::Add => Some(Op::Add),
            Hook::Sub => Some(Op::Sub),
            Hook::Mul => Some(Op::Mul),
            Hook::Div => Some(Op::Div),
            Hook::Mod => Some(Op::Mod),
            Hook::Iter
            | Hook::Next
            | Hook::Index
            | Hook::SetIndex
            | Hook::Slice
            | Hook::Str
            | Hook::Eq
            | Hook::Hash
            | Hook::Compare
            | Hook::Neg
            | Hook::Contains
            | Hook::BitAnd
            | Hook::BitOr
            | Hook::BitXor
            | Hook::Shl
            | Hook::Shr => None,
        };
        if let Some(bin) = bin
            && args.len() == 1
        {
            self.push(recv);
            self.push(args[0]);
            self.arith(&bin, false, span)?;
            return Ok(Some(self.pop()));
        }
        // `BitAnd`/`BitOr`/`BitXor`/`Shl`/`Shr` → the bitwise primitive.
        let bit = match hook {
            Hook::BitAnd => Some(Op::BitAnd),
            Hook::BitOr => Some(Op::BitOr),
            Hook::BitXor => Some(Op::BitXor),
            Hook::Shl => Some(Op::Shl),
            Hook::Shr => Some(Op::Shr),
            Hook::Iter
            | Hook::Next
            | Hook::Index
            | Hook::SetIndex
            | Hook::Slice
            | Hook::Str
            | Hook::Eq
            | Hook::Hash
            | Hook::Compare
            | Hook::Add
            | Hook::Sub
            | Hook::Mul
            | Hook::Div
            | Hook::Mod
            | Hook::Neg
            | Hook::Contains => None,
        };
        if let Some(bit) = bit
            && args.len() == 1
        {
            self.push(recv);
            self.push(args[0]);
            self.bitwise(&bit, false, span)?;
            return Ok(Some(self.pop()));
        }
        match (hook, args.len()) {
            (Hook::Neg, 0) => {
                self.neg_value(recv, false, span)?;
                Ok(Some(self.pop()))
            }
            // `Stringable` for a kind with no `str` method of its own: the SAME rendering `print`
            // and `"{x}"` use. Miss-only, so a declared `str` hook is dispatched first. A caller on
            // the dispatch loop renders through `push_intrinsic`, where an element hook parks.
            (Hook::Str, 0) => {
                let s = self.stringify(recv, span, 0)?;
                Ok(Some(Value::obj(self.heap.alloc(Obj::Str(s.into())))))
            }
            // `Hashable` → the SAME hash a Map/Set key gets, so `x.hash()` can never disagree with
            // `m[x]` / `s.contains(x)` membership. `recv` stays rooted across the (possibly re-entrant,
            // possibly allocating) hash + the result box.
            (Hook::Hash, 0) => {
                self.push(recv);
                let hv = self.hash_value(recv, span)?;
                let n = self.make_int(hv as i64);
                self.pop();
                Ok(Some(n))
            }
            // `Comparable` on a scalar: `compare` answers; a NaN operand (for which `compare`
            // returns `None`) takes the total order below.
            //
            // NaN is TOTAL here, and by the SAME order the rest of the language sorts by: route the
            // pair through [`Vm::order_key`] — the one ordering site behind `sort()` / `sort_by_key` /
            // `.min()` / `.max()` (`float_order`, NaN deterministically at one end). So there is exactly ONE total order shared by
            // `compare`/`sort`/`min`/`max`, and exactly ONE documented divergence left: that total
            // order (the method) vs IEEE (the operators — `ordered_bool` answers `false` for every NaN
            // comparison, IEEE-754/Python/Rust parity, arith.rs; untouched by design). Not two
            // orderings plus a fault, as W6-3c originally shipped.
            //
            // The NaN END is not fixed by spec: the signbit of `0.0/0.0` is target-dependent (negative
            // on x86 SSE2 ⇒ NaN ranks below `-inf` ⇒ sorts FIRST, `compare < 0`). The guarantee is
            // "same end `sort()` puts it", which is why this delegates instead of re-deriving.
            //
            // Reached only from the `None` (NaN) branch, never unconditionally: `order_key`'s struct
            // branch calls a USER `compare`, and intrinsic dispatch must stay
            // miss-only so a user method always wins. A `±0.0` pair therefore still answers via
            // `self.compare` (IEEE-Equal) exactly as before — only NaN comes through here.
            // `order_key`'s terminal `Err` is unreachable behind the `is_numeric` gate.
            // TICKET-146: a tuple / List receiver walks lexicographically (total order) on the
            // dispatch loop, where an element hook parks ([`Vm::push_intrinsic`]).
            (Hook::Compare, 1) => match self.compare(recv, args[0]) {
                Some(ord) => Ok(Some(Value::int(ord as i64))),
                None if self.is_numeric(recv) && self.is_numeric(args[0]) => {
                    let other = args[0];
                    Ok(Some(Value::int(self.order_key(recv, other, span)? as i64)))
                }
                // Genuinely incomparable TYPES (unreachable from well-typed source): leave the
                // caller's `has no method` error standing, exactly as before.
                None => Ok(None),
            },
            (Hook::Index, 1) => {
                self.push(recv);
                self.push(args[0]);
                self.get_index(false, span)?;
                Ok(Some(self.pop()))
            }
            // `set_index` returns `nil` per the protocol; `Vm::set_index` pushes nothing.
            (Hook::SetIndex, 2) => {
                self.push(recv);
                self.push(args[0]);
                self.push(args[1]);
                self.set_index(false, span)?;
                Ok(Some(Value::nil()))
            }
            // `Slice[R]`'s one argument is the `Range` value; `c.slice(r)` is `c[r]` read as a slice.
            (Hook::Slice, 1) => {
                self.push(recv);
                self.push(args[0]);
                self.slice_range(false, span)?;
                Ok(Some(self.pop()))
            }
            // `Contains` for bytes / bytearray (the only containers with no `contains` method):
            // the `in` operator's own worker.
            (Hook::Contains, 1) => {
                self.push(args[0]);
                self.push(recv);
                self.op_contains(false, span)?;
                Ok(Some(self.pop()))
            }
            // `Eq` is the dispatch loop's: its walk can park ([`Vm::push_intrinsic`]).
            (
                Hook::Iter
                | Hook::Next
                | Hook::Index
                | Hook::SetIndex
                | Hook::Slice
                | Hook::Str
                | Hook::Eq
                | Hook::Hash
                | Hook::Compare
                | Hook::Add
                | Hook::Sub
                | Hook::Mul
                | Hook::Div
                | Hook::Mod
                | Hook::Neg
                | Hook::Contains
                | Hook::BitAnd
                | Hook::BitOr
                | Hook::BitXor
                | Hook::Shl
                | Hook::Shr,
                _,
            ) => Ok(None),
        }
    }

    /// W8-34: `unique()` over a list whose every element is a flat scalar key dedupes through a
    /// hash index in one pass instead of a linear scan per element; `None` for any other list
    /// (the scan of [`Vm::list_scan`]). The gate is all-or-nothing over the WHOLE list, never
    /// per-element: `bytes == bytearray` is content-equal, so mixing would let an indexed `bytes`
    /// and a scanned `bytearray` of equal content both survive. A bucket hit is still confirmed by
    /// `elem_equal` — the hash only picks candidates, the compare remains the verdict (DEC-014). A
    /// flat key never reaches user code, so nothing here collects before the result list owns
    /// the elements.
    pub(super) fn unique_by_hash(
        &mut self,
        h: GcRef,
        span: Span,
    ) -> Result<Option<Value>, RuntimeError> {
        let Obj::List(items) = self.heap.get(h) else {
            unreachable!()
        };
        let items = items.to_vec();
        if !items.iter().all(|&v| self.is_flat_hash_key(v)) {
            return Ok(None);
        }
        let seen = SetData::default();
        for &v in &items {
            let hv = self.scalar_hash(v);
            let mut dup = false;
            for p in seen.candidates(hv) {
                if self.elem_equal(seen.entries.get(p).1, v, 0, span)? {
                    dup = true;
                    break;
                }
            }
            if !dup {
                seen.push(&self.heap, hv, v);
            }
        }
        let out: Vec<Value> = seen.entries.iter().map(|(_, v)| v).collect();
        Ok(Some(Value::obj(self.heap.alloc(Obj::List(out.into())))))
    }

    /// W7-8 `PathLike` → the RAW OS bytes of a path spelled as a `str`/`bytes`/`bytearray`.
    /// `str` hands back its UTF-8 encoding (exactly what `str.encode()` yields), `bytes` IS the
    /// answer (returned unchanged — no copy), and a `bytearray` is COPIED into a fresh immutable
    /// `bytes` (the explicit `bytes(ba)` semantics: a later mutation of the buffer must not
    /// change a path already handed over). Miss-only dispatch, so a user type with its own
    /// `as_path` — including `path.Path` — never reaches here.
    fn intrinsic_as_path(&mut self, recv: Value) -> Result<Option<Value>, RuntimeError> {
        let Some(h) = recv.as_obj() else {
            return Ok(None);
        };
        let raw: Vec<u8> = match self.heap.get(h) {
            Obj::Str(s) => s.as_bytes().to_vec(),
            Obj::Bytes(_) => return Ok(Some(recv)),
            Obj::ByteArray(b) => b.to_vec(),
            Obj::BigInt(_)
            | Obj::FloatBox(_)
            | Obj::Iter { .. }
            | Obj::List(_)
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
            | Obj::Generator(_) => return Ok(None),
        };
        let r = self.heap.alloc(Obj::Bytes(raw.into()));
        Ok(Some(Value::obj(r)))
    }

    /// An `int` method (`native struct int`) on an inline or boxed int.
    pub(super) fn int_method(
        &mut self,
        recv: Value,
        which: IntMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let n = self.int_val(recv).expect("the int row holds ints");
        let bin = match which {
            IntMethod::CheckedAdd => BinaryOp::Add,
            IntMethod::CheckedSub => BinaryOp::Sub,
            IntMethod::CheckedMul => BinaryOp::Mul,
            IntMethod::CheckedDiv => BinaryOp::Div,
            IntMethod::CheckedRem => BinaryOp::Mod,
            IntMethod::CheckedShl => BinaryOp::Shl,
            IntMethod::CheckedShr => BinaryOp::Shr,
            IntMethod::CheckedNeg => {
                self.arity_err("checked_neg", args, 0, span)?;
                let v = int_neg(n).ok().map(|n| self.make_int(n));
                return Ok(self.alloc_option(v));
            }
            IntMethod::ToChr => {
                self.arity_err("to_chr", args, 0, span)?;
                let v = codepoint(n).map(|c| self.alloc_char(c));
                return Ok(self.alloc_option(v));
            }
            IntMethod::ToFloat => {
                self.arity_err("to_float", args, 0, span)?;
                return Ok(self.box_float(n as f64));
            }
            // `to_be_bytes(len, signed = false)`: the checker admits one or two arguments.
            // `to_be_bytes(len, signed)`: the call site fills `signed = false` from the decl.
            IntMethod::ToBeBytes | IntMethod::ToLeBytes => {
                let name = which.name();
                self.arity_err(name, args, 2, span)?;
                let len = self.int_val(args[0]).unwrap_or_default();
                let Some(signed) = args[1].as_bool() else {
                    return Err(self.err(format!("{name}() expects a bool signed"), span));
                };
                let big = matches!(which, IntMethod::ToBeBytes);
                return Ok(match int_to_bytes(name, n, len, signed, big) {
                    Ok(b) => {
                        let bv = Value::obj(self.heap.alloc(Obj::Bytes(b.into_boxed_slice())));
                        self.alloc_enum("Result", "Ok", &[bv])
                    }
                    Err(text) => {
                        let msg = self.alloc_str(text);
                        self.alloc_enum("Result", "Err", &[msg])
                    }
                });
            }
        };
        // `checked_*`: the operator's own rule, its fault as `None`.
        self.arity_err(which.name(), args, 1, span)?;
        let b = self.int_arg(which.name(), &args[0], span)?;
        let v = int_binop(bin, n, b)
            .and_then(Result::ok)
            .map(|n| self.make_int(n));
        Ok(self.alloc_option(v))
    }

    /// `?v`, or `None`.
    fn alloc_option(&mut self, v: Option<Value>) -> Value {
        match v {
            Some(v) => self.alloc_enum("Option", "Some", &[v]),
            None => self.alloc_enum("Option", "None", &[]),
        }
    }

    /// A `float` method (`native struct float`).
    pub(super) fn float_method(
        &mut self,
        recv: Value,
        which: FloatMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match which {
            // Truncates toward zero; NaN, the infinities and a value outside i64 give `None`.
            FloatMethod::ToInt => {
                self.arity_err("to_int", args, 0, span)?;
                let f = self.float_of(recv).trunc();
                if f.is_finite() && f >= i64::MIN as f64 && f < 9_223_372_036_854_775_808.0 {
                    let nv = self.make_int(f as i64);
                    Ok(self.alloc_enum("Option", "Some", &[nv]))
                } else {
                    Ok(self.alloc_enum("Option", "None", &[]))
                }
            }
        }
    }

    /// A str / list / map / set method by name (the GC tests' entry; the dispatch loop reads the
    /// method off the method table and calls [`Vm::core_method_as`]).
    #[cfg(test)]
    pub(super) fn core_method(
        &mut self,
        h: GcRef,
        method: &str,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let arm = match self.heap.get(h) {
            Obj::Str(_) => StrMethod::from_name(method).map(NativeArm::Str),
            Obj::List(_) => ListMethod::from_name(method).map(NativeArm::List),
            Obj::Map(_) => MapMethod::from_name(method).map(NativeArm::Map),
            Obj::Set(_) => SetMethod::from_name(method).map(NativeArm::Set),
            _ => None,
        };
        self.core_method_as(h, arm.expect("a str/list/map/set method"), args, span)
    }

    /// A str / list / map / set method: `arm` is the receiver's `NativeArm` (`Str`, `List`, `Map`
    /// or `Set`), read off the method table.
    pub(super) fn core_method_as(
        &mut self,
        h: GcRef,
        arm: NativeArm,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        let method = arm.name();
        // A str argument's owned text, with a uniform type error.
        let str_arg = |vm: &Vm, i: usize| -> Result<String, RuntimeError> {
            match args[i].as_obj().map(|ah| vm.heap.get(ah)) {
                Some(Obj::Str(a)) => Ok(a.to_string()),
                _ => Err(vm.err(
                    format!(
                        "{method}() expects a str argument, got {}",
                        vm.type_name(args[i])
                    ),
                    span,
                )),
            }
        };
        match self.heap.get(h) {
            Obj::Str(s) => {
                // Borrow-only dispatch: these five methods return an `int`/`bool` and allocate
                // nothing, so they answer under the `&Obj` borrow instead of paying the clone
                // below. Anything that allocates, re-enters the VM, or needs `&mut self` must
                // stay under the clone (TICKET-072).
                let NativeArm::Str(which) = arm else {
                    unreachable!("the str row holds str methods")
                };
                match which {
                    StrMethod::Len => {
                        self.arity_err("len", args, 0, span)?;
                        return Ok(Value::int(s.char_len() as i64));
                    }
                    StrMethod::StartsWith => {
                        self.arity_err(method, args, 1, span)?;
                        let sub = str_arg(self, 0)?;
                        return Ok(Value::bool(s.starts_with(sub.as_str())));
                    }
                    StrMethod::EndsWith => {
                        self.arity_err(method, args, 1, span)?;
                        let sub = str_arg(self, 0)?;
                        return Ok(Value::bool(s.ends_with(sub.as_str())));
                    }
                    StrMethod::Contains => {
                        self.arity_err(method, args, 1, span)?;
                        let sub = str_arg(self, 0)?;
                        return Ok(Value::bool(s.contains(sub.as_str())));
                    }
                    StrMethod::IndexOf => {
                        self.arity_err("index_of", args, 2, span)?;
                        let sub = str_arg(self, 0)?;
                        let start = self.int_arg("index_of", &args[1], span)?;
                        let ascii = s.ascii_bytes().is_some();
                        let chars = |t: &str| if ascii { t.len() } else { t.chars().count() };
                        let start = if start < 0 {
                            start.saturating_add(chars(s) as i64).max(0)
                        } else {
                            start
                        } as usize;
                        // The byte offset of codepoint `start`; past the end is a miss.
                        let from = if ascii {
                            Some(start).filter(|&b| b <= s.len())
                        } else {
                            s.char_indices().map(|(b, _)| b).chain([s.len()]).nth(start)
                        };
                        let hit = from.and_then(|b| {
                            let at = s[b..].find(sub.as_str())?;
                            Some((start + chars(&s[b..b + at])) as i64)
                        });
                        return Ok(Value::int(hit.unwrap_or(-1)));
                    }
                    StrMethod::Get => {
                        self.arity_err("get", args, 1, span)?;
                        let i = self.int_arg("get", &args[0], span)?;
                        let c = char_at(s, i).ok();
                        let v = c.map(|c| self.alloc_char(c));
                        return Ok(self.alloc_option(v));
                    }
                    StrMethod::ToOrd => {
                        self.arity_err("to_ord", args, 0, span)?;
                        let v = only_char(s).map(|c| Value::int(c as i64));
                        return Ok(self.alloc_option(v));
                    }
                    StrMethod::Upper
                    | StrMethod::Lower
                    | StrMethod::Trim
                    | StrMethod::Error
                    | StrMethod::Split
                    | StrMethod::Chars
                    | StrMethod::Join
                    | StrMethod::Encode
                    | StrMethod::Replace
                    | StrMethod::Repeat
                    | StrMethod::Reversed
                    | StrMethod::PadLeft
                    | StrMethod::PadRight
                    | StrMethod::Count
                    | StrMethod::StripPrefix
                    | StrMethod::StripSuffix
                    | StrMethod::SplitLines
                    | StrMethod::ToInt
                    | StrMethod::ToFloat => {}
                }
                #[cfg(test)]
                super::STR_RECV_CLONED_BYTES.with(|c| c.set(c.get() + s.len()));
                let s = s.to_string();
                match which {
                    StrMethod::Len
                    | StrMethod::StartsWith
                    | StrMethod::EndsWith
                    | StrMethod::Contains
                    | StrMethod::IndexOf
                    | StrMethod::Get
                    | StrMethod::ToOrd => unreachable!("answered under the borrow above"),
                    StrMethod::Upper => {
                        self.arity_err("upper", args, 0, span)?;
                        Ok(self.alloc_str(s.to_uppercase()))
                    }
                    StrMethod::Lower => {
                        self.arity_err("lower", args, 0, span)?;
                        Ok(self.alloc_str(s.to_lowercase()))
                    }
                    StrMethod::Trim => {
                        self.arity_err("trim", args, 0, span)?;
                        Ok(self.alloc_str(s.trim_matches(py_blank).to_string()))
                    }
                    // `str` conforms to `Error`: `error()` returns the string itself. It copies
                    // the receiver's stamped origin onto the fresh string it allocates
                    // (TICKET-045), so a `panic(e.error())` re-raise can still recover it.
                    StrMethod::Error => {
                        self.arity_err("error", args, 0, span)?;
                        let sp = self.heap.err_span(h);
                        let out = self.alloc_str(s.to_string());
                        if let (Some(sp), Some(oh)) = (sp, out.as_obj()) {
                            self.heap.set_err_span(oh, sp);
                        }
                        Ok(out)
                    }
                    StrMethod::Split => {
                        self.arity_err("split", args, 2, span)?;
                        let sep = str_arg(self, 0)?;
                        let maxsplit = self.int_arg("split", &args[1], span)?;
                        // An empty sep faults (Python model): Rust's `split("")` leaks empty edges.
                        // Recoverable.
                        if sep.is_empty() {
                            return Err(self.err("split: sep must not be empty".to_string(), span));
                        }
                        // A negative `maxsplit` is unlimited.
                        let pieces =
                            usize::try_from(maxsplit).map_or(usize::MAX, |m| m.saturating_add(1));
                        let parts: Vec<Value> = s
                            .splitn(pieces, sep.as_str())
                            .map(|p| self.alloc_str(p.to_string()))
                            .collect();
                        Ok(Value::obj(self.heap.alloc(Obj::List(parts.into()))))
                    }
                    StrMethod::Chars => {
                        self.arity_err("chars", args, 0, span)?;
                        let cs: Vec<Value> = s.chars().map(|c| self.alloc_char(c)).collect();
                        Ok(Value::obj(self.heap.alloc(Obj::List(cs.into()))))
                    }
                    // `encode() -> bytes`: UTF-8 encode (str is UTF-8 internally; copy the bytes out
                    // into a new immutable `bytes`). Always succeeds — no fault path. UTF-8 only.
                    StrMethod::Encode => {
                        self.arity_err("encode", args, 0, span)?;
                        let bytes = s.as_bytes().to_vec().into_boxed_slice();
                        Ok(Value::obj(self.heap.alloc(Obj::Bytes(bytes))))
                    }
                    StrMethod::Join => {
                        self.arity_err("join", args, 1, span)?;
                        let Some(lh) = args[0].as_obj() else {
                            return Err(self.err(
                                format!(
                                    "join() expects a list of str, got {}",
                                    self.type_name(args[0])
                                ),
                                span,
                            ));
                        };
                        // One borrow of the list for the whole join (no clone of its words), and the
                        // output is sized once from the parts' lengths, so the buffer never grows.
                        let total = {
                            let Obj::List(items) = self.heap.get(lh) else {
                                return Err(self.err(
                                    format!(
                                        "join() expects a list of str, got {}",
                                        self.type_name(args[0])
                                    ),
                                    span,
                                ));
                            };
                            let mut total = 0usize;
                            let mut bad = None;
                            for item in items.iter() {
                                let Some(ih) = item.as_obj() else {
                                    bad = Some(item);
                                    break;
                                };
                                let Obj::Str(part) = self.heap.get(ih) else {
                                    bad = Some(item);
                                    break;
                                };
                                total += part.len();
                            }
                            if let Some(item) = bad {
                                return Err(self.err(
                                    format!(
                                        "join() expects a list of str, got an element of type {}",
                                        self.type_name(item)
                                    ),
                                    span,
                                ));
                            }
                            total
                        };
                        let Obj::List(items) = self.heap.get(lh) else {
                            unreachable!("join() list was checked above")
                        };
                        let count = items.len();
                        let mut out =
                            String::with_capacity(total + s.len() * count.saturating_sub(1));
                        for (i, item) in items.iter().enumerate() {
                            if i > 0 {
                                out.push_str(&s);
                            }
                            let ih = item.as_obj().expect("join() element was checked above");
                            let Obj::Str(part) = self.heap.get(ih) else {
                                unreachable!("join() element was checked above")
                            };
                            out.push_str(part);
                        }
                        Ok(self.alloc_str(out))
                    }
                    StrMethod::Replace => {
                        self.arity_err("replace", args, 2, span)?;
                        let old = str_arg(self, 0)?;
                        let new = str_arg(self, 1)?;
                        // An empty `old` interleaves `new` between every codepoint and at both
                        // ends, matching CPython 3.14.7 `'abc'.replace('','-')` and Go 1.27
                        // `strings.ReplaceAll("abc", "", "-")`, both `-a-b-c-`. Rust's own
                        // `str::replace` already does this, so no special case is needed.
                        Ok(self.alloc_str(s.replace(old.as_str(), new.as_str())))
                    }
                    StrMethod::Repeat => {
                        self.arity_err("repeat", args, 1, span)?;
                        let n = self.int_arg("repeat", &args[0], span)?;
                        // n <= 0 yields "".
                        if n <= 0 {
                            Ok(self.alloc_str(String::new()))
                        } else {
                            // Guard the allocation: `str::repeat` hard-panics on capacity overflow.
                            // Raise a recoverable fault instead (repo convention for overflow).
                            match s
                                .len()
                                .checked_mul(n as usize)
                                .filter(|&t| t <= isize::MAX as usize)
                            {
                                Some(total) => {
                                    // The byte-size guard passes huge-but-representable totals that
                                    // `str::repeat` would still abort on. Probe allocation
                                    // feasibility with `try_reserve_exact` (uninitialized capacity,
                                    // freed immediately) so an infeasible request is a recoverable
                                    // fault, then fall through to the optimized `str::repeat` — which
                                    // also short-circuits to "" for an empty receiver (`total == 0`)
                                    // instead of looping `n` times.
                                    if !super::alloc_budget::allows(total) {
                                        return Err(self.err(
                                            "string repeat capacity overflow".to_string(),
                                            span,
                                        ));
                                    }
                                    let mut probe = String::new();
                                    if probe.try_reserve_exact(total).is_err() {
                                        return Err(self.err(
                                            "string repeat capacity overflow".to_string(),
                                            span,
                                        ));
                                    }
                                    drop(probe);
                                    Ok(self.alloc_str(s.repeat(n as usize)))
                                }
                                None => {
                                    Err(self
                                        .err("string repeat capacity overflow".to_string(), span))
                                }
                            }
                        }
                    }
                    StrMethod::Reversed => {
                        self.arity_err("reversed", args, 0, span)?;
                        Ok(self.alloc_str(s.chars().rev().collect::<String>()))
                    }
                    // `pad_right` is the mirror (CPython `str.ljust`): same guards, fill after `s`.
                    StrMethod::PadLeft | StrMethod::PadRight => {
                        let name = method;
                        self.arity_err(name, args, 2, span)?;
                        let width = self.int_arg(name, &args[0], span)?;
                        let fill = str_arg(self, 1)?;
                        // An empty `fill` can never reach `width` — the old prepend loop spun
                        // forever. Fault EAGERLY (before the width check) so the diagnostic does
                        // not depend on whether padding was actually needed.
                        if fill.is_empty() {
                            return Err(self.err(format!("{name}: fill must not be empty"), span));
                        }
                        // Pad to `width` CODEPOINTS; never shrinks (a `width` at or below
                        // the current length — including `i64::MIN` — returns `s` unchanged). The
                        // early-out comes BEFORE the subtraction, so `need` can never overflow i64
                        // (a `width - len` on a negative `width` would panic in debug and wrap in
                        // release) nor wrap into a colossal `take` at the `as usize` cast.
                        let len = s.chars().count() as i64;
                        if width <= len {
                            return Ok(self.alloc_str(s));
                        }
                        let need = (width - len) as usize;
                        // Guard the allocation the same way `repeat` does — a huge `width` must be
                        // a recoverable fault, not an OOM/abort. Size the pad in BYTES EXACTLY:
                        // whole cycles of `fill` plus the byte length of its first `rem` chars (an
                        // over-estimate would spuriously fault a pad that actually fits).
                        let fill_cp = fill.chars().count(); // non-zero (empty `fill` rejected above)
                        let rem: usize =
                            fill.chars().take(need % fill_cp).map(char::len_utf8).sum();
                        match (need / fill_cp)
                            .checked_mul(fill.len())
                            .and_then(|pad| pad.checked_add(rem))
                            .and_then(|pad| pad.checked_add(s.len()))
                            .filter(|&t| t <= isize::MAX as usize)
                        {
                            Some(total) => {
                                if !super::alloc_budget::allows(total) {
                                    return Err(
                                        self.err("string pad capacity overflow".to_string(), span)
                                    );
                                }
                                let mut out = String::new();
                                if out.try_reserve_exact(total).is_err() {
                                    return Err(
                                        self.err("string pad capacity overflow".to_string(), span)
                                    );
                                }
                                // The fill is a repeating cycle TRUNCATED to fit, so the result is
                                // EXACTLY `width` codepoints (`"a".pad_left(4, "xy")` -> `"xyxa"`).
                                if name == "pad_left" {
                                    out.extend(fill.chars().cycle().take(need));
                                    out.push_str(&s);
                                } else {
                                    out.push_str(&s);
                                    out.extend(fill.chars().cycle().take(need));
                                }
                                Ok(self.alloc_str(out))
                            }
                            None => Err(self.err("string pad capacity overflow".to_string(), span)),
                        }
                    }
                    StrMethod::Count => {
                        self.arity_err("count", args, 1, span)?;
                        let sub = str_arg(self, 0)?;
                        // Python / Go: empty -> codepoint-len + 1; otherwise
                        // non-overlapping count.
                        if sub.is_empty() {
                            Ok(Value::int(s.chars().count() as i64 + 1))
                        } else {
                            Ok(Value::int(s.matches(sub.as_str()).count() as i64))
                        }
                    }
                    StrMethod::StripPrefix => {
                        self.arity_err("strip_prefix", args, 1, span)?;
                        let p = str_arg(self, 0)?;
                        let out = s.strip_prefix(p.as_str()).unwrap_or(&s).to_string();
                        Ok(self.alloc_str(out))
                    }
                    StrMethod::StripSuffix => {
                        self.arity_err("strip_suffix", args, 1, span)?;
                        let p = str_arg(self, 0)?;
                        let out = s.strip_suffix(p.as_str()).unwrap_or(&s).to_string();
                        Ok(self.alloc_str(out))
                    }
                    StrMethod::SplitLines => {
                        self.arity_err("split_lines", args, 0, span)?;
                        // Splits on "\r\n", "\n" or a lone "\r" — the same three terminators
                        // `io::Reader::read_line`/`.lines()` recognize (src/native/mod.rs). A
                        // trailing terminator yields no final empty piece (matches CPython's
                        // `str.splitlines()`), so a plain "\n"-only input drops the historical
                        // trailing `""` too.
                        let mut lines: Vec<String> = Vec::new();
                        let mut cur = String::new();
                        let mut it = s.chars().peekable();
                        while let Some(c) = it.next() {
                            match c {
                                '\r' => {
                                    if it.peek() == Some(&'\n') {
                                        it.next();
                                    }
                                    lines.push(std::mem::take(&mut cur));
                                }
                                '\n' => {
                                    lines.push(std::mem::take(&mut cur));
                                }
                                _ => cur.push(c),
                            }
                        }
                        if !cur.is_empty() {
                            lines.push(cur);
                        }
                        let parts: Vec<Value> =
                            lines.into_iter().map(|p| self.alloc_str(p)).collect();
                        Ok(Value::obj(self.heap.alloc(Obj::List(parts.into()))))
                    }
                    // `to_int() -> int!` / `to_float() -> float!` (trims like Python `int()` /
                    // `float()`): the error starts with the method name and names the cause.
                    StrMethod::ToInt => {
                        self.arity_err("to_int", args, 0, span)?;
                        match parse_i64_pep515(s.trim()) {
                            Ok(n) => {
                                let nv = self.make_int(n);
                                Ok(self.alloc_enum("Result", "Ok", &[nv]))
                            }
                            Err(IntParseErr::Overflow) => {
                                let msg = self
                                    .alloc_str(format!("to_int: '{s}' is out of range for int"));
                                Ok(self.alloc_enum("Result", "Err", &[msg]))
                            }
                            Err(IntParseErr::Malformed) => {
                                let msg =
                                    self.alloc_str(format!("to_int: cannot parse '{s}' as int"));
                                Ok(self.alloc_enum("Result", "Err", &[msg]))
                            }
                        }
                    }
                    StrMethod::ToFloat => {
                        self.arity_err("to_float", args, 0, span)?;
                        match strip_num_underscores(s.trim()).and_then(|t| t.parse::<f64>().ok()) {
                            Some(f) => {
                                let fv = self.box_float(f);
                                Ok(self.alloc_enum("Result", "Ok", &[fv]))
                            }
                            None => {
                                let msg = self
                                    .alloc_str(format!("to_float: cannot parse '{s}' as float"));
                                Ok(self.alloc_enum("Result", "Err", &[msg]))
                            }
                        }
                    }
                }
            }
            Obj::List(items) => {
                let NativeArm::List(which) = arm else {
                    unreachable!("the list row holds list methods")
                };
                match which {
                    ListMethod::Len => {
                        self.arity_err("len", args, 0, span)?;
                        Ok(Value::int(items.len() as i64))
                    }
                    ListMethod::Push => {
                        self.arity_err("push", args, 1, span)?;
                        let v = args[0];
                        let heap = self.heap.write(h);
                        let Obj::List(items) = heap.get(h) else {
                            unreachable!()
                        };
                        items.push(heap, v);
                        Ok(Value::nil())
                    }
                    ListMethod::Pop => {
                        self.arity_err("pop", args, 0, span)?;
                        let Obj::List(items) = self.heap.write(h).get(h) else {
                            unreachable!()
                        };
                        let popped = items.pop();
                        // M19 lever #2 — route through `alloc_enum` so the dense `variant_id` is stamped
                        // (replacing the two ad-hoc per-instance `Box<str>` builds).
                        Ok(match popped {
                            Some(v) => self.alloc_enum("Option", "Some", &[v]),
                            None => self.alloc_enum("Option", "None", &[]),
                        })
                    }
                    ListMethod::Reverse => {
                        self.arity_err("reverse", args, 0, span)?;
                        let heap = self.heap.write(h);
                        let Obj::List(items) = heap.get(h) else {
                            unreachable!()
                        };
                        let mut elems = items.to_vec();
                        elems.reverse();
                        items.replace(heap, &elems);
                        Ok(Value::nil())
                    }
                    ListMethod::Sort => {
                        // In place, ascending. Checker guarantees a homogeneous orderable element type.
                        // A list whose order calls user code (structs / enums / tuples / lists) runs
                        // the merge of `list_compare_method`. Primitives use the faster `value_order`.
                        // Str elements live on the heap, so `value_order` needs `&self.heap` — clone
                        // the elements out, sort (no alloc/closure → no GC for the primitive path),
                        // then write back.
                        if self.list_compare_method(
                            h,
                            CmpMethod::of(which).expect("a comparator method"),
                            args,
                            span,
                        )? {
                            return Ok(self.pop());
                        }
                        let Obj::List(items) = self.heap.get(h) else {
                            unreachable!()
                        };
                        let mut elems = items.to_vec();
                        elems.sort_by(|a, b| self.value_order(*a, *b));
                        let heap = self.heap.write(h);
                        let Obj::List(items) = heap.get(h) else {
                            unreachable!()
                        };
                        items.replace(heap, &elems);
                        Ok(Value::nil())
                    }
                    ListMethod::Concat => {
                        self.arity_err("concat", args, 1, span)?;
                        let mut out = items.to_vec();
                        out.extend(self.expect_list_obj("concat", args[0], span)?);
                        // `out` is fully built and moved into the new Obj before any GC can run.
                        Ok(Value::obj(self.heap.alloc(Obj::List(out.into()))))
                    }
                    ListMethod::Extend => {
                        self.arity_err("extend", args, 1, span)?;
                        // Snapshot the other side first so `xs.extend(xs)` (self-extend) terminates.
                        let appended = self.expect_list_obj("extend", args[0], span)?;
                        let heap = self.heap.write(h);
                        let Obj::List(items) = heap.get(h) else {
                            unreachable!()
                        };
                        items.extend_from_slice(heap, &appended);
                        Ok(Value::nil())
                    }
                    ListMethod::Sum => {
                        // A one-argument call carries the CHECKER's seed: a bare `0.0` for a plain
                        // `List[float]` (a user cannot spell `.sum(x)` — the harvested sig takes no
                        // parameters). Its VALUE is the empty list's own answer and only has to force
                        // the fold below into its float arm.
                        let seed_is_float = if args.len() == 1 {
                            debug_assert!(args[0].is_float());
                            true
                        } else {
                            self.arity_err("sum", args, 0, span)?;
                            false
                        };
                        // Clone out so `make_int`/`box_float` (which mutate the heap) don't collide with
                        // the `items` heap borrow.
                        let elems = items.to_vec();
                        let any_float = seed_is_float || elems.iter().any(|v| v.is_float());
                        if any_float {
                            // CPython 3.12+ `sum`: Neumaier-compensated, ints included. A non-finite
                            // compensation is dropped so an overflowing `hi` stays `inf`, never `nan`.
                            let (mut hi, mut lo) = (0.0_f64, 0.0_f64);
                            for &v in &elems {
                                let x = if v.is_float() {
                                    self.float_of(v)
                                } else if let Some(n) = self.int_val(v) {
                                    n as f64
                                } else {
                                    return Err(self.err(format!("sum() expects a numeric list, got an element of type {}", self.type_name(v)), span));
                                };
                                let t = hi + x;
                                if hi.abs() >= x.abs() {
                                    lo += (hi - t) + x;
                                } else {
                                    lo += (x - t) + hi;
                                }
                                hi = t;
                            }
                            let r = if lo != 0.0 && lo.is_finite() {
                                hi + lo
                            } else {
                                hi
                            };
                            Ok(self.box_float(r))
                        } else {
                            let mut acc = 0_i64;
                            for &v in &elems {
                                if let Some(n) = self.int_val(v) {
                                    acc = self.int_op(BinaryOp::Add, acc, n, span)?;
                                } else {
                                    return Err(self.err(format!("sum() expects a numeric list, got an element of type {}", self.type_name(v)), span));
                                }
                            }
                            Ok(self.make_int(acc))
                        }
                    }
                    ListMethod::First | ListMethod::Last => {
                        self.arity_err(method, args, 0, span)?;
                        let Obj::List(items) = self.heap.get(h) else {
                            unreachable!()
                        };
                        let picked = if which == ListMethod::First {
                            items.try_get(0)
                        } else {
                            items.len().checked_sub(1).and_then(|i| items.try_get(i))
                        };
                        Ok(match picked {
                            Some(v) => self.alloc_enum("Option", "Some", &[v]),
                            None => self.alloc_enum("Option", "None", &[]),
                        })
                    }
                    ListMethod::Get => {
                        self.arity_err("get", args, 1, span)?;
                        let i = self.int_arg("get", &args[0], span)?;
                        let Obj::List(items) = self.heap.get(h) else {
                            unreachable!()
                        };
                        let v = list_at(items, i).ok();
                        Ok(self.alloc_option(v))
                    }
                    ListMethod::Set => {
                        self.arity_err("set", args, 2, span)?;
                        let i = self.int_arg("set", &args[0], span)?;
                        let Obj::List(items) = self.heap.write(h).get(h) else {
                            unreachable!()
                        };
                        Ok(Value::bool(list_put(items, i, args[1]).is_ok()))
                    }
                    ListMethod::Repeat => {
                        self.arity_err("repeat", args, 1, span)?;
                        let n = self.int_arg("repeat", &args[0], span)?;
                        self.list_repeat(h, n, span)
                    }
                    ListMethod::Reversed => {
                        // A NEW list (clone then reverse) — never mutate the receiver (that is `reverse`).
                        self.arity_err("reversed", args, 0, span)?;
                        let Obj::List(items) = self.heap.get(h) else {
                            unreachable!()
                        };
                        let mut out = items.to_vec();
                        out.reverse();
                        Ok(Value::obj(self.heap.alloc(Obj::List(out.into()))))
                    }
                    // `do_method_call` runs these before it gets here; a direct caller runs the
                    // same loop nested.
                    ListMethod::Map
                    | ListMethod::Filter
                    | ListMethod::Fold
                    | ListMethod::TakeWhile
                    | ListMethod::DropWhile
                    | ListMethod::Count
                    | ListMethod::Position
                    | ListMethod::SortByKey
                    | ListMethod::MinBy
                    | ListMethod::MaxBy => {
                        let kind = HofKind::of(which).expect("a list HOF");
                        self.list_hof(h, kind, args.to_vec(), false, span)?;
                        Ok(self.pop())
                    }
                    ListMethod::SortBy => {
                        self.list_compare_method(
                            h,
                            CmpMethod::of(which).expect("a comparator method"),
                            args,
                            span,
                        )?;
                        Ok(self.pop())
                    }
                    ListMethod::Copy => {
                        // TICKET-160 — a NEW list holding the SAME element handles: shallow, Python list.copy().
                        self.arity_err("copy", args, 0, span)?;
                        let Obj::List(items) = self.heap.get(h) else {
                            unreachable!()
                        };
                        let out = items.clone();
                        Ok(Value::obj(self.heap.alloc(Obj::List(out))))
                    }
                    ListMethod::Insert => {
                        // Python-clamp: i>len appends, negatives are len-relative and clamp to 0. Never faults.
                        self.arity_err("insert", args, 2, span)?;
                        let Some(i) = self.int_val(args[0]) else {
                            unreachable!()
                        };
                        let x = args[1];
                        let heap = self.heap.write(h);
                        let Obj::List(items) = heap.get(h) else {
                            unreachable!()
                        };
                        let len = items.len() as i64;
                        let idx = if i < 0 { (i + len).max(0) } else { i.min(len) } as usize;
                        items.insert(heap, idx, x);
                        Ok(Value::nil())
                    }
                    ListMethod::Remove | ListMethod::TryRemove => {
                        // Returns the removed element; the `xs[i]` negative-index rule. A true OOB
                        // faults in `remove` and gives `None` in `try_remove`.
                        self.arity_err(method, args, 1, span)?;
                        let Some(i) = self.int_val(args[0]) else {
                            unreachable!()
                        };
                        let Obj::List(items) = self.heap.write(h).get(h) else {
                            unreachable!()
                        };
                        let len = items.len();
                        // M3.0a — `remove` checks `idx` against its own snapshot: another thread
                        // can shrink the list after `len` was read.
                        let v = crate::slice::norm_index(i, len).and_then(|idx| items.remove(idx));
                        if which == ListMethod::TryRemove {
                            return Ok(self.alloc_option(v));
                        }
                        v.ok_or_else(|| self.bad_index(i, len, span))
                    }
                    // `do_method_call` runs these before it gets here; a direct caller runs the
                    // same scan nested.
                    ListMethod::Min | ListMethod::Max => {
                        self.list_compare_method(
                            h,
                            CmpMethod::of(which).expect("a comparator method"),
                            args,
                            span,
                        )?;
                        Ok(self.pop())
                    }
                    // `do_method_call` runs these before it gets here; a direct caller runs the
                    // same scan with a nested element `eq`. unique/dedup build a NEW list, never
                    // mutating the receiver.
                    ListMethod::Contains
                    | ListMethod::IndexOf
                    | ListMethod::Unique
                    | ListMethod::Dedup => {
                        let kind = Scan::of(which).expect("a list scan");
                        self.list_scan(h, kind, args, false, span)?;
                        Ok(self.pop())
                    }
                    // chunk/windows build a `List[List[T]]`. Each inner-list alloc may GC, so the outer
                    // list is ROOTED on the operand stack and every inner handle is pushed into it
                    // IMMEDIATELY after allocation (no intervening alloc), keeping prior inners reachable.
                    ListMethod::Chunk | ListMethod::Windows => {
                        self.arity_err(method, args, 1, span)?;
                        let Some(n) = self.int_val(args[0]) else {
                            unreachable!()
                        };
                        if n <= 0 {
                            let what = if which == ListMethod::Chunk {
                                "chunk"
                            } else {
                                "window"
                            };
                            return Err(
                                self.err(format!("{what} size must be positive, got {n}"), span)
                            );
                        }
                        let n = n as usize;
                        let Obj::List(items) = self.heap.get(h) else {
                            unreachable!()
                        };
                        let items = items.to_vec();
                        let len = items.len();
                        let outer = self.heap.alloc(Obj::List(RVec::new()));
                        self.push(Value::obj(outer)); // ROOT the outer list across inner allocs
                        if which == ListMethod::Chunk {
                            let mut start = 0;
                            while start < len {
                                let end = (start + n).min(len);
                                let inner = self
                                    .heap
                                    .alloc(Obj::List(RVec::from_slice(&items[start..end])));
                                let heap = self.heap.write(outer);
                                if let Obj::List(o) = heap.get(outer) {
                                    o.push(heap, Value::obj(inner));
                                }
                                start = end;
                            }
                        } else if n <= len {
                            // windows: `n > len` → no windows → empty outer list (loop skipped).
                            for start in 0..=len - n {
                                let inner = self
                                    .heap
                                    .alloc(Obj::List(RVec::from_slice(&items[start..start + n])));
                                let heap = self.heap.write(outer);
                                if let Obj::List(o) = heap.get(outer) {
                                    o.push(heap, Value::obj(inner));
                                }
                            }
                        }
                        self.pop(); // unroot outer
                        Ok(Value::obj(outer))
                    }
                }
            }
            Obj::Map(m) => {
                let NativeArm::Map(which) = arm else {
                    unreachable!("the map row holds map methods")
                };
                match which {
                    MapMethod::Len => {
                        self.arity_err("len", args, 0, span)?;
                        Ok(Value::int(m.entries.len() as i64))
                    }
                    MapMethod::Contains => {
                        self.arity_err("contains", args, 1, span)?;
                        let key = args[0];
                        let hk = self.hash_key_rooted(key, &[Value::obj(h), key], span)?;
                        let found = self.map_probe(h, hk, key, span)?.is_some();
                        Ok(Value::bool(found))
                    }
                    MapMethod::Get => {
                        self.arity_err("get", args, 1, span)?;
                        let key = args[0];
                        let hk = self.hash_key_rooted(key, &[Value::obj(h), key], span)?;
                        match self.map_lookup(h, hk, key, span)? {
                            Some(v) => Ok(self.alloc_enum("Option", "Some", &[v])),
                            None => Ok(self.alloc_enum("Option", "None", &[])),
                        }
                    }
                    MapMethod::Keys => {
                        self.arity_err("keys", args, 0, span)?;
                        let keys: Vec<Value> = m.entries.iter().map(|(_, k, _)| k).collect();
                        Ok(Value::obj(self.heap.alloc(Obj::List(keys.into()))))
                    }
                    MapMethod::Values => {
                        self.arity_err("values", args, 0, span)?;
                        let vals: Vec<Value> = m.entries.iter().map(|(_, _, v)| v).collect();
                        Ok(Value::obj(self.heap.alloc(Obj::List(vals.into()))))
                    }
                    MapMethod::Items => {
                        // TICKET-160 — one (k, v) tuple per entry in m.entries order, the SAME order keys() reads,
                        // so Map(m.items()) == m. Heap::alloc never collects, so the tuples need no rooting
                        // before the list alloc.
                        self.arity_err("items", args, 0, span)?;
                        let out = self.map_pairs(h);
                        Ok(Value::obj(self.heap.alloc(Obj::List(out.into()))))
                    }
                    MapMethod::Copy => {
                        // TICKET-160 — shallow in the VALUES (Python dict.copy()); each struct/enum KEY is
                        // snapshotted exactly as merge() does (Go value-key model), so a key reached through the
                        // copy never aliases the original's. snapshot_key is pure alloc: no rooting.
                        self.arity_err("copy", args, 0, span)?;
                        let mut out = m.entries.to_vec();
                        for e in &mut out {
                            e.1 = self.snapshot_key(e.1);
                        }
                        Ok(Value::obj(
                            self.heap.alloc(Obj::Map(MapData::from_entries(out))),
                        ))
                    }
                    MapMethod::Remove => {
                        self.arity_err("remove", args, 1, span)?;
                        let key = args[0];
                        let hk = self.hash_key_rooted(key, &[Value::obj(h), key], span)?;
                        let pos = self.map_probe(h, hk, key, span)?;
                        match pos {
                            Some(i) => {
                                let heap = self.heap.write(h);
                                let Obj::Map(m) = heap.get(h) else {
                                    unreachable!()
                                };
                                // M3.0a — `None`: another thread removed the entry after the
                                // probe, a miss.
                                match m.remove_at(heap, i) {
                                    Some((_, _, v)) => Ok(self.alloc_enum("Option", "Some", &[v])),
                                    None => Ok(self.alloc_enum("Option", "None", &[])),
                                }
                            }
                            None => Ok(self.alloc_enum("Option", "None", &[])),
                        }
                    }
                    MapMethod::Insert => {
                        self.arity_err("insert", args, 2, span)?;
                        let (key, val) = (args[0], args[1]);
                        let hk = self.hash_key_rooted(key, &[Value::obj(h), key, val], span)?;
                        match self.map_upsert_in_heap(h, hk, key, val, span)? {
                            Some(old) => Ok(self.alloc_enum("Option", "Some", &[old])),
                            None => Ok(self.alloc_enum("Option", "None", &[])),
                        }
                    }
                    MapMethod::Merge | MapMethod::Update => {
                        self.arity_err(method, args, 1, span)?;
                        // Snapshot the incoming entries (with their cached hashes — engine-wide
                        // consistent, so reuse is sound) first; handles `m.merge(m)`/`m.update(m)`.
                        let incoming = match args[0].as_obj().map(|oh| self.heap.get(oh)) {
                            Some(Obj::Map(o)) => o.entries.to_vec(),
                            _ => {
                                return Err(self.err(
                                    format!(
                                        "{method}() expects a map argument, got {}",
                                        self.type_name(args[0])
                                    ),
                                    span,
                                ));
                            }
                        };
                        if which == MapMethod::Merge {
                            // Build the result fresh, snapshotting EVERY struct/enum key (Go
                            // value-key model) so the new map aliases neither the receiver's nor the
                            // argument's stored keys — `m.clone()` would carry the receiver's key handles
                            // by reference. The receiver's own keys are already unique, so they need no
                            // dedup; the argument's entries upsert (last-wins). `snapshot_key` is pure
                            // alloc (no GC), so the local `out`'s contents stay valid across it.
                            let mine = match self.heap.get(h).as_map() {
                                Some(m) => m.entries.to_vec(),
                                None => unreachable!(),
                            };
                            // Root BOTH source maps AND the entries of the two Rust-local snapshots:
                            // `out` holds values reachable only from `mine`/`incoming`, and a
                            // re-entrant user `eq` can empty the source maps mid-walk, orphaning
                            // every entry still to be read. Rooting the containers alone is not
                            // enough (the same defect `set_op` fixed for set algebra).
                            let mut roots: Vec<Value> = vec![Value::obj(h), args[0]];
                            if self.eq_may_reenter() {
                                roots.extend(mine.iter().flat_map(|entry| [entry.1, entry.2]));
                                roots.extend(incoming.iter().flat_map(|entry| [entry.1, entry.2]));
                            }
                            let out = self.with_roots(&roots, |vm| {
                                let out = MapData::default();
                                for (hk, key, val) in mine {
                                    // A snapshot key is a FRESH object reachable only from the local
                                    // `out`, so root it on the operand stack too (`with_roots` truncates
                                    // back past these on the way out).
                                    let key = vm.snapshot_key(key);
                                    vm.push(key);
                                    out.push(&vm.heap, hk, key, val);
                                }
                                for (hk, key, val) in incoming {
                                    let pos =
                                        vm.map_slot(&out.entries, out.candidates(hk), key, span)?;
                                    if pos.and_then(|i| out.set_value(i, val)).is_none() {
                                        let key = vm.snapshot_key(key);
                                        vm.push(key);
                                        out.push(&vm.heap, hk, key, val);
                                    }
                                }
                                Ok(out)
                            })?;
                            Ok(Value::obj(self.heap.alloc(Obj::Map(out))))
                        } else {
                            // Root both maps AND the not-yet-upserted tail of `incoming` for the
                            // WHOLE loop: it is a Rust local reachable only through the argument
                            // map, which a re-entrant user `eq` can empty.
                            let mut roots: Vec<Value> = vec![Value::obj(h), args[0]];
                            if self.eq_may_reenter() {
                                roots.extend(incoming.iter().flat_map(|entry| [entry.1, entry.2]));
                            }
                            self.with_roots(&roots, |vm| {
                                for (hk, key, val) in incoming {
                                    let _replaced = vm.map_upsert_in_heap(h, hk, key, val, span)?;
                                }
                                Ok(())
                            })?;
                            Ok(Value::nil())
                        }
                    }
                }
            }
            Obj::Set(s) => {
                let NativeArm::Set(which) = arm else {
                    unreachable!("the set row holds set methods")
                };
                match which {
                    SetMethod::Len => {
                        self.arity_err("len", args, 0, span)?;
                        Ok(Value::int(s.entries.len() as i64))
                    }
                    SetMethod::Contains => {
                        self.arity_err("contains", args, 1, span)?;
                        let x = args[0];
                        let hx = self.hash_key_rooted(x, &[Value::obj(h), x], span)?;
                        Ok(Value::bool(self.set_probe(h, hx, x, span)?.is_some()))
                    }
                    SetMethod::Insert => {
                        self.arity_err("insert", args, 1, span)?;
                        let x = args[0];
                        let hx = self.hash_key_rooted(x, &[Value::obj(h), x], span)?;
                        let present = self.set_probe(h, hx, x, span)?.is_some();
                        if !present {
                            // Snapshot a struct/enum element on insert (Go value-key model) so a
                            // later mutation of the caller's live value can't corrupt the set. Pure alloc
                            // (no GC), so no rooting needed before the immediately-following push.
                            let x = self.snapshot_key(x);
                            let heap = self.heap.write(h);
                            let Obj::Set(s) = heap.get(h) else {
                                unreachable!()
                            };
                            s.push(heap, hx, x);
                        }
                        Ok(Value::bool(!present))
                    }
                    SetMethod::Remove => {
                        self.arity_err("remove", args, 1, span)?;
                        let x = args[0];
                        let hx = self.hash_key_rooted(x, &[Value::obj(h), x], span)?;
                        let pos = self.set_probe(h, hx, x, span)?;
                        match pos {
                            Some(i) => {
                                let heap = self.heap.write(h);
                                let Obj::Set(s) = heap.get(h) else {
                                    unreachable!()
                                };
                                // M3.0a — `None` is a miss (see `MapMethod::Remove`).
                                Ok(Value::bool(s.remove_at(heap, i).is_some()))
                            }
                            None => Ok(Value::bool(false)),
                        }
                    }
                    SetMethod::Union | SetMethod::Intersection | SetMethod::Difference => {
                        self.arity_err(method, args, 1, span)?;
                        // Both operands already carry per-element cached hashes, so set algebra needs no
                        // re-hashing — purely build a fresh hash set, deduping and membership-testing via
                        // the cached hashes confirmed by `elem_equal` (which since M23 may dispatch a user
                        // `eq` and re-enter the VM). Root the ELEMENTS of both Rust-local snapshots, not
                        // just the two source sets: an `eq` that empties a source orphans every element
                        // still to be compared (the `set_op` discipline, `arith.rs`).
                        let mine = match self.heap.get(h).as_set() {
                            Some(s) => s.entries.to_vec(),
                            None => unreachable!(),
                        };
                        let other = self.set_arg(args[0], method, span)?;
                        let add = |vm: &mut Vm,
                                   set: &SetData,
                                   he: u64,
                                   e: Value|
                         -> Result<(), RuntimeError> {
                            if vm
                                .set_slot(&set.entries, set.candidates(he), e, span)?
                                .is_none()
                            {
                                set.push(&vm.heap, he, e);
                            }
                            Ok(())
                        };
                        let mut roots: Vec<Value> = vec![Value::obj(h), args[0]];
                        if self.eq_may_reenter() {
                            roots.extend(mine.iter().map(|entry| entry.1));
                            roots.extend(other.entries.iter().map(|entry| entry.1));
                        }
                        let out = self.with_roots(&roots, |vm| {
                            let out = SetData::default();
                            // This arm serves exactly Union, Intersection and Difference.
                            if which == SetMethod::Union {
                                for (he, e) in mine.iter().copied().chain(other.entries.iter()) {
                                    add(vm, &out, he, e)?;
                                }
                            } else {
                                // intersection keeps mine's elements present in other; difference drops them.
                                let keep_when_present = which == SetMethod::Intersection;
                                for (he, e) in &mine {
                                    let in_other = vm
                                        .set_slot(&other.entries, other.candidates(*he), *e, span)?
                                        .is_some();
                                    if in_other == keep_when_present {
                                        add(vm, &out, *he, *e)?;
                                    }
                                }
                            }
                            Ok(out)
                        })?;
                        Ok(Value::obj(self.heap.alloc(Obj::Set(out))))
                    }
                    SetMethod::Copy => {
                        // TICKET-160 — insertion order kept; each struct/enum element snapshotted as Set.insert does.
                        self.arity_err("copy", args, 0, span)?;
                        let mut out = s.entries.to_vec();
                        for e in &mut out {
                            e.1 = self.snapshot_key(e.1);
                        }
                        Ok(Value::obj(
                            self.heap.alloc(Obj::Set(SetData::from_entries(out))),
                        ))
                    }
                }
            }
            Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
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
                unreachable!("core_method dispatched a non-str/list/map/set receiver")
            }
        }
    }

    /// Built-in methods on a `bytearray` receiver (`h` is the heap handle): `len`, `push(int 0..=255)`,
    /// `pop() -> Option[int]`, `extend(bytes|bytearray|List[int])`. Mirrors the checker's file-backed
    /// `native struct bytearray` method table in `std/prelude.chz` (the retired `bytearray_method_sig`) —
    /// keep them in lockstep.
    /// Mutators write IN PLACE through the heap slot (`Heap::write`), exactly like the `list` methods, so a
    /// second binding to the same `bytearray` observes the change.
    pub(super) fn bytearray_method(
        &mut self,
        h: GcRef,
        which: BytearrayMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match which {
            BytearrayMethod::Len => {
                self.arity_err("len", args, 0, span)?;
                let Obj::ByteArray(b) = self.heap.get(h) else {
                    unreachable!()
                };
                Ok(Value::int(b.len() as i64))
            }
            BytearrayMethod::Push => {
                self.arity_err("push", args, 1, span)?;
                let byte = match self.int_val(args[0]) {
                    Some(n) if (0..=255).contains(&n) => n as u8,
                    Some(n) => {
                        return Err(self.err(
                            format!("byte value {n} out of range (must be 0..=255)"),
                            span,
                        ));
                    }
                    None => {
                        return Err(self.err(
                            format!("push() expects an int, got {}", self.type_name(args[0])),
                            span,
                        ));
                    }
                };
                let heap = self.heap.write(h);
                let Obj::ByteArray(b) = heap.get(h) else {
                    unreachable!()
                };
                b.push(heap, byte);
                Ok(Value::nil())
            }
            BytearrayMethod::Pop => {
                self.arity_err("pop", args, 0, span)?;
                let Obj::ByteArray(b) = self.heap.write(h).get(h) else {
                    unreachable!()
                };
                let popped = b.pop();
                Ok(match popped {
                    Some(x) => self.alloc_enum("Option", "Some", &[Value::int(x as i64)]),
                    None => self.alloc_enum("Option", "None", &[]),
                })
            }
            BytearrayMethod::Get => {
                self.arity_err("get", args, 1, span)?;
                let i = self.int_arg("get", &args[0], span)?;
                let Obj::ByteArray(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let v = bytearray_at(b, i).ok().map(Value::int);
                Ok(self.alloc_option(v))
            }
            BytearrayMethod::Set => {
                self.arity_err("set", args, 2, span)?;
                let i = self.int_arg("set", &args[0], span)?;
                let Ok(byte) = u8::try_from(self.int_arg("set", &args[1], span)?) else {
                    return Ok(Value::bool(false));
                };
                let Obj::ByteArray(b) = self.heap.write(h).get(h) else {
                    unreachable!()
                };
                Ok(Value::bool(bytearray_put(b, i, byte).is_ok()))
            }
            BytearrayMethod::Extend => {
                self.arity_err("extend", args, 1, span)?;
                // Snapshot the other side first (so `ba.extend(ba)` terminates) — also validates
                // ints 0..=255 / element types up front, mirroring the constructor.
                let appended = self.collect_bytes_arg("extend", args[0], span)?;
                let heap = self.heap.write(h);
                let Obj::ByteArray(b) = heap.get(h) else {
                    unreachable!()
                };
                b.extend_from_slice(heap, &appended);
                Ok(Value::nil())
            }
            // `decode() -> str!`: UTF-8 decode the current buffer (the same `decode_utf8` as `bytes`).
            BytearrayMethod::Decode => {
                self.arity_err("decode", args, 0, span)?;
                let Obj::ByteArray(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let bytes = b.to_vec();
                Ok(self.decode_utf8(&bytes))
            }
            // `reverse() -> None` reverses in place, `reversed() -> bytearray` returns a NEW buffer
            // (Python `bytearray.reverse()`, `bytearray(reversed(b))`).
            BytearrayMethod::Reverse => {
                self.arity_err("reverse", args, 0, span)?;
                let heap = self.heap.write(h);
                let Obj::ByteArray(b) = heap.get(h) else {
                    unreachable!()
                };
                let mut bytes = b.to_vec();
                bytes.reverse();
                b.replace(heap, &bytes);
                Ok(Value::nil())
            }
            BytearrayMethod::Reversed => {
                self.arity_err("reversed", args, 0, span)?;
                let Obj::ByteArray(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let mut dup = b.to_vec();
                dup.reverse();
                Ok(Value::obj(self.heap.alloc(Obj::ByteArray(dup.into()))))
            }
            // `copy() -> bytearray`: a new buffer with the same bytes (Python `bytearray.copy()`).
            BytearrayMethod::Copy => {
                self.arity_err("copy", args, 0, span)?;
                let Obj::ByteArray(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let dup = b.clone();
                Ok(Value::obj(self.heap.alloc(Obj::ByteArray(dup))))
            }
        }
    }

    /// `bytes` methods (immutable byte sequence). The `native struct bytes` decls in
    /// `std/prelude.chz` own the table; `BytesMethod` is generated from them.
    pub(super) fn bytes_method(
        &mut self,
        h: GcRef,
        which: BytesMethod,
        args: &[Value],
        span: Span,
    ) -> Result<Value, RuntimeError> {
        match which {
            BytesMethod::Decode => {
                self.arity_err("decode", args, 0, span)?;
                let Obj::Bytes(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let bytes = b.clone();
                Ok(self.decode_utf8(&bytes))
            }
            // W7-8 `decode_lossy() -> str`: UTF-8 decode with each maximal invalid subsequence
            // replaced by U+FFFD (Python's `b.decode(errors="replace")`, Rust's
            // `String::from_utf8_lossy`). NEVER faults — it is the DISPLAY twin of `decode()`, and it
            // is what `path.Path.str()` (a `Stringable`, which cannot fail) is built on.
            BytesMethod::DecodeLossy => {
                self.arity_err("decode_lossy", args, 0, span)?;
                let Obj::Bytes(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let s = String::from_utf8_lossy(b).into_owned();
                Ok(self.alloc_str(s))
            }
            BytesMethod::Len => {
                self.arity_err("len", args, 0, span)?;
                let Obj::Bytes(b) = self.heap.get(h) else {
                    unreachable!()
                };
                Ok(Value::int(b.len() as i64))
            }
            BytesMethod::Get => {
                self.arity_err("get", args, 1, span)?;
                let i = self.int_arg("get", &args[0], span)?;
                let Obj::Bytes(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let v = byte_at(b, i).ok().map(Value::int);
                Ok(self.alloc_option(v))
            }
            // A NEW `bytes` with the bytes in reverse order.
            BytesMethod::Reversed => {
                self.arity_err("reversed", args, 0, span)?;
                let Obj::Bytes(b) = self.heap.get(h) else {
                    unreachable!()
                };
                let out: Box<[u8]> = b.iter().rev().copied().collect();
                Ok(Value::obj(self.heap.alloc(Obj::Bytes(out))))
            }
        }
    }

    /// UTF-8 decode a byte slice: `?str`, or `!text` that names the first bad byte (its index is
    /// Rust's `Utf8Error::valid_up_to`). A sequence cut off by the end of the input is "incomplete".
    pub(super) fn decode_utf8(&mut self, bytes: &[u8]) -> Value {
        match std::str::from_utf8(bytes) {
            Ok(s) => {
                let v = self.alloc_str(s.to_string());
                self.alloc_enum("Result", "Ok", &[v])
            }
            Err(e) => {
                let at = e.valid_up_to();
                let text = match e.error_len() {
                    Some(_) => format!("decode: invalid UTF-8 at byte {at} (0x{:02x})", bytes[at]),
                    None => format!("decode: incomplete UTF-8 sequence at byte {at}"),
                };
                let msg = self.alloc_str(text);
                self.alloc_enum("Result", "Err", &[msg])
            }
        }
    }

    /// Read a set argument (for set algebra), erroring if it isn't a set. Returns a clone of its
    /// [`SetData`] (entries + index) so membership tests reuse the cached hashes.
    pub(super) fn set_arg(
        &self,
        v: Value,
        method: &str,
        span: Span,
    ) -> Result<SetData, RuntimeError> {
        match v.as_obj().map(|h| self.heap.get(h)) {
            Some(Obj::Set(s)) => Ok(s.clone()),
            _ => Err(self.err(
                format!(
                    "{method}() expects a set argument, got {}",
                    self.type_name(v)
                ),
                span,
            )),
        }
    }

    /// Allocate a heap string and return its handle as a `Value`.
    pub(super) fn alloc_str(&mut self, s: String) -> Value {
        Value::obj(self.heap.alloc(Obj::Str(s.into())))
    }

    /// M19 Phase 3 — the 1-char `str` value for `c`, in a single allocation. `c.to_string()` +
    /// `into_boxed_str` is two allocs (a `String`, then a shrink-to-fit realloc); encoding straight
    /// into a stack buffer and boxing the `&str` is one. Used by string indexing/iteration/`chr`.
    pub(super) fn alloc_char(&mut self, c: char) -> Value {
        let mut buf = [0u8; 4];
        Value::obj(
            self.heap
                .alloc(Obj::Str((&*c.encode_utf8(&mut buf)).into())),
        )
    }
}

/// `n` as `len` bytes, big-endian when `big` (`n.to_be_bytes(len, signed)`; the error text starts
/// with `name`). Python's `int.to_bytes` order of checks: a negative unsigned value before the fit.
pub(super) fn int_to_bytes(
    name: &str,
    n: i64,
    len: i64,
    signed: bool,
    big: bool,
) -> Result<Vec<u8>, String> {
    if !(1..=8).contains(&len) {
        return Err(format!("{name}: len must be 1 to 8, got {len}"));
    }
    if !signed && n < 0 {
        return Err(format!("{name}: {n} is negative; pass signed=true"));
    }
    let bits = 8 * len as u32;
    let fits = match (signed, bits) {
        (_, 64) => true,
        (true, _) => (-(1i64 << (bits - 1))..(1i64 << (bits - 1))).contains(&n),
        (false, _) => n < (1i64 << bits),
    };
    if !fits {
        let unit = if len == 1 { "byte" } else { "bytes" };
        return Err(format!("{name}: {n} does not fit in {len} {unit}"));
    }
    let be = n.to_be_bytes();
    let mut out = be[8 - len as usize..].to_vec();
    if !big {
        out.reverse();
    }
    Ok(out)
}

/// The int that `b` (0 to 8 bytes, big-endian when `big`) holds (`int.from_be_bytes(b, signed)`;
/// the error text starts with `name`). Signed reads two's complement; `b""` is 0 (Python).
pub(super) fn int_from_bytes(name: &str, b: &[u8], signed: bool, big: bool) -> Result<i64, String> {
    if b.len() > 8 {
        return Err(format!("{name}: {} bytes is more than 8", b.len()));
    }
    let mut be = b.to_vec();
    if !big {
        be.reverse();
    }
    let negative = signed && be.first().is_some_and(|top| top & 0x80 != 0);
    let mut buf = [if negative { 0xff } else { 0 }; 8];
    buf[8 - be.len()..].copy_from_slice(&be);
    let n = i64::from_be_bytes(buf);
    if !signed && n < 0 {
        return Err(format!(
            "{name}: the value does not fit in int; pass signed=true"
        ));
    }
    Ok(n)
}
