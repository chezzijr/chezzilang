//! base: the method table — what `recv.m(args)` runs, by (receiver row, method id). The compiler
//! interns each method name a call site spells into a [`MethodId`] and builds the table once per
//! program from the std decls (the generated `<Type>Method` enums, the bodied std methods), the
//! intrinsic protocol rows (`base::intrinsic`) and the program's own structs and enums. The VM reads
//! one dense entry per call; it decides nothing by name.

use crate::base::builtin_method::{
    AtomicIntMethod, AtomicMethod, BytearrayMethod, BytesMethod, ChannelMethod, ChildMethod,
    DECLARED_METHODS, FileMethod, FloatMethod, IntMethod, ListMethod, ListenerMethod, MapMethod,
    RwSharedMethod, RwSharedPrim, SetMethod, SharedMethod, SocketMethod, StrMethod,
    UdpSocketMethod,
};
use crate::base::hooks::{HOOKS, Hook, Unhooked, protocol_method};
use crate::base::intrinsic::{INTRINSIC_PROTO_METHODS, RecvKind};
use crate::base::op::Program;
use std::collections::HashMap;

/// A method name, interned by the compiler: the operand of `Op::CallMethod`, `Op::CallHook` and
/// `Op::DeferMethod`, and the column of the [`MethodTable`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct MethodId(pub u32);

/// The method names of one program, one id each: every name std declares on a builtin type or
/// protocol (so each has a column whether or not the program calls it), then each name a call site
/// spells.
#[derive(Debug, Clone, Default)]
pub struct MethodNames {
    names: Vec<String>,
    ids: HashMap<String, MethodId>,
}

impl MethodNames {
    /// The std names: the methods of each builtin type's decl and the one method of each protocol
    /// with a hook or an intrinsic row. A bodied protocol default is interned by the call site that
    /// spells it, so a program that never calls one carries no column for it.
    pub fn with_std() -> Self {
        let mut n = Self::default();
        for (_, bodyless, bodied) in DECLARED_METHODS {
            for m in bodyless.iter().chain(bodied.iter()) {
                n.intern(m);
            }
        }
        for row in HOOKS {
            n.intern(row.hook.method());
        }
        for u in Unhooked::ALL {
            n.intern(u.method());
        }
        n
    }

    pub fn intern(&mut self, name: &str) -> MethodId {
        if let Some(&id) = self.ids.get(name) {
            return id;
        }
        let id = MethodId(self.names.len() as u32);
        self.names.push(name.to_string());
        self.ids.insert(name.to_string(), id);
        id
    }

    pub fn get(&self, name: &str) -> Option<MethodId> {
        self.ids.get(name).copied()
    }

    pub fn name(&self, id: MethodId) -> &str {
        self.names.get(id.0 as usize).map_or("?", String::as_str)
    }

    pub fn len(&self) -> usize {
        self.names.len()
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }
}

/// The receiver rows of every kind but a user struct and a user enum, which get one row per type
/// after these ([`MethodTable::of_struct`], [`MethodTable::of_enum`]).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum MethodRow {
    /// An inline int and a boxed one (`Obj::BigInt`).
    Int,
    Float,
    Bool,
    Str,
    Bytes,
    ByteArray,
    List,
    Map,
    Set,
    Tuple,
    /// A fn value: a user fn or closure, a native or builtin fn, an `extern` fn.
    Func,
    Ptr,
    /// A capture cell (never a receiver: a read loads its value first).
    Cell,
    Channel,
    /// The `.iter()` cursor over a collection or a channel.
    Cursor,
    Generator,
    Module,
    Shared,
    RwShared,
    Atomic,
    AtomicInt,
    Socket,
    Listener,
    Udp,
    File,
    Child,
}

