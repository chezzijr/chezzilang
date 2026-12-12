//! U10 (TICKET-259): THE builtin type names. Each is a type, never a value, and each is reserved at
//! declaration. The annotation resolvers key their builtin arms on `BuiltinType`, never on a name string.

use super::{Builtin, Lowering, Ty};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BuiltinType {
    Int,
    Float,
    Bool,
    Str,
    Bytes,
    ByteArray,
    Iterator,
    List,
    Set,
    Map,
    Channel,
    Range,
    Socket,
    Udp,
    Listener,
    Writer,
    Reader,
    Child,
    Ptr,
    OwnedStr,
    Shared,
    RwShared,
    Atomic,
    AtomicInt,
}

impl BuiltinType {
    pub(crate) const ALL: [BuiltinType; 24] = [
        BuiltinType::Int,
        BuiltinType::Float,
        BuiltinType::Bool,
        BuiltinType::Str,
        BuiltinType::Bytes,
        BuiltinType::ByteArray,
        BuiltinType::Iterator,
        BuiltinType::List,
        BuiltinType::Set,
        BuiltinType::Map,
        BuiltinType::Channel,
        BuiltinType::Range,
        BuiltinType::Socket,
        BuiltinType::Udp,
        BuiltinType::Listener,
        BuiltinType::Writer,
        BuiltinType::Reader,
        BuiltinType::Child,
        BuiltinType::Ptr,
        BuiltinType::OwnedStr,
        BuiltinType::Shared,
        BuiltinType::RwShared,
        BuiltinType::Atomic,
        BuiltinType::AtomicInt,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            BuiltinType::Int => "int",
            BuiltinType::Float => "float",
            BuiltinType::Bool => "bool",
            BuiltinType::Str => "str",
            BuiltinType::Bytes => "bytes",
            BuiltinType::ByteArray => "bytearray",
            BuiltinType::Iterator => "Iterator",
            BuiltinType::List => "List",
            BuiltinType::Set => "Set",
            BuiltinType::Map => "Map",
            BuiltinType::Channel => "Channel",
            BuiltinType::Range => "Range",
            BuiltinType::Socket => "Socket",
            BuiltinType::Udp => "UdpSocket",
            BuiltinType::Listener => "Listener",
            BuiltinType::Writer => "Writer",
            BuiltinType::Reader => "Reader",
            BuiltinType::Child => "Child",
            BuiltinType::Ptr => "ptr",
            BuiltinType::OwnedStr => "owned_str",
            BuiltinType::Shared => "Shared",
            BuiltinType::RwShared => "RwShared",
            BuiltinType::Atomic => "Atomic",
            BuiltinType::AtomicInt => "AtomicInt",
        }
    }

    pub(crate) fn from_name(name: &str) -> Option<BuiltinType> {
        Self::ALL.into_iter().find(|b| b.name() == name)
    }

    /// The builtin type `ty` is: the inverse of [`Self::plain_ty`] and [`Self::applied_ty`]. A C
    /// width reads as its scalar. `Iterator` and `Range` are struct-shaped and have no `Ty` of their
    /// own, so a `Ty::Struct` is never a builtin type here.
    pub(crate) fn of(ty: &Ty) -> Option<BuiltinType> {
        Some(match ty.scalar() {
            Ty::Int => BuiltinType::Int,
            Ty::Float => BuiltinType::Float,
            Ty::Bool => BuiltinType::Bool,
            Ty::Str => BuiltinType::Str,
            Ty::Bytes => BuiltinType::Bytes,
            Ty::ByteArray => BuiltinType::ByteArray,
            Ty::List(_) => BuiltinType::List,
            Ty::Map(..) => BuiltinType::Map,
            Ty::Set(_) => BuiltinType::Set,
            Ty::Channel(_) => BuiltinType::Channel,
            Ty::Shared(_) => BuiltinType::Shared,
            Ty::RwShared(_) => BuiltinType::RwShared,
            Ty::Atomic(_) => BuiltinType::Atomic,
            Ty::AtomicInt => BuiltinType::AtomicInt,
            Ty::Socket => BuiltinType::Socket,
            Ty::Udp => BuiltinType::Udp,
            Ty::Listener => BuiltinType::Listener,
            Ty::Writer => BuiltinType::Writer,
            Ty::Reader => BuiltinType::Reader,
            Ty::Child => BuiltinType::Child,
            Ty::Ptr => BuiltinType::Ptr,
            Ty::Nil
            | Ty::Func { .. }
            | Ty::Tuple(_)
            | Ty::Struct(..)
            | Ty::Enum(..)
            | Ty::Param(_)
            | Ty::Result(..)
            | Ty::Option(_)
            | Ty::Width(_)
            | Ty::Protocol(..)
            | Ty::Module(_)
            | Ty::Unknown
            | Ty::Var(_) => return None,
        })
    }

    /// Is `Ty::Struct(name, args)` the built-in cursor `Iterator[E]` (what `.iter()` mints and a
    /// generator returns)? The one test of the cursor's shape; it is struct-shaped, so
    /// [`Self::of`] does not answer it.
    pub(crate) fn is_cursor(name: &str, args: &[Ty]) -> bool {
        name == BuiltinType::Iterator.name() && args.len() == 1
    }

    /// The scalar type a name spells, or `None` for every other builtin type.
    pub(crate) fn scalar_ty(self) -> Option<Ty> {
        match self {
            BuiltinType::Int => Some(Ty::Int),
            BuiltinType::Float => Some(Ty::Float),
            BuiltinType::Bool => Some(Ty::Bool),
            BuiltinType::Str => Some(Ty::Str),
            BuiltinType::Bytes => Some(Ty::Bytes),
            BuiltinType::ByteArray => Some(Ty::ByteArray),
            BuiltinType::Iterator
            | BuiltinType::List
            | BuiltinType::Set
            | BuiltinType::Map
            | BuiltinType::Channel
            | BuiltinType::Range
            | BuiltinType::Socket
            | BuiltinType::Udp
            | BuiltinType::Listener
            | BuiltinType::Writer
            | BuiltinType::Reader
            | BuiltinType::Child
            | BuiltinType::Ptr
            | BuiltinType::OwnedStr
            | BuiltinType::Shared
            | BuiltinType::RwShared
            | BuiltinType::Atomic
            | BuiltinType::AtomicInt => None,
        }
    }

    /// The type a bare (no type argument) name spells, before any import gate.
    pub(crate) fn plain_ty(self) -> Option<Ty> {
        match self {
            BuiltinType::Socket => Some(Ty::Socket),
            BuiltinType::Udp => Some(Ty::Udp),
            BuiltinType::Listener => Some(Ty::Listener),
            BuiltinType::Writer => Some(Ty::Writer),
            BuiltinType::Reader => Some(Ty::Reader),
            BuiltinType::Child => Some(Ty::Child),
            BuiltinType::Ptr => Some(Ty::Ptr),
            BuiltinType::AtomicInt => Some(Ty::AtomicInt),
            BuiltinType::OwnedStr => Some(Ty::Str),
            BuiltinType::Int
            | BuiltinType::Float
            | BuiltinType::Bool
            | BuiltinType::Str
            | BuiltinType::Bytes
            | BuiltinType::ByteArray => self.scalar_ty(),
            BuiltinType::Iterator
            | BuiltinType::List
            | BuiltinType::Set
            | BuiltinType::Map
            | BuiltinType::Channel
            | BuiltinType::Range
            | BuiltinType::Shared
            | BuiltinType::RwShared
            | BuiltinType::Atomic => None,
        }
    }

    /// The type a name applied to already-resolved type arguments spells, or `None` when the name
    /// takes no such arguments or the count is wrong.
    pub(crate) fn applied_ty(self, args: Vec<Ty>) -> Option<Ty> {
        let one = |a: Vec<Ty>| <[Ty; 1]>::try_from(a).ok().map(|[t]| t);
        match self {
            BuiltinType::List => Some(Ty::list(one(args)?)),
            BuiltinType::Set => Some(Ty::set(one(args)?)),
            BuiltinType::Channel => Some(Ty::channel(one(args)?)),
            BuiltinType::Shared => Some(Ty::shared(one(args)?)),
            BuiltinType::RwShared => Some(Ty::rwshared(one(args)?)),
            BuiltinType::Atomic => Some(Ty::atomic(one(args)?)),
            BuiltinType::Iterator => Some(Ty::Struct(self.name().to_string(), vec![one(args)?])),
            BuiltinType::Map => {
                let [k, v] = <[Ty; 2]>::try_from(args).ok()?;
                Some(Ty::map(k, v))
            }
            BuiltinType::Int
            | BuiltinType::Float
            | BuiltinType::Bool
            | BuiltinType::Str
            | BuiltinType::Bytes
            | BuiltinType::ByteArray
            | BuiltinType::Range
            | BuiltinType::Socket
            | BuiltinType::Udp
            | BuiltinType::Listener
            | BuiltinType::Writer
            | BuiltinType::Reader
            | BuiltinType::Child
            | BuiltinType::Ptr
            | BuiltinType::OwnedStr
            | BuiltinType::AtomicInt => None,
        }
    }

    /// The number of type arguments the name takes, read from [`BuiltinType::applied_ty`]: the
    /// smallest count it accepts, `0` for a name that takes none.
    pub(crate) fn arity(self) -> usize {
        (1..=2)
            .find(|&n| self.applied_ty(vec![Ty::Unknown; n]).is_some())
            .unwrap_or(0)
    }
}

