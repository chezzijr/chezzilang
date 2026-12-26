//! VM: JSON text, the ops behind `std.json`'s `parse`, `stringify`, `escape` and `encode`: the
//! parser, the string escape and the text writer. Each walk keeps its open containers on an
//! explicit stack, and allocates with no safepoint between, so nothing in flight needs a root.
//! `super::*` is the parent module.

use super::heap::FieldsIter;
use super::host::format_float;
use super::*;
use crate::base::op::{JsonOp, VID_ERR, VID_NONE_VARIANT, VID_OK, VID_SOME};
use crate::native::std_embed::JsonVariant as J;
use std::fmt::Write as _;

/// The deepest array/object nesting `json.parse`, `json.stringify` and `json.encode` accept: the
/// outermost container is level 1, a scalar adds none. A struct can be cyclic, so this is also
/// what ends `json.encode`'s walk.
const MAX_NEST_DEPTH: usize = 2000;

/// `json.encode`'s fault past [`MAX_NEST_DEPTH`].
const ENCODE_TOO_DEEP: &str = "json.encode: exceeded max depth";

/// The runtime variant id of each `Json` variant, indexed by [`J`].
type JsonIds = [u32; J::ALL.len()];

impl Vm {
    /// `Op::Json`: pop the operands, push `op`'s result, or the frame that gives it. Out of line for
    /// `step`'s frame.
    #[inline(never)]
    pub(super) fn json_op(&mut self, op: JsonOp, span: Span) -> Result<(), RuntimeError> {
        let out = match op {
            JsonOp::Parse => {
                let ids = self.json_ids(span)?;
                let v = self.pop();
                let src = self.json_str(v).to_string();
                let parser = Parser {
                    vm: self,
                    ids,
                    src: &src,
                    pos: 0,
                    over: 0,
                };
                let (variant, payload) = match parser.document() {
                    Ok(j) => ("Ok", j),
                    Err(msg) => ("Err", self.alloc_str(msg)),
                };
                self.alloc_enum("Result", variant, &[payload])
            }
            JsonOp::Escape => {
                let v = self.pop();
                let mut out = String::new();
                escape_into(&mut out, self.json_str(v));
                self.alloc_str(out)
            }
            JsonOp::Stringify => {
                let v = self.pop();
                let ids = self.json_ids(span)?;
                let text = self
                    .json_text(v, true, &ids, &mut Vec::new())
                    .map_err(|msg| self.err(msg, span))?;
                self.alloc_str(text)
            }
            JsonOp::Encode => {
                let fill = self.pop();
                let v = self.pop();
                let ids = self.json_ids(span)?;
                let mut holes = Vec::new();
                let text = self
                    .json_text(v, false, &ids, &mut holes)
                    .map_err(|msg| self.err(msg, span))?;
                if !holes.is_empty() {
                    self.push(fill);
                    self.push_pieces(&text, &holes);
                    return self.do_call(2, span);
                }
                self.alloc_str(text)
            }
            JsonOp::Nested => {
                let v = self.pop();
                if nesting(self.json_str(v)) > MAX_NEST_DEPTH {
                    return Err(self.err(ENCODE_TOO_DEEP.to_string(), span));
                }
                v
            }
        };
        self.push(out);
        Ok(())
    }

    /// The `Json` variants' ids, from `Program::variants` (the runtime key `std.json` registers
    /// itself under: bare, as every std type is). Only `std.json` emits an op that reaches here,
    /// so a miss is an internal fault.
    fn json_ids(&self, span: Span) -> Result<JsonIds, RuntimeError> {
        let mut ids = [0; J::ALL.len()];
        for &v in J::ALL {
            let key = ("Json".to_string(), v.name().to_string());
            let Some(def) = self.program.variants.get(&key) else {
                let msg = format!("internal: Json.{} is not registered", v.name());
                return Err(self.err(msg, span));
            };
            ids[v as usize] = def.variant_id;
        }
        Ok(ids)
    }

    /// Set `key` in the parsed object `m`: a repeated key keeps its first position and takes the
    /// last value.
    fn json_insert(&self, m: &MapData, hash: u64, key: Value, v: Value) {
        let name = self.json_str(key);
        let old = (m.candidates(hash)).find(|&i| self.json_str(m.entries.get(i).1) == name);
        if old.and_then(|i| m.set_value(i, v)).is_none() {
            m.push(&self.heap, hash, key, v);
        }
    }