impl MethodRow {
    pub const ALL: [MethodRow; 26] = [
        MethodRow::Int,
        MethodRow::Float,
        MethodRow::Bool,
        MethodRow::Str,
        MethodRow::Bytes,
        MethodRow::ByteArray,
        MethodRow::List,
        MethodRow::Map,
        MethodRow::Set,
        MethodRow::Tuple,
        MethodRow::Func,
        MethodRow::Ptr,
        MethodRow::Cell,
        MethodRow::Channel,
        MethodRow::Cursor,
        MethodRow::Generator,
        MethodRow::Module,
        MethodRow::Shared,
        MethodRow::RwShared,
        MethodRow::Atomic,
        MethodRow::AtomicInt,
        MethodRow::Socket,
        MethodRow::Listener,
        MethodRow::Udp,
        MethodRow::File,
        MethodRow::Child,
    ];

    /// The builtin type this row is, as its std decl spells it (the `DECLARED_METHODS` and
    /// `Program::native_methods` key); `None` for a kind with no decl.
    pub fn type_name(self) -> Option<&'static str> {
        match self {
            MethodRow::Int => Some("int"),
            MethodRow::Float => Some("float"),
            MethodRow::Bool => Some("bool"),
            MethodRow::Str => Some("str"),
            MethodRow::Bytes => Some("bytes"),
            MethodRow::ByteArray => Some("bytearray"),
            MethodRow::List => Some("List"),
            MethodRow::Map => Some("Map"),
            MethodRow::Set => Some("Set"),
            MethodRow::Channel => Some("Channel"),
            MethodRow::Shared => Some("Shared"),
            MethodRow::RwShared => Some("RwShared"),
            MethodRow::Atomic => Some("Atomic"),
            MethodRow::AtomicInt => Some("AtomicInt"),
            MethodRow::Socket => Some("Socket"),
            MethodRow::Listener => Some("Listener"),
            MethodRow::Udp => Some("UdpSocket"),
            MethodRow::File => Some("File"),
            MethodRow::Child => Some("Child"),
            MethodRow::Ptr => Some("ptr"),
            MethodRow::Tuple
            | MethodRow::Func
            | MethodRow::Cell
            | MethodRow::Cursor
            | MethodRow::Generator
            | MethodRow::Module => None,
        }
    }

    /// The row of the builtin type `name`.
    pub fn of_type(name: &str) -> Option<MethodRow> {
        Self::ALL.into_iter().find(|r| r.type_name() == Some(name))
    }

    /// The bodyless std methods of this row's decl.
    fn natives(self) -> Vec<NativeArm> {
        fn all<T: Copy>(xs: &[T], f: fn(T) -> NativeArm) -> Vec<NativeArm> {
            xs.iter().map(|&x| f(x)).collect()
        }
        match self {
            MethodRow::Int => all(IntMethod::ALL, NativeArm::Int),
            MethodRow::Float => all(FloatMethod::ALL, NativeArm::Float),
            MethodRow::Str => all(StrMethod::ALL, NativeArm::Str),
            MethodRow::Bytes => all(BytesMethod::ALL, NativeArm::Bytes),
            MethodRow::ByteArray => all(BytearrayMethod::ALL, NativeArm::ByteArray),
            MethodRow::List => all(ListMethod::ALL, NativeArm::List),
            MethodRow::Map => all(MapMethod::ALL, NativeArm::Map),
            MethodRow::Set => all(SetMethod::ALL, NativeArm::Set),
            MethodRow::Channel => all(ChannelMethod::ALL, NativeArm::Channel),
            MethodRow::Shared => all(SharedMethod::ALL, NativeArm::Shared),
            MethodRow::RwShared => {
                let mut v = all(RwSharedMethod::ALL, NativeArm::RwShared);
                v.extend(all(RwSharedPrim::ALL, NativeArm::RwSharedPrim));
                v
            }
            MethodRow::Atomic => all(AtomicMethod::ALL, NativeArm::Atomic),
            MethodRow::AtomicInt => all(AtomicIntMethod::ALL, NativeArm::AtomicInt),
            MethodRow::Socket => all(SocketMethod::ALL, NativeArm::Socket),
            MethodRow::Listener => all(ListenerMethod::ALL, NativeArm::Listener),
            MethodRow::Udp => all(UdpSocketMethod::ALL, NativeArm::Udp),
            MethodRow::File => all(FileMethod::ALL, NativeArm::File),
            MethodRow::Child => all(ChildMethod::ALL, NativeArm::Child),
            MethodRow::Bool
            | MethodRow::Tuple
            | MethodRow::Func
            | MethodRow::Ptr
            | MethodRow::Cell
            | MethodRow::Cursor
            | MethodRow::Generator
            | MethodRow::Module => Vec::new(),
        }
    }

    /// The row's own intrinsic methods, which win over every other entry of the name: a
    /// collection's `iter` (a fresh cursor), a cursor's and a generator's `iter` (itself) and
    /// `next`.
    fn specials(self) -> &'static [(Hook, Intrinsic)] {
        match self {
            MethodRow::Str
            | MethodRow::Bytes
            | MethodRow::ByteArray
            | MethodRow::List
            | MethodRow::Map
            | MethodRow::Set
            | MethodRow::Channel => &[(Hook::Iter, Intrinsic::CollectionIter)],
            MethodRow::Cursor => &[
                (Hook::Iter, Intrinsic::SelfIter),
                (Hook::Next, Intrinsic::CursorNext),
            ],
            MethodRow::Generator => &[
                (Hook::Iter, Intrinsic::SelfIter),
                (Hook::Next, Intrinsic::GenNext),
            ],
            MethodRow::Int
            | MethodRow::Float
            | MethodRow::Bool
            | MethodRow::Tuple
            | MethodRow::Func
            | MethodRow::Ptr
            | MethodRow::Cell
            | MethodRow::Module
            | MethodRow::Shared
            | MethodRow::RwShared
            | MethodRow::Atomic
            | MethodRow::AtomicInt
            | MethodRow::Socket
            | MethodRow::Listener
            | MethodRow::Udp
            | MethodRow::File
            | MethodRow::Child => &[],
        }
    }
}

