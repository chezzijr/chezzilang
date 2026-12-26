//! base: the intrinsic protocol rows — which built-in receiver kind satisfies which std protocol.
//! Decl-backed rows are generated from the std native-struct lists; hand rows cover decl-less kinds.
//! The checker grants by them (`checker::proto`) and the VM's method table answers by them
//! (`base::method_table`): one copy, read by both.

use crate::native::std_embed::DECLARED_PROTO_METHODS;
use std::sync::LazyLock;

/// **The intrinsic-grant ↔ runtime-arm pairing table (W6-3's structural ratchet).**
///
/// One row per `(protocol, receiver-kind)` a built-in is granted conformance to
/// *intrinsically* — i.e. with NO user method behind it — by the `Checker::grant_intrinsic`
/// early-outs in `Checker::satisfies_args_d`. A row is a PROMISE that **an erased generic body under
/// that bound** (`fn f[T: Eq](x: T)` calling `x.eq(y)`) may CALL that method on that receiver kind, so
/// each row MUST be **callable at runtime** or the program type-checks and then faults `has no method`
/// (bug-hunt wave-6 W6-3, the check-OK-then-run-fault class).
///
/// **The erased bound is the whole of the promise — a row does NOT make the method callable on a bare
/// PROTOCOL-TYPED receiver.** `s.eq(t)` where `s: Shape` is `type Shape has no method 'eq'`, and that
/// rejection is correct: it is the object-safety rule (a protocol-typed value only offers the methods
/// its own protocol declares), not a gap in this table. The distinction matters for the
/// `("Eq", RecvKind::Protocol)` row, whose receiver KIND is itself a protocol: what it grants is
/// `T = <some protocol>` satisfying `Eq` inside an erased `[T: Eq]` body, where the concrete witness
/// settles the answer at runtime.
///
/// **Keyed on the receiver KIND, not just the protocol** — that is the axis W6-3 actually failed on:
/// `compare`/`str` *were* paired, but their `Vm::do_method_call` interceptions were type-gated
/// narrower than the checker's grant set, so boxed scalars fell through. A
/// protocol-keyed table cannot express, and so cannot enforce, that obligation. The kind string is
/// `Checker::intrinsic_recv_kind`'s classification of the granted `Ty` (`"?"` for an unclassified
/// one, which matches no row and therefore trips the assert).
///
/// A row of a protocol with no type parameters is also a METHOD of the receiver kind, callable
/// directly (`(5).str()`, wave 24 F4): `Checker::intrinsic_method` reads it.
///
/// The VM's method table reads these rows: each row puts the protocol's method in the row of
/// each runtime kind `RecvKind::method_rows` names (`base::method_table::MethodTable::build`), and
/// the kind's own entries (a native method, `iter` on a collection, `next` and `iter` on a cursor)
/// come before it. A row with no entry fails `tests/method_dispatch_grid.rs`.
///
/// The pairing is enforced three ways, so a NEW grant cannot silently skip its runtime arm:
/// * a bare `return Ok(())` in `satisfies_args_d` does not COMPILE — the success type is `Grant`,
///   whose only constructors are `Checker::grant_intrinsic` (which consults this table) and
///   `Grant::no_intrinsic_method` (documented for the arms that grant no callable method);
/// * `grant_intrinsic` `debug_assert`s that the `(protocol, kind)` it is granting has a row here (or
///   in `INTRINSIC_UNPAIRED`) — so widening a grant to one more TYPE fails the suite;
/// * `vm::tests::intrinsic_grants_all_have_vm_arms` type-checks AND runs a generated probe per row on
///   the VM, so a row must be genuinely granted *and* genuinely callable.
///
/// A row promises the one method its protocol's std decl declares itself (`hooks::protocol_method`);
/// an `IndexSet` row's `index` is the embedded `Index`'s, promised by that protocol's row.
/// `"struct"` is a coarsening — the `Iterable`/`Iterator` grants are only for a struct with `iter`/`next`
/// — so the probe receiver for that kind is one struct that satisfies both at once.
///
/// **Stays reserved-protocol-only.** A built-in satisfies a protocol only from its std declared
/// list, so a user protocol is never a row here (every row key is a std protocol name, see
/// `is_std_protocol`). That grant goes through `Grant::no_intrinsic_method`, not this table,
/// because the method behind it is a REAL native method with a runtime arm already, not a promise
/// this ratchet needs to police.
const HAND_INTRINSIC_PROTO_METHODS: &[(&str, RecvKind)] = &[
    // Tuple: element-wise ordering and hashing, structural equality and display.
    ("Comparable", RecvKind::Tuple),
    ("Eq", RecvKind::Tuple),
    ("Stringable", RecvKind::Tuple),
    ("Hashable", RecvKind::Tuple),
    // Declared structs and enums get structural equality and display for free. A struct that owns a
    // cursor also gets the iteration rows; the checker's structural arms decide which structs qualify.
    ("Eq", RecvKind::Struct),
    ("Eq", RecvKind::Enum),
    ("Stringable", RecvKind::Struct),
    ("Stringable", RecvKind::Enum),
    ("Iterable", RecvKind::Struct),
    ("Iterator", RecvKind::Struct),
    // The two carriers and the builtin cursor have no native-struct declaration of their own.
    ("Eq", RecvKind::Option),
    ("Eq", RecvKind::Result),
    ("Eq", RecvKind::Cursor),
    ("Stringable", RecvKind::Option),
    ("Stringable", RecvKind::Result),
    ("Stringable", RecvKind::Cursor),
    ("Iterable", RecvKind::Cursor),
    ("Iterator", RecvKind::Cursor),
    // Fn and protocol values compare by identity / their concrete witness and stringify intrinsically.
    ("Eq", RecvKind::Func),
    ("Eq", RecvKind::Protocol),
    ("Stringable", RecvKind::Func),
    ("Stringable", RecvKind::Protocol),
    // The native-handle coarsening includes `ptr`, which has no declaration. Decl-backed handle types
    // list these protocols too, but their rows stay here so `ptr` has exactly the same runtime surface.
    ("Eq", RecvKind::Handle),
    ("Stringable", RecvKind::Handle),
];