    /// The text of a `str` value.
    fn json_str(&self, v: Value) -> &str {
        self.str_of(v).expect("a JSON string payload is a str")
    }

    /// The JSON text of `root`: a `Json` tree when `json`, else any value (`json.encode`), whose
    /// parts can be `Json` trees too. A part whose type lists `Schema` writes nothing: `holes` gets it
    /// with the byte offset its own text belongs at.
    fn json_text(
        &self,
        root: Value,
        json: bool,
        ids: &JsonIds,
        holes: &mut Vec<(Value, usize)>,
    ) -> Result<String, String> {
        let mut out = String::new();
        let mut open: Vec<Open<'_>> = Vec::new();
        // The first text fault. The walk goes on past one: a part that cannot be encoded wins
        // over it, wherever that part is.
        let mut late: Option<String> = None;
        let mut node = (root, json);
        loop {
            let v = if node.1 {
                node.0
            } else {
                self.peel_some(node.0)
            };
            let tree = self.json_tree(v, ids);
            let level = match tree {
                Some(_) if late.is_some() => Ok(None),
                Some((variant, p0)) => self.tree_node(&mut out, variant, p0, open.len()),
                None if node.1 => unreachable!("a Json tree holds Json values"),
                None => self.value_node(&mut out, v, open.len(), holes),
            };
            match level {
                Ok(None) => {}
                Ok(Some(kids)) => {
                    out.push(kids.brackets().0);
                    open.push(Open {
                        kids,
                        json: tree.is_some(),
                        first: true,
                    });
                }
                Err(Fault::Part(msg)) => return Err(msg),
                Err(Fault::Text(msg)) => {
                    late.get_or_insert(msg);
                    while open.last().is_some_and(|o| o.json) {
                        open.pop();
                    }
                }
            }
            node = loop {
                let Some(top) = open.last_mut() else {
                    return match late {
                        Some(msg) => Err(msg),
                        None => Ok(out),
                    };
                };
                let Some((key, v)) = top.kids.next() else {
                    out.push(top.kids.brackets().1);
                    open.pop();
                    continue;
                };
                if !std::mem::take(&mut top.first) {
                    out.push(',');
                }
                let key = match key {
                    Key::None => None,
                    Key::Field(name) => Some(name),
                    Key::Entry(k) => Some(self.str_of(k).ok_or_else(|| {
                        format!(
                            "json.encode: object keys must be str, found {}",
                            self.type_name(k)
                        )
                    })?),
                };
                if let Some(key) = key {
                    escape_into(&mut out, key);
                    out.push(':');
                }
                break (v, top.json);
            };
        }
    }

    /// Push `text` up to the first hole, and the list of each hole's value with the text after it.
    fn push_pieces(&mut self, text: &str, holes: &[(Value, usize)]) {
        let end = |k: usize| holes.get(k).map_or(text.len(), |h| h.1);
        let head = self.alloc_str(text[..end(0)].to_string());
        let mut rest = Vec::with_capacity(holes.len());
        for (k, &(v, at)) in holes.iter().enumerate() {
            let tail = self.alloc_str(text[at..end(k + 1)].to_string());
            rest.push(Value::obj(self.heap.alloc(Obj::Tuple(vec![v, tail]))));
        }
        let rest = Value::obj(self.heap.alloc(Obj::List(rest.into())));
        self.stack.extend([head, rest]);
    }

    /// `v` under every `Some`, which writes no JSON of its own.
    fn peel_some(&self, mut v: Value) -> Value {
        while let Some((VID_SOME, payload)) = v.as_obj().and_then(|h| self.heap.get(h).as_enum()) {
            v = payload.get(0).expect("a `Some` holds one value");
        }
        v
    }

    /// The variant of a `Json` value and its payload; `None` if `v` is not a `Json` value.
    fn json_tree(&self, v: Value, ids: &JsonIds) -> Option<(J, Value)> {
        let (id, payload) = self.heap.get(v.as_obj()?).as_enum()?;
        let variant = J::ALL.iter().copied().find(|&j| ids[j as usize] == id)?;
        Some((variant, payload.get(0).unwrap_or(Value::nil())))
    }