/// The table rows an intrinsic row of a [`RecvKind`] lands in.
pub enum KindRows {
    Fixed(&'static [MethodRow]),
    /// Every user struct's row.
    Structs,
    /// Every enum's row (`Option` and `Result` are enums at run time).
    Enums,
    /// A protocol value is its concrete witness at run time: the witness's own row answers.
    Witness,
}

impl RecvKind {
    pub fn method_rows(self) -> KindRows {
        match self {
            RecvKind::Int => KindRows::Fixed(&[MethodRow::Int]),
            RecvKind::Float => KindRows::Fixed(&[MethodRow::Float]),
            RecvKind::Bool => KindRows::Fixed(&[MethodRow::Bool]),
            RecvKind::Str => KindRows::Fixed(&[MethodRow::Str]),
            RecvKind::Bytes => KindRows::Fixed(&[MethodRow::Bytes]),
            RecvKind::ByteArray => KindRows::Fixed(&[MethodRow::ByteArray]),
            RecvKind::List => KindRows::Fixed(&[MethodRow::List]),
            RecvKind::Map => KindRows::Fixed(&[MethodRow::Map]),
            RecvKind::Set => KindRows::Fixed(&[MethodRow::Set]),
            RecvKind::Tuple => KindRows::Fixed(&[MethodRow::Tuple]),
            RecvKind::Func => KindRows::Fixed(&[MethodRow::Func]),
            RecvKind::Channel => KindRows::Fixed(&[MethodRow::Channel]),
            RecvKind::Cursor => KindRows::Fixed(&[MethodRow::Cursor, MethodRow::Generator]),
            RecvKind::Shared => KindRows::Fixed(&[MethodRow::Shared]),
            RecvKind::RwShared => KindRows::Fixed(&[MethodRow::RwShared]),
            RecvKind::Atomic => KindRows::Fixed(&[MethodRow::Atomic, MethodRow::AtomicInt]),
            RecvKind::Socket => KindRows::Fixed(&[MethodRow::Socket]),
            RecvKind::File => KindRows::Fixed(&[MethodRow::File]),
            RecvKind::Handle => KindRows::Fixed(&[
                MethodRow::Listener,
                MethodRow::Udp,
                MethodRow::Child,
                MethodRow::Ptr,
            ]),
            RecvKind::Struct => KindRows::Structs,
            RecvKind::Enum | RecvKind::Option | RecvKind::Result => KindRows::Enums,
            RecvKind::Protocol => KindRows::Witness,
        }
    }
}

/// A bodyless std method: the variant of its type's generated enum.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NativeArm {
    Int(IntMethod),
    Float(FloatMethod),
    Str(StrMethod),
    Bytes(BytesMethod),
    ByteArray(BytearrayMethod),
    List(ListMethod),
    Map(MapMethod),
    Set(SetMethod),
    Channel(ChannelMethod),
    Shared(SharedMethod),
    RwShared(RwSharedMethod),
    RwSharedPrim(RwSharedPrim),
    Atomic(AtomicMethod),
    AtomicInt(AtomicIntMethod),
    Socket(SocketMethod),
    Listener(ListenerMethod),
    Udp(UdpSocketMethod),
    File(FileMethod),
    Child(ChildMethod),
}

