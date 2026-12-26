//! VM: enum allocation, `json.decode` to values, value-to-string and object reads.
//! Split out of `src/vm/call.rs`. `super::*` is the parent module.

use super::call::DecodeFail;
use super::*;
use crate::base::json_desc::{DecodeThunk, TypeDescriptor as D};
use crate::base::op::{VID_ERR, VID_OK};
use crate::native::std_embed::JsonVariant as J;

/// A decode target's descriptor, its field defaults and its `Schema` types' readers compiled to
/// thunks.
type Desc = D<DecodeThunk, DecodeThunk>;

/// The slots a decode level keeps on the operand stack before its children: `[src, prev]`, the
/// parsed array or object and the slot of the level below (`-1` under the outermost).
const LEVEL: usize = 2;

/// A decode level as the walk reads it: its slot, its container's descriptor (every `T?`
/// peeled) and the `Some` wrappers its value takes. Rebuilt from the slots when a thunk's frame
/// returns ([`Vm::decode_levels`]).
struct Level<'d> {
    at: usize,
    desc: &'d Desc,
    wraps: usize,
}

/// One step of a node's path.
enum Step<'d> {
    /// An array element.
    Index(usize),
    /// A map's key, a str of the parsed tree.
    Key(Value),
    /// A struct's field.
    Field(&'d str),
}

/// What entering a node gave ([`Vm::decode_enter`]).
enum Entered {
    Value(Value),
    /// A container: its level is on top.
    Level,
    /// A `Schema` type: its `read` runs in a frame, whose return resumes the walk.
    Frame,
}

/// Why a node does not decode; the decode's `Err` text once its path is known
/// ([`Vm::decode_bad`]).
enum Bad {
    NotJson,
    /// expected this, found the variant's kind
    Want(String, J),
    NotInteger(f64),
    OutOfRange(f64),
    /// a tuple of this arity, an array of that length
    Arity(usize, usize),
}

/// `d` under every `T?`, and how many there were.
fn peel(mut d: &Desc) -> (&Desc, usize) {
    let mut n = 0;
    while let D::Option(inner) = d {
        d = inner;
        n += 1;
    }
    (d, n)
}

/// The descriptor of container `d`'s child `i`.
fn child_desc(d: &Desc, i: usize) -> &Desc {
    match d {
        D::List(inner) | D::Map(inner) => inner,
        D::Tuple(elems) => &elems[i],
        D::Struct { fields, .. } => &fields[i].desc,
        D::Int | D::Float | D::Bool | D::Str | D::Option(_) | D::Schema { .. } => {
            unreachable!("a decode level is a container")
        }
    }
}

impl Vm {
    /// Build a NATIVE `Result`/`Option` enum instance (the native / std construction path: `Ok`/`Err`/
    /// `Some`/`None`, list `pop`, regex/request/json/fs returns). M19 lever #2 — stamps the FIXED native
    /// `VID_OK`/`VID_ERR`/`VID_SOME`/`VID_NONE_VARIANT` constant DIRECTLY, never a name lookup through
    /// `Program::variants`: a user enum declaring a variant named `Ok`/`Err`/`Some`/`None` SHADOWS that
    /// name in the `variants` map (its own dense id at `4..`), so resolving by name here would stamp the
    /// user's id onto a genuine native value — collapsing native-vs-user identity (broken `==`) and
    /// missing `?`'s `variant_id == VID_SOME`/`VID_OK` gate. The reserved 0..=3 ids are disjoint from
    /// every user id, so stamping the constant keeps native and user variants distinguishable. `ty` is
    /// retained in the signature so call sites read self-documentingly, but it is not stored.
    pub(super) fn alloc_enum(&mut self, ty: &str, variant: &str, payload: &[Value]) -> Value {
        let _ = ty;
        use crate::base::op::{VID_ERR, VID_NONE, VID_NONE_VARIANT, VID_OK, VID_SOME};
        let variant_id = match variant {
            "Ok" => VID_OK,
            "Err" => VID_ERR,
            "Some" => VID_SOME,
            "None" => VID_NONE_VARIANT,
            // `alloc_enum` is the NATIVE construction path; it is only ever called with the four
            // reserved names above. The fallback is defensive only.
            _ => VID_NONE,
        };
        Value::obj(self.heap.alloc(Obj::Enum {
            variant_id,
            payload: RVec::from_slice(payload),
        }))
    }