impl BuiltinType {
    /// The std module that owns this type, or `None` for a global builtin (in scope with no
    /// import). A module-owned type is an ordinary member of its module: a program names it through
    /// an import (`import Shared from std.concurrency`, `concurrency.Shared`), under any alias.
    pub(crate) fn owner(self) -> Option<&'static str> {
        match self {
            BuiltinType::Int
            | BuiltinType::Float
            | BuiltinType::Bool
            | BuiltinType::Str
            | BuiltinType::Bytes
            | BuiltinType::ByteArray
            | BuiltinType::List
            | BuiltinType::Set
            | BuiltinType::Map
            | BuiltinType::Channel
            | BuiltinType::Range => None,
            BuiltinType::Iterator => super::graph_pass::std_protocol_owner(self.name()),
            BuiltinType::Socket | BuiltinType::Udp | BuiltinType::Listener => Some("std.net"),
            BuiltinType::Writer | BuiltinType::Reader => Some("std.io"),
            BuiltinType::Child => Some("std.process"),
            BuiltinType::Ptr | BuiltinType::OwnedStr => Some("std.ffi"),
            BuiltinType::Shared
            | BuiltinType::RwShared
            | BuiltinType::Atomic
            | BuiltinType::AtomicInt => Some("std.concurrency"),
        }
    }

    /// Whether a call of the type's name constructs one through a dedicated opcode (`Channel[T]()`,
    /// `Shared(v)`). The other builtin types have no constructor, or a prelude one.
    pub(crate) fn has_opcode_ctor(self) -> bool {
        Builtin::from_name(self.name()).is_some_and(|b| b.lowering() == Lowering::Opcode)
    }

    /// The global builtin type named `name` (one with no owning module).
    pub(crate) fn global(name: &str) -> Option<BuiltinType> {
        Self::from_name(name).filter(|b| b.owner().is_none())
    }
}

/// The std module that owns the builtin type named `name`: a module-owned [`BuiltinType`] or a
/// C width `std.ffi` declares. `None` for a global builtin and for every other name.
pub(crate) fn builtin_owner(name: &str) -> Option<&'static str> {
    match BuiltinType::from_name(name) {
        Some(b) => b.owner(),
        None => crate::native::ffi::is_declared_type(name).then_some("std.ffi"),
    }
}

/// Every module-owned builtin type name `module` owns (its own scope binds them).
pub(crate) fn module_builtins(module: &str) -> Vec<String> {
    let mut out: Vec<String> = BuiltinType::ALL
        .into_iter()
        .filter(|b| b.owner() == Some(module))
        .map(|b| b.name().to_string())
        .collect();
    if module == "std.ffi" {
        for d in crate::native::ffi::declared_types() {
            if !out.contains(&d.name) {
                out.push(d.name.clone());
            }
        }
    }
    out
}