impl NativeArm {
    pub fn name(self) -> &'static str {
        match self {
            NativeArm::Int(m) => m.name(),
            NativeArm::Float(m) => m.name(),
            NativeArm::Str(m) => m.name(),
            NativeArm::Bytes(m) => m.name(),
            NativeArm::ByteArray(m) => m.name(),
            NativeArm::List(m) => m.name(),
            NativeArm::Map(m) => m.name(),
            NativeArm::Set(m) => m.name(),
            NativeArm::Channel(m) => m.name(),
            NativeArm::Shared(m) => m.name(),
            NativeArm::RwShared(m) => m.name(),
            NativeArm::RwSharedPrim(m) => m.name(),
            NativeArm::Atomic(m) => m.name(),
            NativeArm::AtomicInt(m) => m.name(),
            NativeArm::Socket(m) => m.name(),
            NativeArm::Listener(m) => m.name(),
            NativeArm::Udp(m) => m.name(),
            NativeArm::File(m) => m.name(),
            NativeArm::Child(m) => m.name(),
        }
    }
}

/// A method a kind has with no declaration behind it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Intrinsic {
    /// A hook protocol's method answered by its operator's own worker (`x.add(y)` is `x + y`).
    Hook(Hook),
    /// `PathLike.as_path` on a `str` / `bytes` / `bytearray`.
    AsPath,
    /// A collection's or a channel's `iter`: a fresh cursor.
    CollectionIter,
    /// A cursor's or a generator's `iter`: itself.
    SelfIter,
    /// A cursor's `next`.
    CursorNext,
    /// A generator's `next`: resume it.
    GenNext,
    /// `module.f(args)`: the module's member, called as a value.
    ModuleMember,
}

impl Intrinsic {
    /// The method `protocol`'s intrinsic row promises: its hook's, or an unhooked protocol's.
    /// `None` for `Error`, whose method on a `str` is the native `str.error`.
    pub fn of_protocol(protocol: &str) -> Option<Intrinsic> {
        if let Some(row) = HOOKS.iter().find(|r| r.protocol == protocol) {
            return Some(Intrinsic::Hook(row.hook));
        }
        let u = Unhooked::ALL
            .into_iter()
            .find(|u| u.protocol() == protocol)?;
        match u {
            Unhooked::Error => None,
            Unhooked::PathLike => Some(Intrinsic::AsPath),
        }
    }
}