/// All intrinsic rows: the std native-struct lists, generated by `chezzi-native/build.rs`, plus the
/// hand rows above for kinds with no decl. Materialized once so every reader sees the same slice-shaped
/// table while `std/*.chz` remains the only owner of decl-backed grants.
static INTRINSIC_ROWS: LazyLock<Vec<(&'static str, RecvKind)>> = LazyLock::new(|| {
    HAND_INTRINSIC_PROTO_METHODS
        .iter()
        .copied()
        .chain(DECLARED_PROTO_METHODS.iter().map(|(protocol, kind_name)| {
            let kind = RecvKind::ALL
                .into_iter()
                .find(|kind| kind.name() == *kind_name)
                .unwrap_or_else(|| panic!("unknown generated receiver kind {kind_name}"));
            (*protocol, kind)
        }))
        .collect()
});

/// Slice-shaped access to [`INTRINSIC_ROWS`]. Existing readers keep their `iter`, `contains` and
/// `for … in INTRINSIC_PROTO_METHODS` forms; the generated rows are not a second public table to read.
#[derive(Clone, Copy, Debug)]
pub struct IntrinsicProtoMethods;

pub const INTRINSIC_PROTO_METHODS: IntrinsicProtoMethods = IntrinsicProtoMethods;

impl IntrinsicProtoMethods {
    pub fn iter(&self) -> std::slice::Iter<'static, (&'static str, RecvKind)> {
        INTRINSIC_ROWS.iter()
    }

    pub fn contains(&self, row: &(&str, RecvKind)) -> bool {
        INTRINSIC_ROWS.contains(row)
    }
}

impl IntoIterator for IntrinsicProtoMethods {
    type Item = &'static (&'static str, RecvKind);
    type IntoIter = std::slice::Iter<'static, (&'static str, RecvKind)>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// The one list of receiver kinds `INTRINSIC_PROTO_METHODS` is indexed by: the granted `Ty`'s
/// built-in shape, at the granularity the runtime dispatches on. `RecvKind::ALL` drives the VM
/// probe and the operator/bound grid; `recv_kind_all_lists_every_variant` pins it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecvKind {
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
    Struct,
    Cursor,
    Enum,
    Option,
    Result,
    Func,
    Protocol,
    Channel,
    Shared,
    RwShared,
    Atomic,
    /// A `Socket` and a `File`: handles whose std list names more than `Eq` and `Stringable`.
    Socket,
    File,
    /// Every other native handle, which `==` compares by its core (`Identity::Core` in
    /// `vm/heap.rs`): a `Listener`, `UdpSocket`, `Child` and `ptr`.
    Handle,
}