    /// `Op::JsonDecode`: pop the `Result[Json]` from `parse`, coerce its `Ok` payload against the
    /// descriptor (passing through an `Err`), push the resulting `Result[T]`. A field default
    /// and a `Schema` type's `read` run as a frame at their node ([`Vm::coerce_json`]); its return
    /// resumes the decode ([`Vm::decode_levels`]).
    pub(super) fn json_decode(&mut self, desc: &Desc, span: Span) -> Result<(), RuntimeError> {
        // `res` stays on the operand stack while the coercion runs: a thunk's frame can
        // park, and the parsed tree must survive a collection. `base - 1` is `res`'s slot.
        let res = self.stack[self.stack.len() - 1];
        let base = self.stack.len();
        let bad = "decode: parse did not return a `T!E` value".to_string();
        let Some((rty, variant, payload)) = self.enum_parts(res) else {
            self.stack.truncate(base - 1);
            return Err(self.err(bad, span));
        };
        if rty != "Result" {
            self.stack.truncate(base - 1);
            return Err(self.err(bad, span));
        }
        match variant.as_str() {
            // a Result Err(str) is already a valid Result[T]; it stays where it is
            "Err" => Ok(()),
            "Ok" if payload.len() == 1 => {
                let mut levels = Vec::new();
                let r = match self.decode_enter(payload[0], desc, &mut levels, span) {
                    Ok(Entered::Level) => self.coerce_json(&mut levels, None, span),
                    Ok(Entered::Value(v)) => Ok(Some(v)),
                    Ok(Entered::Frame) => Ok(None),
                    Err(e) => Err(e),
                };
                self.decode_end(r, base)
            }
            _ => {
                self.stack.truncate(base - 1);
                Err(self.err(bad, span))
            }
        }
    }

    /// The end of a decode whose levels start at `base` (`res` at `base - 1`): push its
    /// `Result[T]` in `res`'s place, or leave a parked decode (`Ok(None)`) as it is.
    fn decode_end(
        &mut self,
        r: Result<Option<Value>, DecodeFail>,
        base: usize,
    ) -> Result<(), RuntimeError> {
        let out = match r {
            Ok(None) => return Ok(()),
            Ok(Some(v)) => self.alloc_enum("Result", "Ok", &[v]),
            Err(DecodeFail::Msg(msg)) => {
                let s = self.alloc_str(msg);
                self.alloc_enum("Result", "Err", &[s])
            }
            Err(DecodeFail::Fault(e)) => {
                self.stack.truncate(base - 1);
                return Err(e);
            }
        };
        self.stack.truncate(base - 1);
        self.push(out);
        Ok(())
    }

    /// A field default's frame returned ([`RetAction::JsonDefault`]): its value on the stack top,
    /// over the slot of the decode's top level. Run the decode on from that field.
    pub(super) fn json_default_resume(&mut self, span: Span) -> Result<(), RuntimeError> {
        let v = self.pop();
        let program = Arc::clone(&self.program);
        let (mut levels, _) = self.decode_levels(&program);
        let base = levels[0].at;
        let r = self.coerce_json(&mut levels, Some(v), span);
        self.decode_end(r, base)
    }