/// What one (row, method) runs.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MethodEntry {
    /// The kind has no such method: the call faults with the kind's miss text.
    Miss,
    /// A compiled body — a user struct's or enum's method, or a bodied std method of a builtin
    /// type — and the index of its home module.
    Proto {
        proto: u32,
        home: u32,
    },
    /// A fn-typed field of a struct, at this index, called as a value.
    Field(u32),
    /// A field of a type-erased declaration (`v: T`): it holds a function value for some
    /// instantiation, so the call reads the field and invokes it when callable. `then` is the
    /// entry the name had before the field (a same-named method, an inherited default, an
    /// intrinsic, or `Miss`): a non-callable field never shadows it.
    FieldOr {
        index: u32,
        then: FieldFallback,
    },
    Native(NativeArm),
    Intrinsic(Intrinsic),
}

/// The entry a [`MethodEntry::FieldOr`] runs when the field does not hold a callable value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FieldFallback {
    Miss,
    Proto { proto: u32, home: u32 },
    Native(NativeArm),
    Intrinsic(Intrinsic),
}

impl FieldFallback {
    /// The fallback equivalent of the entry a name already had. A field entry never nests.
    fn of(e: MethodEntry) -> Self {
        match e {
            MethodEntry::Miss => FieldFallback::Miss,
            MethodEntry::Proto { proto, home } => FieldFallback::Proto { proto, home },
            MethodEntry::Native(arm) => FieldFallback::Native(arm),
            MethodEntry::Intrinsic(which) => FieldFallback::Intrinsic(which),
            MethodEntry::Field(_) | MethodEntry::FieldOr { .. } => FieldFallback::Miss,
        }
    }
}

/// The dense (row, method id) table of one program. Rows are [`MethodRow::ALL`], then one per
/// struct `tid`, then one per enum; each row has one entry per [`MethodId`].
#[derive(Debug, Clone, Default)]
pub struct MethodTable {
    names: MethodNames,
    width: usize,
    entries: Vec<MethodEntry>,
    /// The number of struct rows (the struct `tid`s are dense `0..n_structs`).
    n_structs: usize,
    /// The row of each enum variant's enum, by `variant_id`.
    enum_rows: Vec<u32>,
}