    /// Write a `Json` value under `depth` open containers. A container is returned for the caller
    /// to open.
    fn tree_node(
        &self,
        out: &mut String,
        variant: J,
        p0: Value,
        depth: usize,
    ) -> Result<Option<Kids<'_>>, Fault> {
        match variant {
            J::Null => out.push_str("null"),
            J::Bool => out.push_str(bool_text(p0.as_bool().expect("a Bool holds a bool"))),
            J::Int => {
                let n = self.int_val(p0).expect("an Int holds an int");
                let _ = write!(out, "{n}");
            }
            J::Num => push_float(out, self.float_of(p0))?,
            J::Str => escape_into(out, self.json_str(p0)),
            J::Arr | J::Obj => {
                if depth >= MAX_NEST_DEPTH {
                    let msg = "json.stringify: exceeded max depth".to_string();
                    return Err(Fault::Text(msg));
                }
                let kids = self.heap.get(p0.as_gcref());
                return Ok(Some(match (kids.as_list(), kids.as_map()) {
                    (Some(items), _) => Kids::List(items.iter()),
                    (None, Some(m)) => Kids::Map(m.entries.iter()),
                    (None, None) => unreachable!("an Arr holds a list, an Obj a map"),
                }));
            }
        }
        Ok(None)
    }

    /// Write `json.encode`'s value `v`, neither a `Some` nor a `Json`, under `depth` open
    /// containers. A container is returned for the caller to open. A value whose type lists `Schema`
    /// goes to `holes`.
    fn value_node(
        &self,
        out: &mut String,
        v: Value,
        depth: usize,
        holes: &mut Vec<(Value, usize)>,
    ) -> Result<Option<Kids<'_>>, Fault> {
        let h = match v.view() {
            ValueView::Nil => {
                out.push_str("null");
                return Ok(None);
            }
            ValueView::Bool(b) => {
                out.push_str(bool_text(b));
                return Ok(None);
            }
            ValueView::Int(n) => {
                let _ = write!(out, "{n}");
                return Ok(None);
            }
            ValueView::Float(f) => {
                push_float(out, f)?;
                return Ok(None);
            }
            ValueView::Obj(h) => h,
        };
        let kids = match self.heap.get(h) {
            Obj::FloatBox(f) => {
                push_float(out, *f)?;
                return Ok(None);
            }
            Obj::BigInt(n) => {
                let _ = write!(out, "{n}");
                return Ok(None);
            }
            Obj::Str(s) => {
                escape_into(out, s);
                return Ok(None);
            }
            Obj::List(items) => Kids::List(items.iter()),
            Obj::Tuple(items) => Kids::Tuple(items.iter()),
            Obj::Map(m) => Kids::Map(m.entries.iter()),
            Obj::Struct { tid, fields } => {
                let key = self.struct_name_of_tid(*tid);
                if self.program.schema_types.contains(key) {
                    holes.push((v, out.len()));
                    return Ok(None);
                }
                let names = match self.program.structs.get(key) {
                    Some(d) => d.fields.as_slice(),
                    None => &[],
                };
                Kids::Struct(names.iter().zip(fields.iter()))
            }
            Obj::Enum { variant_id, .. } => {
                return Err(Fault::Part(match *variant_id {
                    VID_NONE_VARIANT => {
                        out.push_str("null");
                        return Ok(None);
                    }
                    VID_OK | VID_ERR => {
                        format!("json.encode: cannot encode {}", self.type_name(v))
                    }
                    id if self.program.schema_types.contains(self.enum_names(id).0) => {
                        holes.push((v, out.len()));
                        return Ok(None);
                    }
                    id => format!("json.encode: cannot encode enum {}", self.enum_names(id).0),
                }));
            }
            Obj::Bytes(_)
            | Obj::ByteArray(_)
            | Obj::Iter { .. }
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
                return Err(Fault::Part(format!(
                    "json.encode: cannot encode {}",
                    self.type_name(v)
                )));
            }
        };
        if depth >= MAX_NEST_DEPTH {
            return Err(Fault::Part(ENCODE_TOO_DEEP.to_string()));
        }
        Ok(Some(kids))
    }
}

/// Why a value has no JSON text.
enum Fault {
    /// `json.encode` cannot represent this part.
    Part(String),
    /// A `Json` tree nested too deep, or a non-finite float.
    Text(String),
}

/// An open container of the text walk; `json`: its children are `Json` values.
struct Open<'a> {
    kids: Kids<'a>,
    json: bool,
    first: bool,
}