impl RecvKind {
    pub const ALL: [RecvKind; 24] = [
        RecvKind::Int,
        RecvKind::Float,
        RecvKind::Bool,
        RecvKind::Str,
        RecvKind::Bytes,
        RecvKind::ByteArray,
        RecvKind::List,
        RecvKind::Map,
        RecvKind::Set,
        RecvKind::Tuple,
        RecvKind::Struct,
        RecvKind::Cursor,
        RecvKind::Enum,
        RecvKind::Option,
        RecvKind::Result,
        RecvKind::Func,
        RecvKind::Protocol,
        RecvKind::Channel,
        RecvKind::Shared,
        RecvKind::RwShared,
        RecvKind::Atomic,
        RecvKind::Socket,
        RecvKind::File,
        RecvKind::Handle,
    ];

    /// A kind with no element types and no declared methods: its row alone decides a protocol
    /// with no type parameters.
    pub fn is_scalar(self) -> bool {
        match self {
            RecvKind::Int
            | RecvKind::Float
            | RecvKind::Bool
            | RecvKind::Str
            | RecvKind::Bytes
            | RecvKind::ByteArray => true,
            RecvKind::List
            | RecvKind::Map
            | RecvKind::Set
            | RecvKind::Tuple
            | RecvKind::Struct
            | RecvKind::Cursor
            | RecvKind::Enum
            | RecvKind::Option
            | RecvKind::Result
            | RecvKind::Func
            | RecvKind::Protocol
            | RecvKind::Channel
            | RecvKind::Shared
            | RecvKind::RwShared
            | RecvKind::Atomic
            | RecvKind::Socket
            | RecvKind::File
            | RecvKind::Handle => false,
        }
    }

    pub fn name(self) -> &'static str {
        // Display below reads this; keep the match exhaustive.
        match self {
            RecvKind::Int => "int",
            RecvKind::Float => "float",
            RecvKind::Bool => "bool",
            RecvKind::Str => "str",
            RecvKind::Bytes => "bytes",
            RecvKind::ByteArray => "bytearray",
            RecvKind::List => "list",
            RecvKind::Map => "map",
            RecvKind::Set => "set",
            RecvKind::Tuple => "tuple",
            RecvKind::Struct => "struct",
            RecvKind::Cursor => "cursor",
            RecvKind::Enum => "enum",
            RecvKind::Option => "option",
            RecvKind::Result => "result",
            RecvKind::Func => "func",
            RecvKind::Protocol => "protocol",
            RecvKind::Channel => "channel",
            RecvKind::Shared => "shared",
            RecvKind::RwShared => "rwshared",
            RecvKind::Atomic => "atomic",
            RecvKind::Socket => "socket",
            RecvKind::File => "file",
            RecvKind::Handle => "handle",
        }
    }
}

impl std::fmt::Display for RecvKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

/// Intrinsic grants that have NO runtime arm and CANNOT get one — a KNOWN check-OK/run-fault, kept
/// here (rather than silently absent) so the carve-out is asserted instead of rotting.
///
/// **Currently none.** W6-3b retired the only entry: `Iterator[E]`'s `next` used to be granted to every
/// RAW collection (the grant was keyed on the old can-be-iterated predicate), but `next` is stateful
/// and a raw collection holds no cursor position, so it check-OK'd and then faulted. The fix was the
/// coherent one — narrow the checker grant to real cursors/generators/`next`-structs (see
/// `satisfies_args_d`'s `Iterator` arm); a raw collection satisfies only `Iterable`.
///
/// The const and both `vm::tests` loops over it stay so the ratchet RE-ARMS the moment a new unpairable
/// grant is added: registering a row here (instead of in `INTRINSIC_PROTO_METHODS`) is the only way to
/// ship a grant with no runtime arm, and `vm::tests::intrinsic_grants_all_have_vm_arms` then asserts the
/// row is still granted and STILL faults.
pub const INTRINSIC_UNPAIRED: &[(&str, RecvKind)] = &[];