impl MethodTable {
    /// Build the table of `program`, whose call sites interned `names`. Each row is filled from
    /// its weakest entry to its strongest, a later entry of a name replacing an earlier one: the
    /// std protocol defaults, the intrinsic rows, the native methods (or a struct's fn fields),
    /// the compiled bodies, the kind's own specials.
    pub fn build(program: &Program, names: MethodNames) -> MethodTable {
        let width = names.len();
        let fixed = MethodRow::ALL.len();
        let structs = program.struct_names.len();
        // One row per distinct enum, in first-variant order.
        let mut enum_keys: Vec<&str> = Vec::new();
        let mut enum_rows = Vec::with_capacity(program.variants_by_id.len());
        for v in &program.variants_by_id {
            let i = match enum_keys.iter().position(|k| *k == v.enum_name) {
                Some(i) => i,
                None => {
                    enum_keys.push(&v.enum_name);
                    enum_keys.len() - 1
                }
            };
            enum_rows.push((fixed + structs + i) as u32);
        }
        let rows = fixed + structs + enum_keys.len();
        let mut entries = vec![MethodEntry::Miss; rows * width];
        let mut set = |row: usize, name: &str, e: MethodEntry| {
            if let Some(id) = names.get(name) {
                entries[row * width + id.0 as usize] = e;
            }
        };
        let row_of = |r: MethodRow| r as usize;
        // The generated std-decl rows plus the hand rows for decl-less kinds.
        for (protocol, kind) in INTRINSIC_PROTO_METHODS {
            let rows: Vec<usize> = match kind.method_rows() {
                KindRows::Fixed(rs) => rs.iter().map(|r| row_of(*r)).collect(),
                KindRows::Structs => (0..structs).map(|tid| fixed + tid).collect(),
                KindRows::Enums => (0..enum_keys.len()).map(|i| fixed + structs + i).collect(),
                KindRows::Witness => Vec::new(),
            };
            if let (Some(method), Some(which)) =
                (protocol_method(protocol), Intrinsic::of_protocol(protocol))
            {
                let e = MethodEntry::Intrinsic(which);
                for &r in &rows {
                    set(r, method, e);
                }
            }
            // A bodied protocol default (`Eq.ne`, `Sized.is_empty`) is a method a `[T: Eq]` bound
            // admits, so every row this protocol grants carries it. A listing type's row gets the
            // same entry from `inherited_defaults_of`; a later stage keeps its own method.
            for (p, m, proto) in &program.protocol_defaults {
                if p.as_str() != *protocol {
                    continue;
                }
                let Some(&home) = program.proto_home.get(*proto) else {
                    continue;
                };
                let e = MethodEntry::Proto {
                    proto: *proto as u32,
                    home: home as u32,
                };
                let own_name = super::provider_name::protocol_default_provider(p, m);
                for &r in &rows {
                    set(r, m, e);
                    set(r, &own_name, e);
                }
            }
        }
        // The native methods, then the bodied std methods, then the row's specials.
        for r in MethodRow::ALL {
            for arm in r.natives() {
                set(row_of(r), arm.name(), MethodEntry::Native(arm));
            }
        }
        for (ty, ms) in &program.native_methods {
            let Some(r) = MethodRow::of_type(ty) else {
                continue;
            };
            let ty_home = program.native_home.get(ty).copied().unwrap_or(0);
            for (m, &proto) in ms {
                let home = program.proto_home.get(proto).copied().unwrap_or(ty_home) as u32;
                set(
                    row_of(r),
                    m,
                    MethodEntry::Proto {
                        proto: proto as u32,
                        home,
                    },
                );
            }
        }
        for r in MethodRow::ALL {
            for (hook, which) in r.specials() {
                set(row_of(r), hook.method(), MethodEntry::Intrinsic(*which));
            }
        }
        // A module's every column is its member of the name.
        let module = row_of(MethodRow::Module);
        for id in 0..width {
            entries[module * width + id] = MethodEntry::Intrinsic(Intrinsic::ModuleMember);
        }
        // A builtin's own method of a default's name overrides it: std writes both.
        for (p, m, _) in &program.protocol_defaults {
            let own_name = super::provider_name::protocol_default_provider(p, m);
            let (Some(default), Some(own)) = (names.get(&own_name), names.get(m)) else {
                continue;
            };
            for row in 0..fixed {
                let at = row * width;
                if !matches!(entries[at + default.0 as usize], MethodEntry::Miss) {
                    entries[at + default.0 as usize] = entries[at + own.0 as usize];
                }
            }
        }
        // Each struct: its methods (own or inherited) first, then its fields. A field read as a
        // value is not in this table; a CALL of its name reads the field and invokes it when it
        // holds a function, so a callable field shadows a method/default of the name, while a data
        // field falls back to it. A definitely-fn field needs no fallback.
        for (tid, key) in program.struct_names.iter().enumerate() {
            let Some(def) = program.structs.get(&**key) else {
                continue;
            };
            let row = fixed + tid;
            for (m, &proto) in &def.methods {
                if let Some(id) = names.get(m) {
                    let home = program
                        .proto_home
                        .get(proto)
                        .copied()
                        .unwrap_or(def.module_idx) as u32;
                    entries[row * width + id.0 as usize] = MethodEntry::Proto {
                        proto: proto as u32,
                        home,
                    };
                }
            }
            for (i, f) in def.fields.iter().enumerate() {
                let Some(id) = names.get(f) else {
                    continue;
                };
                let slot = row * width + id.0 as usize;
                entries[slot] = if def.fn_fields.contains(f) {
                    MethodEntry::Field(i as u32)
                } else {
                    MethodEntry::FieldOr {
                        index: i as u32,
                        then: FieldFallback::of(entries[slot]),
                    }
                };
            }
        }
        // Each enum: its methods.
        for (i, key) in enum_keys.iter().enumerate() {
            let Some(ms) = program.enum_methods.get(*key) else {
                continue;
            };
            let row = fixed + structs + i;
            let ty_home = program.enum_home.get(*key).copied().unwrap_or(0);
            for (m, &proto) in ms {
                if let Some(id) = names.get(m) {
                    let home = program.proto_home.get(proto).copied().unwrap_or(ty_home) as u32;
                    entries[row * width + id.0 as usize] = MethodEntry::Proto {
                        proto: proto as u32,
                        home,
                    };
                }
            }
        }
        MethodTable {
            names,
            width,
            entries,
            n_structs: structs,
            enum_rows,
        }
    }