/// The children left in an open container.
enum Kids<'a> {
    List(rvec::Iter<'a, Value>),
    Tuple(std::slice::Iter<'a, Value>),
    Map(rvec::Iter<'a, MapEntry>),
    Struct(std::iter::Zip<std::slice::Iter<'a, String>, FieldsIter<'a>>),
}

/// What names a child in its container.
enum Key<'a> {
    None,
    Field(&'a str),
    Entry(Value),
}

impl<'a> Kids<'a> {
    fn brackets(&self) -> (char, char) {
        match self {
            Kids::List(_) | Kids::Tuple(_) => ('[', ']'),
            Kids::Map(_) | Kids::Struct(_) => ('{', '}'),
        }
    }

    fn next(&mut self) -> Option<(Key<'a>, Value)> {
        match self {
            Kids::List(it) => it.next().map(|v| (Key::None, v)),
            Kids::Tuple(it) => it.next().map(|&v| (Key::None, v)),
            Kids::Map(it) => it.next().map(|(_, k, v)| (Key::Entry(k), v)),
            Kids::Struct(it) => it.next().map(|(name, v)| (Key::Field(name), v)),
        }
    }
}

/// A container the parser is inside, with the children it has.
enum Unclosed {
    Arr(Vec<Value>),
    /// `(hash, key)`: the key whose value comes next.
    Obj(MapData, (u64, Value)),
}

/// The JSON parser: `src` as UTF-8 bytes, `pos` a byte offset on a character boundary. A position
/// becomes a line, a column and a character offset only in an error's text.
struct Parser<'v, 's> {
    vm: &'v mut Vm,
    ids: JsonIds,
    src: &'s str,
    pos: usize,
    /// The reads past the end of the input ([`Parser::bump`]): an error's character offset counts
    /// them, its line and column do not.
    over: usize,
}

impl Parser<'_, '_> {
    /// The whole input as one `Json` value, or the error's text.
    fn document(mut self) -> Result<Value, String> {
        let mut open: Vec<Unclosed> = Vec::new();
        loop {
            let mut v = match self.open_or_scalar(&mut open)? {
                Some(v) => v,
                None => continue,
            };
            // `v` is complete: add it to its container, and close every container it ends.
            loop {
                let Some(top) = open.last_mut() else {
                    self.skip_ws();
                    if self.pos < self.src.len() {
                        return Err(self.at("trailing characters after JSON value"));
                    }
                    return Ok(v);
                };
                match top {
                    Unclosed::Arr(items) => items.push(v),
                    Unclosed::Obj(m, (hash, key)) => self.vm.json_insert(m, *hash, *key, v),
                }
                self.skip_ws();
                let at = self.pos;
                let c = self.bump();
                match (top, c) {
                    (Unclosed::Arr(_), Some(',')) => break,
                    (Unclosed::Obj(_, key), Some(',')) => {
                        *key = self.key()?;
                        break;
                    }
                    (Unclosed::Arr(items), Some(']')) => {
                        let items = std::mem::take(items);
                        v = self.array(items);
                    }
                    (Unclosed::Obj(m, _), Some('}')) => {
                        let m = std::mem::take(m);
                        v = self.object(m);
                    }
                    (Unclosed::Arr(_), _) => {
                        return Err(self.at_pos("expected ',' or ']' in array", at));
                    }
                    (Unclosed::Obj(..), _) => {
                        return Err(self.at_pos("expected ',' or '}' in object", at));
                    }
                }
                open.pop();
            }
        }
    }

    /// Read a scalar or an empty container, or push the container that opens here (`None`).
    fn open_or_scalar(&mut self, open: &mut Vec<Unclosed>) -> Result<Option<Value>, String> {
        self.skip_ws();
        let v = match self.peek() {
            Some(b @ (b'{' | b'[')) => {
                if open.len() >= MAX_NEST_DEPTH {
                    return Err("exceeded max depth".to_string());
                }
                self.pos += 1;
                self.skip_ws();
                match (b, self.peek()) {
                    (b'{', Some(b'}')) => {
                        self.pos += 1;
                        self.object(MapData::default())
                    }
                    (b'[', Some(b']')) => {
                        self.pos += 1;
                        self.array(Vec::new())
                    }
                    (b'{', _) => {
                        let key = self.key()?;
                        open.push(Unclosed::Obj(MapData::default(), key));
                        return Ok(None);
                    }
                    _ => {
                        open.push(Unclosed::Arr(Vec::new()));
                        return Ok(None);
                    }
                }
            }
            Some(b'"') => {
                let s = self.string()?;
                self.json(J::Str, &[s])
            }
            Some(b't') => self.literal("true", J::Bool, &[Value::bool(true)])?,
            Some(b'f') => self.literal("false", J::Bool, &[Value::bool(false)])?,
            Some(b'n') => self.literal("null", J::Null, &[])?,
            Some(b'-' | b'0'..=b'9') => self.number()?,
            None => return Err(self.at("unexpected end of input")),
            Some(_) => {
                let c = self.src[self.pos..].chars().next().unwrap_or_default();
                return Err(self.at(&format!("unexpected character '{c}'")));
            }
        };
        Ok(Some(v))
    }

    fn json(&mut self, variant: J, payload: &[Value]) -> Value {
        Value::obj(self.vm.heap.alloc(Obj::Enum {
            variant_id: self.ids[variant as usize],
            payload: Fields::from_slice(payload),
        }))
    }

    fn array(&mut self, items: Vec<Value>) -> Value {
        let list = Value::obj(self.vm.heap.alloc(Obj::List(items.into())));
        self.json(J::Arr, &[list])
    }

    fn object(&mut self, m: MapData) -> Value {
        let map = Value::obj(self.vm.heap.alloc(Obj::Map(m)));
        self.json(J::Obj, &[map])
    }

    fn peek(&self) -> Option<u8> {
        self.src.as_bytes().get(self.pos).copied()
    }

    /// Consume one character; at the end of the input, `None`.
    fn bump(&mut self) -> Option<char> {
        let c = self.src[self.pos..].chars().next();
        match c {
            Some(c) => self.pos += c.len_utf8(),
            None => self.over += 1,
        }
        c
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    /// Consume a run of ASCII digits; its length.
    fn digits(&mut self) -> usize {
        let start = self.pos;
        while let Some(b'0'..=b'9') = self.peek() {
            self.pos += 1;
        }
        self.pos - start
    }

    /// `msg` with the current position: ` at line L column C (char N)`, CPython's `json.loads`
    /// shape.
    fn at(&self, msg: &str) -> String {
        self.place(msg, self.pos, self.over)
    }

    /// `msg` with the position of byte `pos`.
    fn at_pos(&self, msg: &str, pos: usize) -> String {
        self.place(msg, pos, 0)
    }

    fn place(&self, msg: &str, pos: usize, over: usize) -> String {
        let before = &self.src[..pos];
        let line = before.matches('\n').count() + 1;
        let col = before.rsplit('\n').next().unwrap_or("").chars().count() + 1;
        let at = before.chars().count() + over;
        format!("{msg} at line {line} column {col} (char {at})")
    }

    fn literal(&mut self, word: &str, variant: J, payload: &[Value]) -> Result<Value, String> {
        if !self.src[self.pos..].starts_with(word) {
            return Err(self.at(&format!("invalid literal, expected '{word}'")));
        }
        self.pos += word.len();
        Ok(self.json(variant, payload))
    }

    /// An object key and the `:` after it: the key's hash and its str.
    fn key(&mut self) -> Result<(u64, Value), String> {
        self.skip_ws();
        if self.peek() != Some(b'"') {
            return Err(self.at("expected string key in object"));
        }
        let key = self.string()?;
        self.skip_ws();
        let at = self.pos;
        if self.bump() != Some(':') {
            return Err(self.at_pos("expected ':' after object key", at));
        }
        Ok((self.vm.scalar_hash(key), key))
    }

    /// A quoted string, as a str value. One without an escape is a slice of the input.
    fn string(&mut self) -> Result<Value, String> {
        let src = self.src;
        let quote = self.pos;
        self.pos += 1;
        let mut text = String::new();
        let mut run = self.pos;
        loop {
            match self.peek() {
                // The opening quote, as CPython's `json.loads`.
                None => return Err(self.at_pos("unterminated string", quote)),
                Some(b'"') => {
                    let last = &src[run..self.pos];
                    self.pos += 1;
                    let s = if text.is_empty() {
                        last.into()
                    } else {
                        text.push_str(last);
                        text.into()
                    };
                    return Ok(Value::obj(self.vm.heap.alloc(Obj::Str(s))));
                }
                Some(b'\\') => {
                    text.push_str(&src[run..self.pos]);
                    self.pos += 1;
                    let at = self.pos;
                    let c = self.bump();
                    text.push(match c {
                        Some(c @ ('"' | '\\' | '/')) => c,
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('b') => '\u{8}',
                        Some('f') => '\u{c}',
                        Some('u') => self.unicode()?,
                        Some(_) | None => {
                            let c = c.map(String::from).unwrap_or_default();
                            return Err(self.at_pos(&format!("invalid escape '\\{c}'"), at));
                        }
                    });
                    run = self.pos;
                }
                Some(0..0x20) => {
                    return Err(self.at("invalid control character in string"));
                }
                Some(_) => self.pos += 1,
            }
        }
    }

    /// The character of a `\uXXXX` escape, whose `\u` is consumed; a surrogate pair is one.
    fn unicode(&mut self) -> Result<char, String> {
        let hi = self.hex4()?;
        let cp = if (0xD800..0xDC00).contains(&hi) {
            if self.bump() != Some('\\') || self.bump() != Some('u') {
                return Err(self.at("expected low surrogate"));
            }
            let lo = self.hex4()?;
            if !(0xDC00..0xE000).contains(&lo) {
                return Err(self.at("invalid low surrogate"));
            }
            0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
        } else {
            hi
        };
        char::from_u32(cp).ok_or_else(|| self.at("unexpected low surrogate"))
    }

    fn hex4(&mut self) -> Result<u32, String> {
        let mut n = 0;
        for _ in 0..4 {
            let at = self.pos;
            let c = self.bump();
            let Some(d) = c.and_then(|c| c.to_digit(16)) else {
                let c = c.map(String::from).unwrap_or_default();
                return Err(self.at_pos(&format!("invalid hex digit '{c}'"), at));
            };
            n = n * 16 + d;
        }
        Ok(n)
    }

    /// A number: an `Int` when it is integer-shaped and fits an i64, else a `Num`. One past the
    /// float range is an error, as in Go's `encoding/json`.
    fn number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        let zero = self.peek() == Some(b'0');
        match self.digits() {
            0 => return Err(self.at_pos("invalid number: expected a digit", start)),
            n if zero && n > 1 => {
                return Err(self.at_pos("invalid number: leading zero", start));
            }
            _ => {}
        }
        let mut integer = true;
        if self.peek() == Some(b'.') {
            integer = false;
            let dot = self.pos;
            self.pos += 1;
            if self.digits() == 0 {
                return Err(self.at_pos("invalid number: digits required after '.'", dot));
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            integer = false;
            let exp = self.pos;
            self.pos += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return Err(self.at_pos("invalid number: digits required in exponent", exp));
            }
        }
        let raw = &self.src[start..self.pos];
        if integer && let Ok(n) = raw.parse::<i64>() {
            let n = self.vm.make_int(n);
            return Ok(self.json(J::Int, &[n]));
        }
        match raw.parse::<f64>() {
            Ok(f) if f.is_finite() => {
                let f = self.vm.make_float(f);
                Ok(self.json(J::Num, &[f]))
            }
            Ok(_) => Err(self.at_pos("invalid number: value out of range", start)),
            Err(_) => Err(self.at_pos("invalid number", start)),
        }
    }
}

fn bool_text(b: bool) -> &'static str {
    if b { "true" } else { "false" }
}

/// The deepest array/object nesting in the JSON text `s`.
fn nesting(s: &str) -> usize {
    let (mut depth, mut deepest) = (0usize, 0);
    let mut in_str = false;
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        match b {
            b'"' => in_str = !in_str,
            b'\\' if in_str => {
                bytes.next();
            }
            b'[' | b'{' if !in_str => {
                depth += 1;
                deepest = deepest.max(depth);
            }
            b']' | b'}' if !in_str => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    deepest
}

/// Append a float; JSON has no NaN or infinity.
fn push_float(out: &mut String, f: f64) -> Result<(), Fault> {
    if !f.is_finite() {
        let msg = "cannot serialize non-finite float to JSON".to_string();
        return Err(Fault::Text(msg));
    }
    out.push_str(&format_float(f));
    Ok(())
}

/// Append `s` as a JSON string literal. A control character with no short escape becomes `\u00XX`
/// (Go `encoding/json`, RFC 8259).
fn escape_into(out: &mut String, s: &str) {
    out.reserve(s.len() + 2);
    out.push('"');
    let mut run = 0;
    for (i, b) in s.bytes().enumerate() {
        if b >= 0x20 && b != b'"' && b != b'\\' {
            continue;
        }
        out.push_str(&s[run..i]);
        run = i + 1;
        match b {
            b'"' => out.push_str("\\\""),
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\r' => out.push_str("\\r"),
            0x08 => out.push_str("\\b"),
            0x0c => out.push_str("\\f"),
            _ => {
                let _ = write!(out, "\\u{b:04x}");
            }
        }
    }
    out.push_str(&s[run..]);
    out.push('"');
}
