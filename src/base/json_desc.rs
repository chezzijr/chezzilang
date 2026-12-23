//! base: the json.decode target descriptor the checker builds and the VM walks.

/// The identity key of `std.codec`'s `Schema` protocol. A std type keeps its bare name and a user's is
/// `<module>::Name`, so a protocol of the user's own named `Schema` has another key.
const SCHEMA_PROTOCOL: &str = "Schema";

/// True when `listed`, the protocol keys a type lists, holds `std.codec`'s `Schema`. The one test for
/// "`json.decode` runs this type's `read`, and `json.encode` its `to_json`".
pub fn lists_schema(listed: &[String]) -> bool {
    listed.iter().any(|p| p == SCHEMA_PROTOCOL)
}

/// A resolved, self-contained description of a type `json.decode` can target. `F` is a struct
/// field's default: the checker's `ArgFill`, then the compiler's `DecodeThunk` (TICKET-198). `R` is
/// a `Schema` type's reader: nothing in the checker, then the compiler's `DecodeThunk`.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum TypeDescriptor<F, R = ()> {
    Int,
    Float,
    Str,
    Bool,
    /// `list[T]`
    List(Box<TypeDescriptor<F, R>>),
    /// `map[str, V]` — JSON object with homogeneous values (keys are always strings).
    Map(Box<TypeDescriptor<F, R>>),
    /// `T?` — `Option[T]`; JSON `null` (or an absent object field with no default) becomes `None`.
    Option(Box<TypeDescriptor<F, R>>),
    /// `(A, B, …)` — a tuple; a JSON array of EXACTLY this arity (what `json.encode` emits for a
    /// tuple). A shorter or longer array is an `Err`, never padded or truncated.
    Tuple(Vec<TypeDescriptor<F, R>>),
    /// A concrete (non-generic) struct. ROOT REDESIGN — carries BOTH the IDENTITY KEY (the
    /// `<module-key>::Name` the runtime tags the produced `Value::Struct`/`Obj::Struct` with and looks
    /// the layout up by) AND the bare DISPLAY name (for `decode: expected object for <name>` errors).
    /// Fields are in declaration order.
    Struct {
        /// The program-global identity key (qualified) — the value tag + `struct_tid` lookup key.
        key: String,
        /// The bare user-facing name — used only in decode error messages.
        display: String,
        fields: Vec<FieldDesc<F, R>>,
    },
    /// A struct or enum that lists `std.codec`'s `Schema` ([`lists_schema`]): its own `read` decodes
    /// the node, so the walk ends here. A recursive type is fine: its fields are not described.
    Schema {
        /// The type's identity key.
        key: String,
        read: R,
    },
}

/// One struct field of a decode target: its name, its descriptor, and its default, if it has one.
/// A missing key takes `default` — the SAME fill `S(...)` uses for an omitted field (TICKET-198).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct FieldDesc<F, R = ()> {
    pub name: String,
    pub desc: TypeDescriptor<F, R>,
    pub default: Option<F>,
}

/// What the compiler builds a thunk for ([`TypeDescriptor::try_map`]).
pub enum ThunkOf<'a, F> {
    /// a field's default
    Default(&'a F),
    /// the `read` of the `Schema` type with this identity key
    Read(&'a str),
}

/// A proto the decode walk calls as a function homed in `module`: a field default (no parameter), or
/// a `Schema` type's reader `(j: Json, path: str) -> T!`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DecodeThunk {
    pub proto: crate::base::op::ProtoId,
    pub module: usize,
}

impl<F> TypeDescriptor<F> {
    /// The same descriptor with every field default mapped through `f`, and every `Schema` type
    /// given its reader by `f`.
    pub fn try_map<G, E>(
        &self,
        f: &mut impl FnMut(ThunkOf<'_, F>) -> Result<G, E>,
    ) -> Result<TypeDescriptor<G, G>, E> {
        Ok(match self {
            TypeDescriptor::Int => TypeDescriptor::Int,
            TypeDescriptor::Float => TypeDescriptor::Float,
            TypeDescriptor::Str => TypeDescriptor::Str,
            TypeDescriptor::Bool => TypeDescriptor::Bool,
            TypeDescriptor::List(d) => TypeDescriptor::List(Box::new(d.try_map(f)?)),
            TypeDescriptor::Map(d) => TypeDescriptor::Map(Box::new(d.try_map(f)?)),
            TypeDescriptor::Option(d) => TypeDescriptor::Option(Box::new(d.try_map(f)?)),
            TypeDescriptor::Tuple(ds) => {
                TypeDescriptor::Tuple(ds.iter().map(|d| d.try_map(f)).collect::<Result<_, _>>()?)
            }
            TypeDescriptor::Struct {
                key,
                display,
                fields,
            } => {
                let mut out = Vec::with_capacity(fields.len());
                for fd in fields {
                    let default = match &fd.default {
                        Some(d) => Some(f(ThunkOf::Default(d))?),
                        None => None,
                    };
                    out.push(FieldDesc {
                        name: fd.name.clone(),
                        desc: fd.desc.try_map(f)?,
                        default,
                    });
                }
                TypeDescriptor::Struct {
                    key: key.clone(),
                    display: display.clone(),
                    fields: out,
                }
            }
            TypeDescriptor::Schema { key, read: () } => TypeDescriptor::Schema {
                key: key.clone(),
                read: f(ThunkOf::Read(key))?,
            },
        })
    }

    /// The descriptor with every default's payload dropped (which fields HAVE a default stays):
    /// the target type alone, hashable. TICKET-226 keys the `json.decode[T]` value memo on it.
    pub fn shape(&self) -> TypeDescriptor<()> {
        self.try_map(&mut |_| Ok::<(), std::convert::Infallible>(()))
            .unwrap_or_else(|e| match e {})
    }
}

/// The human-readable kind of a parsed `Json` value, named by its enum variant — used in decode
/// error messages ("found number"). Single source of truth so error wording stays consistent.
pub fn json_kind(variant: crate::native::std_embed::JsonVariant) -> &'static str {
    use crate::native::std_embed::JsonVariant as J;
    match variant {
        J::Null => "null",
        J::Bool => "bool",
        J::Int | J::Num => "number",
        J::Str => "string",
        J::Arr => "array",
        J::Obj => "object",
    }
}