    pub fn names(&self) -> &MethodNames {
        &self.names
    }

    pub fn name(&self, id: MethodId) -> &str {
        self.names.name(id)
    }

    fn at(&self, row: usize, id: MethodId) -> MethodEntry {
        self.entries
            .get(row * self.width + id.0 as usize)
            .copied()
            .unwrap_or(MethodEntry::Miss)
    }

    pub fn fixed(&self, row: MethodRow, id: MethodId) -> MethodEntry {
        self.at(row as usize, id)
    }

    pub fn of_struct(&self, tid: u32, id: MethodId) -> MethodEntry {
        self.at(MethodRow::ALL.len() + tid as usize, id)
    }

    pub fn of_enum(&self, variant_id: u32, id: MethodId) -> MethodEntry {
        match self.enum_rows.get(variant_id as usize) {
            Some(&row) => self.at(row as usize, id),
            None => MethodEntry::Miss,
        }
    }

    /// Every proto a compiled body answers `method` for, over the struct rows then the enum rows,
    /// distinct by pid. `None` (the generic `host_method` path) when the set is empty or when any
    /// row — fixed (except `Module`, whose every column is a member intrinsic and never a
    /// `CallMethod` receiver), struct or enum — resolves the method to a non-`Miss` entry outside
    /// that set (a native, an intrinsic, a field, a foreign proto): a site that inlined such a
    /// method's pids would dispatch a shape it cannot lower straight to a deopt. One owner of
    /// "which shapes this method id runs an inlinable body on": the JIT's inline cap and its
    /// per-implementor arms read it. A protocol default proto is shared by many shapes, so a
    /// repeated pid keeps its first row.
    pub fn implementors(&self, id: MethodId) -> Option<Vec<crate::base::op::ProtoId>> {
        let mut pids: Vec<crate::base::op::ProtoId> = Vec::new();
        let mut collect = |entry: MethodEntry| {
            if let MethodEntry::Proto { proto, .. } = entry {
                let pid = proto as crate::base::op::ProtoId;
                if !pids.contains(&pid) {
                    pids.push(pid);
                }
            }
        };
        for tid in 0..self.n_structs {
            collect(self.of_struct(tid as u32, id));
        }
        for vid in 0..self.enum_rows.len() {
            collect(self.of_enum(vid as u32, id));
        }
        if pids.is_empty() {
            return None;
        }
        let clean = |entry: MethodEntry| match entry {
            MethodEntry::Miss => true,
            MethodEntry::Proto { proto, .. } => pids.contains(&(proto as crate::base::op::ProtoId)),
            MethodEntry::Native(_)
            | MethodEntry::Intrinsic(_)
            | MethodEntry::Field(_)
            | MethodEntry::FieldOr { .. } => false,
        };
        if !MethodRow::ALL
            .iter()
            .filter(|row| **row != MethodRow::Module)
            .all(|&row| clean(self.fixed(row, id)))
        {
            return None;
        }
        if !(0..self.n_structs).all(|tid| clean(self.of_struct(tid as u32, id))) {
            return None;
        }
        if !(0..self.enum_rows.len()).all(|vid| clean(self.of_enum(vid as u32, id))) {
            return None;
        }
        Some(pids)
    }
}