    /// A `Schema` type's `read` returned ([`RetAction::JsonRead`]): its `T!` on the stack top, over
    /// the slot of the decode's top level. `Ok(v)` is the node's value, and the decode runs on from
    /// there; an `Err` is the decode's own result.
    pub(super) fn json_read_resume(&mut self, span: Span) -> Result<(), RuntimeError> {
        let out = self.pop();
        let program = Arc::clone(&self.program);
        let (mut levels, wraps) = self.decode_levels(&program);
        let base = levels.first().map_or(self.stack.len(), |l| l.at);
        let v = match out.as_obj().and_then(|h| self.heap.get(h).as_enum()) {
            Some((VID_OK, payload)) => payload.get(0),
            Some((VID_ERR, _)) => {
                self.stack.truncate(base - 1);
                self.push(out);
                return Ok(());
            }
            Some(_) | None => unreachable!("the checker holds `read` to `-> Self!`"),
        };
        let v = self.wrap_some(v, wraps);
        let r = self.coerce_json(&mut levels, Some(v), span);
        self.decode_end(r, base)
    }

    /// The levels of the decode whose thunk returned, rebuilt from their slots and the descriptor of
    /// the caller's `Op::JsonDecode`, and the `Some` wrappers of the node the thunk ran for. Pops the
    /// slot of the top level (`-1`: the node is the document).
    fn decode_levels<'d>(&mut self, program: &'d Program) -> (Vec<Level<'d>>, usize) {
        let mut at = self.pop().as_int();
        let caller = self.frames.last().expect("a thunk returns to its decode");
        let Op::JsonDecode(root) = &program.protos[caller.proto].code[caller.ip - 1] else {
            unreachable!("a thunk's frame is pushed only by Op::JsonDecode")
        };
        let mut ats = Vec::new();
        while at >= 0 {
            ats.push(at as usize);
            at = self.stack[at as usize + 1].as_int();
        }
        let mut levels: Vec<Level> = Vec::with_capacity(ats.len());
        let mut node = root;
        for (k, &at) in ats.iter().enumerate().rev() {
            let (desc, wraps) = peel(node);
            levels.push(Level { at, desc, wraps });
            let next = if k == 0 { self.stack.len() } else { ats[k - 1] };
            node = child_desc(desc, next - at - LEVEL);
        }
        (levels, peel(node).1)
    }

    /// The enum type, variant name, and (copied) payload of an enum value; `None` if not an enum.
    pub(super) fn enum_parts(&self, v: Value) -> Option<(String, String, Vec<Value>)> {
        let h = v.as_obj()?;
        let (variant_id, payload) = self.heap.get(h).as_enum()?;
        // M19 lever #2 — cold path: resolve the type + variant names from the id.
        let (ty, variant) = self.enum_names(variant_id);
        Some((ty.to_string(), variant.to_string(), payload.to_vec()))
    }

    /// The `Json` variant of a parsed value and its payload's first value; `None` if it is not
    /// a `Json` value.
    fn json_parts(&self, jv: Value) -> Option<(J, Value)> {
        let (variant_id, payload) = self.heap.get(jv.as_obj()?).as_enum()?;
        let variant = J::from_name(self.enum_names(variant_id).1)?;
        let p0 = match payload.len() {
            0 => Value::nil(),
            _ => payload.get(0),
        };
        Some((variant, p0))
    }

    /// The child count of a parsed array (a list) or object (a map) payload, else `None`.
    fn json_len(&self, p0: Value) -> Option<usize> {
        let o = self.heap.get(p0.as_obj()?);
        (o.as_list().map(|items| items.len())).or_else(|| o.as_map().map(|m| m.len()))
    }

    /// Run thunk `t` on `args`, homed in its module, as a frame over the slot of the top level `top`
    /// (`-1` for none), so a wait in it parks; `ret` resumes the walk. A missing field's default runs
    /// as `S(...)` runs it for an omitted field: afresh each time. A fault inside a thunk is a fault,
    /// never a decode `Err`.
    fn decode_thunk(
        &mut self,
        t: DecodeThunk,
        args: &[Value],
        top: i64,
        ret: RetAction,
        span: Span,
    ) -> Result<(), DecodeFail> {
        let Some(home) = self.module_objs.get(t.module) else {
            return Err(DecodeFail::Fault(self.err(
                "json.decode: the module that declares this default has not been initialized yet"
                    .to_string(),
                span,
            )));
        };
        // The per-thunk cancel point: the decode loop's back-edge.
        self.guarded_checkpoint().map_err(DecodeFail::Fault)?;
        self.frame_depth_guard(true, span)
            .map_err(DecodeFail::Fault)?;
        self.push(Value::int(top));
        let base = self.stack.len();
        self.stack.extend_from_slice(args);
        self.finish_frame(t.proto, home, None, base, true, false, span, ret);
        Ok(())
    }

    /// The decode of `jv` against `desc`, under `levels` (empty at the root).
    fn decode_enter<'d>(
        &mut self,
        jv: Value,
        desc: &'d Desc,
        levels: &mut Vec<Level<'d>>,
        span: Span,
    ) -> Result<Entered, DecodeFail> {
        let Some((variant, p0)) = self.json_parts(jv) else {
            return Err(self.decode_bad(levels, Bad::NotJson));
        };
        // `T?`: `null` is None; anything else decodes as `T`, wrapped in `Some`.
        if variant == J::Null && matches!(desc, D::Option(_)) {
            return Ok(Entered::Value(self.alloc_enum("Option", "None", &[])));
        }
        let (desc, wraps) = peel(desc);
        let prev = levels.last().map_or(-1, |l| l.at as i64);
        // What the node must be, when it is not.
        let want = match desc {
            D::Int | D::Float | D::Bool | D::Str => {
                let v = match self.json_scalar(variant, p0, desc) {
                    Ok(v) => v,
                    Err(b) => return Err(self.decode_bad(levels, b)),
                };
                return Ok(Entered::Value(self.wrap_some(v, wraps)));
            }
            D::Schema { read, .. } => {
                let prefix = self.decode_prefix(levels);
                self.decode_thunk(*read, &[jv, prefix], prev, RetAction::JsonRead, span)?;
                return Ok(Entered::Frame);
            }
            D::List(_) => match (variant, self.json_len(p0)) {
                (J::Arr, Some(_)) => None,
                _ => Some("array".to_string()),
            },
            D::Tuple(elems) => match (variant, self.json_len(p0)) {
                (J::Arr, Some(n)) if n != elems.len() => {
                    return Err(self.decode_bad(levels, Bad::Arity(elems.len(), n)));
                }
                (J::Arr, Some(_)) => None,
                _ => Some("array".to_string()),
            },
            D::Map(_) => match (variant, self.json_len(p0)) {
                (J::Obj, Some(_)) => None,
                _ => Some("object".to_string()),
            },
            // ROOT REDESIGN — error text shows the BARE display name, never the identity key.
            D::Struct { display, .. } if variant != J::Obj => Some(format!("object for {display}")),
            D::Struct { .. } => match self.json_len(p0) {
                Some(_) => None,
                None => Some("object".to_string()),
            },
            D::Option(_) => unreachable!("peel removes every Option"),
        };
        if let Some(want) = want {
            return Err(self.decode_bad(levels, Bad::Want(want, variant)));
        }
        let at = self.stack.len();
        self.stack.extend([p0, Value::int(prev)]);
        levels.push(Level { at, desc, wraps });
        Ok(Entered::Level)
    }

    /// Coerce a parsed `Json` value into a concrete value of the descriptor's type: the decode
    /// walk over `levels`, on the operand stack, from `done`, the value of the top level's next
    /// child (`None` to pick it). Each level is `[src, prev]` and then its decoded children,
    /// rooted until their container owns them. `Ok(None)`: a thunk's frame was pushed
    /// ([`Vm::decode_thunk`]); its return resumes the walk at that node.
    fn coerce_json<'d>(
        &mut self,
        levels: &mut Vec<Level<'d>>,
        mut done: Option<Value>,
        span: Span,
    ) -> Result<Option<Value>, DecodeFail> {
        loop {
            let Some(top) = levels.last() else {
                return Ok(done);
            };
            let (at, desc) = (top.at, top.desc);
            if let Some(v) = done.take() {
                self.push(v);
            }
            let i = self.stack.len() - at - LEVEL;
            let src = self.stack[at].as_gcref();
            let child = match desc {
                D::List(_) | D::Tuple(_) => match self.heap.get(src).as_list() {
                    Some(items) if i < items.len() => Some(items.get(i)),
                    Some(_) | None => None,
                },
                D::Map(_) => match self.heap.get(src).as_map() {
                    // Only the parser wrote this map, so no entry of it is removed: child `i` is
                    // entry `i`.
                    Some(m) => m.next_from(i).map(|(_, (_, _, v))| v),
                    None => None,
                },
                D::Struct { fields, .. } => match fields.get(i) {
                    None => None,
                    Some(field) => match self.json_field(src, &field.name) {
                        Some(jv) => Some(jv),
                        // A missing key takes the field's default, as `S(...)` does; with no
                        // default an `Option` field is None and anything else is an error.
                        None => {
                            done = match (&field.default, &field.desc) {
                                (Some(t), _) => {
                                    let ret = RetAction::JsonDefault;
                                    self.decode_thunk(*t, &[], at as i64, ret, span)?;
                                    return Ok(None);
                                }
                                (None, D::Option(_)) => {
                                    Some(self.alloc_enum("Option", "None", &[]))
                                }
                                (None, _) => {
                                    let path = self.decode_path(levels, false);
                                    return Err(format!(
                                        "decode: missing key '{}' at {path}",
                                        field.name
                                    )
                                    .into());
                                }
                            };
                            continue;
                        }
                    },
                },
                D::Int | D::Float | D::Bool | D::Str | D::Option(_) | D::Schema { .. } => {
                    unreachable!("a decode level is a container")
                }
            };
            done = match child {
                Some(jv) => match self.decode_enter(jv, child_desc(desc, i), levels, span)? {
                    Entered::Value(v) => Some(v),
                    Entered::Level => None,
                    Entered::Frame => return Ok(None),
                },
                None => Some(self.decode_finish(levels)?),
            };
        }
    }

    /// The top level's container, from its children; the level goes.
    fn decode_finish(&mut self, levels: &mut Vec<Level<'_>>) -> Result<Value, DecodeFail> {
        let top = levels.last().expect("a level to finish");
        let (at, desc, wraps) = (top.at, top.desc, top.wraps);
        let src = self.stack[at].as_gcref();
        let v = match desc {
            D::List(_) => {
                let out = self.stack.split_off(at + LEVEL);
                Value::obj(self.heap.alloc(Obj::List(out.into())))
            }
            D::Tuple(_) => {
                let out = self.stack.split_off(at + LEVEL);
                Value::obj(self.heap.alloc(Obj::Tuple(out)))
            }
            D::Map(_) => {
                let vals = self.stack.split_off(at + LEVEL);
                // str keys unchanged → reuse the cached hash; the keys belong to the parsed
                // tree, which `json_decode` keeps rooted.
                let out: Vec<MapEntry> = match self.heap.get(src).as_map() {
                    Some(m) => (m.iter())
                        .zip(vals)
                        .map(|((hk, k, _), coerced)| (hk, k, coerced))
                        .collect(),
                    None => unreachable!("a map level's source is an object"),
                };
                Value::obj(self.heap.alloc(Obj::Map(MapData::from_entries(out))))
            }
            D::Struct { key, fields, .. } => {
                // ROOT REDESIGN — tag the value with the qualified IDENTITY KEY (so downstream
                // field/method lookups + `struct_tid` hit the right layout); display renders bare.
                let tid = self.struct_tid(key);
                // TICKET-262: a JSON number outside a width field is the decode's `Err`, as Go's
                // `json.Unmarshal` returns for `int8`; the text is the C boundary's.
                for (i, field) in fields.iter().enumerate() {
                    if let Err(m) = self.field_fits(tid, i, self.stack[at + LEVEL + i]) {
                        let path = self.decode_path(levels, false);
                        return Err(format!("decode: {m} at {path}.{}", field.name).into());
                    }
                }
                // Positional layout: `fields` is in the struct's declaration order (see
                // `json_decode::struct_descriptor`), and so are the values.
                let field_vals = self.stack.split_off(at + LEVEL);
                let h = self.heap.alloc(Obj::Struct {
                    tid,
                    fields: Fields::from_vec(field_vals),
                });
                Value::obj(h)
            }
            D::Int | D::Float | D::Bool | D::Str | D::Option(_) | D::Schema { .. } => {
                unreachable!("a decode level is a container")
            }
        };
        self.stack.truncate(at);
        levels.pop();
        Ok(self.wrap_some(v, wraps))
    }

    /// `v` in `n` `Some` wrappers, innermost first.
    fn wrap_some(&mut self, mut v: Value, n: usize) -> Value {
        for _ in 0..n {
            v = self.alloc_enum("Option", "Some", &[v]);
        }
        v
    }

    /// The value of the parsed object `src`'s key `name`, if it has one.
    fn json_field(&self, src: GcRef, name: &str) -> Option<Value> {
        let m = self.heap.get(src).as_map()?;
        m.iter()
            .find(|(_, k, _)| self.val_str(*k).as_deref() == Some(name))
            .map(|(_, _, v)| v)
    }

    /// The steps from the document to the top level's node (`child`: to its next child), outermost
    /// first.
    fn decode_steps<'d>(&self, levels: &[Level<'d>], child: bool) -> Vec<Step<'d>> {
        let n = levels.len() - usize::from(!child);
        let step = |(k, l): (usize, &Level<'d>)| {
            let end = levels.get(k + 1).map_or(self.stack.len(), |x| x.at);
            let i = end - l.at - LEVEL;
            match l.desc {
                D::List(_) | D::Tuple(_) => Step::Index(i),
                D::Map(_) => match self.heap.get(self.stack[l.at].as_gcref()).as_map() {
                    Some(m) => Step::Key(m.next_from(i).expect("a child has its entry").1.1),
                    None => unreachable!("a map level's source is an object"),
                },
                D::Struct { fields, .. } => Step::Field(&fields[i].name),
                D::Int | D::Float | D::Bool | D::Str | D::Option(_) | D::Schema { .. } => {
                    unreachable!("a decode level is a container")
                }
            }
        };
        levels[..n].iter().enumerate().map(step).collect()
    }

    /// The JSON-pointer-ish breadcrumb of the top level's node (`child`: of its next child) for
    /// error messages: `$`, then `[i]` per array element and `.key` per object key.
    fn decode_path(&self, levels: &[Level<'_>], child: bool) -> String {
        let mut path = String::from("$");
        for step in self.decode_steps(levels, child) {
            match step {
                Step::Index(i) => path.push_str(&format!("[{i}]")),
                Step::Key(key) => {
                    path.push('.');
                    path.push_str(self.str_of(key).unwrap_or_default());
                }
                Step::Field(name) => {
                    path.push('.');
                    path.push_str(name);
                }
            }
        }
        path
    }

    /// The path of the node being entered, as `Decoder._prefix`: [`Vm::decode_path`]'s text in
    /// pieces, or `None` for the document itself. A map key is the parsed tree's own str: a node
    /// costs its depth in the target type, never the length of the keys above it.
    fn decode_prefix(&mut self, levels: &[Level<'_>]) -> Value {
        if levels.is_empty() {
            return self.alloc_enum("Option", "None", &[]);
        }
        let mut parts = vec![self.alloc_str("$".to_string())];
        for step in self.decode_steps(levels, true) {
            match step {
                Step::Index(i) => parts.push(self.alloc_str(format!("[{i}]"))),
                Step::Key(key) => parts.extend([self.alloc_str(".".to_string()), key]),
                Step::Field(name) => parts.push(self.alloc_str(format!(".{name}"))),
            }
        }
        let parts = Value::obj(self.heap.alloc(Obj::List(parts.into())));
        self.alloc_enum("Option", "Some", &[parts])
    }

    /// The decode's `Err` for the node being entered under `levels`.
    fn decode_bad(&self, levels: &[Level<'_>], bad: Bad) -> DecodeFail {
        let path = self.decode_path(levels, true);
        DecodeFail::Msg(match bad {
            Bad::NotJson => format!("decode: expected a JSON value at {path}"),
            Bad::Want(want, variant) => format!(
                "decode: expected {want} at {path}, found {}",
                crate::base::json_desc::json_kind(variant)
            ),
            Bad::NotInteger(f) => format!("decode: expected an integer at {path}, found {f}"),
            Bad::OutOfRange(f) => {
                format!("decode: integer {f} at {path} is out of range for int")
            }
            Bad::Arity(want, n) => {
                format!("decode: expected an array of {want} elements at {path}, found {n}")
            }
        })
    }

    /// A scalar's decode: `variant` and its payload `p0` as `desc`'s type.
    fn json_scalar(&mut self, variant: J, p0: Value, desc: &Desc) -> Result<Value, Bad> {
        let mismatch = |want: &str| Bad::Want(want.to_string(), variant);
        let payload = [p0];
        match desc {
            D::Int => {
                // `Json.Int` carries its exact i64 payload (TICKET-013, W8-35) — take it directly,
                // never through f64, so a 19-digit id decodes byte-exact.
                if variant == J::Int {
                    let n = self.int_val(p0).ok_or_else(|| mismatch("int"))?;
                    return Ok(self.make_int(n));
                }
                let f = self
                    .json_num(variant, &payload)
                    .ok_or_else(|| mismatch("int"))?;
                if f.fract() != 0.0 || !f.is_finite() {
                    return Err(Bad::NotInteger(f));
                }
                // `f as i64` saturates, so range-check first. Use a strict `> 2^63` upper bound so
                // i64::MAX (which f64-rounds to exactly 2^63) still round-trips via the saturating
                // cast, while everything strictly above 2^63 / below -2^63 is rejected.
                if f < i64::MIN as f64 || f > 9_223_372_036_854_775_808.0 {
                    return Err(Bad::OutOfRange(f));
                }
                Ok(self.make_int(f as i64))
            }
            D::Float => {
                let f = self
                    .json_num(variant, &payload)
                    .ok_or_else(|| mismatch("float"))?;
                Ok(self.make_float(f))
            }
            D::Bool => match (variant, p0.as_bool()) {
                (J::Bool, Some(b)) => Ok(Value::bool(b)),
                _ => Err(mismatch("bool")),
            },
            D::Str => {
                if variant == J::Str {
                    let s = self.val_str(p0).unwrap_or_default();
                    Ok(self.alloc_str(s))
                } else {
                    Err(mismatch("str"))
                }
            }
            D::List(_)
            | D::Tuple(_)
            | D::Map(_)
            | D::Struct { .. }
            | D::Option(_)
            | D::Schema { .. } => {
                unreachable!("a scalar descriptor")
            }
        }
    }

    /// The `f64` of a JSON `Num` or `Int`, else `None`.
    pub(super) fn json_num(
        &self,
        variant: crate::native::std_embed::JsonVariant,
        payload: &[Value],
    ) -> Option<f64> {
        use crate::native::std_embed::JsonVariant as J;
        if matches!(variant, J::Num | J::Int) {
            payload.first().and_then(|&v| {
                if v.is_float() {
                    Some(self.float_of(v))
                } else {
                    self.int_val(v).map(|n| n as f64)
                }
            })
        } else {
            None
        }
    }

    /// The owned text of a str value, else `None`.
    pub(super) fn val_str(&self, v: Value) -> Option<String> {
        self.str_of(v).map(str::to_string)
    }

    /// The text of a str value, else `None`.
    pub(super) fn str_of(&self, v: Value) -> Option<&str> {
        let h = v.as_obj()?;
        match self.heap.get(h) {
            Obj::Str(s) => Some(s),
            Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::BigInt(_)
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
            | Obj::Generator(_) => None,
        }
    }
}
