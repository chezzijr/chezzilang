//! VM values: an 8-byte int-favoring pointer-tagged word.
//!
//! `Value` is `Copy` and exactly one machine word (8 bytes), so the operand stack is a cheap
//! `Vec<Value>` with good cache density across every `Value`-holding container (stack, `List`,
//! `Struct.fields`, `Map`/`Set` entries, `Closure.captured`, `Iter.items`).
//!
//! ## Tag layout (single source of truth)
//! ```text
//! bit0 = 1          → Int   : (n << 1) | 1   ; recover (v as i64) >> 1 ; inline range ±2^62
//! bit0 = 0, low3 =
//!    000            → Obj   : (gcref as u64) << 3            ; recover (v >> 3) as u32
//!    x10            → Float : the double's own bits, rotated (Ruby's "flonum"); see below
//!    100            → bits 3-5 say what:
//!                      0b000_100 → NIL, 0b001_100 → FALSE, 0b010_100 → TRUE,
//!                      0b011_100 → UNINIT (let slot not yet run; bits 6.. carry its line)
//!                      0b100_100 → boxed Float (bits 6.. carry the `Obj::FloatBox` handle)
//! ```
//!
//! **Inline floats.** Bits 60-62 of a double (the top of its exponent) are 011 or 100 for every
//! magnitude from about 1.73e-77 to 2.31e77. Rotating the double left by 3 puts the sign and two of
//! those bits in the low three; the last two are then implied by bit 63 (the old bit 60), so the tag
//! `10` replaces them. `+0.0` takes the word that `0x3000_0000_0000_0000` would have, and that one
//! double is boxed. NaN, both infinities, `-0.0` and every magnitude outside the range are boxed.
//!
//! An int outside ±2^62 is heap-boxed as [`super::heap::Obj::BigInt`] (an **Obj**-tagged `Value`);
//! a float that does not fit inline as [`super::heap::Obj::FloatBox`]. Both are GC leaves. Construct
//! ints via [`super::Vm::make_int`] and floats via [`super::Vm::make_float`] (they may need the heap);
//! read them back via [`super::Vm::int_of`] / [`super::Vm::float_of`].
//!
//! The canonical-representation invariant: a given i64 or f64 is inline iff it fits, boxed otherwise —
//! never both. So an inline `Int` and a boxed `BigInt` are never value-equal. Floats have one
//! exception, `0.0` (inline) == `-0.0` (boxed), and boxed floats are per-alloc handles, so
//! equality/hash MUST compare the unwrapped f64, never the word.
//!
//! NOTE: the derived `PartialEq` compares the raw word — it is **not** the language `==` (two
//! independently-boxed equal floats have different words). Use `Vm::values_equal` for language `==`.

/// A handle into the GC heap (a slot number of the heap's slab, `vm/heap_slab.rs`). `Copy`, so duplicating an `Obj` `Value` aliases
/// the same heap object — preserving by-reference sharing for lists / structs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GcRef(pub u32);

/// A runtime value: one 8-byte pointer-tagged word. See the module doc for the tag layout.
#[derive(Clone, Copy, PartialEq)]
pub struct Value(u64);

// One aligned word, so a racy read or write of a slot never tears (Go parity, M2.5).
const _: () = assert!(size_of::<Value>() == 8 && align_of::<Value>() == 8);

const TAG_INT_BIT: u64 = 1;
const TAG_MASK: u64 = 0b111;
const TAG_OBJ: u64 = 0b000;
pub(super) const FLOAT_MASK: u64 = 0b11;
pub(super) const TAG_FLOAT: u64 = 0b10;
/// The mask and payload shift of a tag-100 word: its sub-tag is bits 3-5.
const IMM_MASK: u64 = 0b111_111;
const IMM_SHIFT: u32 = 6;
const NIL: u64 = 0b000_100;
const FALSE: u64 = 0b001_100;
const TRUE: u64 = 0b010_100;
const UNINIT: u64 = 0b011_100;
const BOXED_FLOAT: u64 = 0b100_100;
/// The word of `+0.0`, and the one double in the inline range whose word it takes.
pub(super) const FLOAT_ZERO: u64 = 0x8000_0000_0000_0002;
pub(super) const FLOAT_ZERO_CLASH: u64 = 0x3000_0000_0000_0000;

impl Value {
    /// Largest i64 stored inline (larger boxes as `Obj::BigInt`). Inclusive.
    pub const INT_MAX_INLINE: i64 = (1 << 62) - 1;
    /// Smallest i64 stored inline (smaller boxes as `Obj::BigInt`). Inclusive.
    pub const INT_MIN_INLINE: i64 = -(1 << 62);

    /// Construct an **inline** int. `debug_assert`s the value fits the ±2^62 inline range — for a
    /// possibly-wide int use [`super::Vm::make_int`], which boxes out-of-range values.
    #[inline]
    pub fn int(n: i64) -> Value {
        debug_assert!(
            (Self::INT_MIN_INLINE..=Self::INT_MAX_INLINE).contains(&n),
            "Value::int out of inline range ({n}); use Vm::make_int for wide ints"
        );
        // Encode on the bit pattern: `n << 1` overflows i64 for n = 2^62 and panics in debug.
        Value(((n as u64) << 1) | TAG_INT_BIT)
    }
    #[inline]
    pub fn bool(b: bool) -> Value {
        Value(if b { TRUE } else { FALSE })
    }
    /// The raw word, for `RVec` slot storage (`vm/rvec.rs`).
    #[inline]
    pub(super) fn to_bits(self) -> u64 {
        self.0
    }
    /// A word that [`to_bits`](Value::to_bits) returned, back as the value.
    #[inline]
    pub(super) fn from_bits(bits: u64) -> Value {
        Value(bits)
    }
    #[inline]
    pub fn nil() -> Value {
        Value(NIL)
    }
    /// The marker a top-level `let` slot holds until its statement runs (TICKET-183). The payload
    /// is the let's source line, so a read-before-initialization fault names it with no lookup. It
    /// never leaves a module slot: `Op::GetGlobalSlot` and the `GetCaptured` home fallback fault on
    /// it, and a task reads the run's one slot (M3.1), so it faults there too.
    #[inline]
    pub fn uninit(line: u32) -> Value {
        Value(((line as u64) << IMM_SHIFT) | UNINIT)
    }
    #[inline]
    pub fn is_uninit(self) -> bool {
        self.0 & IMM_MASK == UNINIT
    }
    /// The let line an [`Value::uninit`] marker carries.
    #[inline]
    pub fn uninit_line(self) -> u32 {
        (self.0 >> IMM_SHIFT) as u32
    }
    #[inline]
    pub fn obj(r: GcRef) -> Value {
        Value((r.0 as u64) << Self::OBJ_SHIFT | TAG_OBJ)
    }
    /// A boxed float: a `Value` pointing at an `Obj::FloatBox`. Its own tag makes `is_float` heap-free.
    #[inline]
    pub fn float_ref(r: GcRef) -> Value {
        Value((r.0 as u64) << IMM_SHIFT | BOXED_FLOAT)
    }
    /// The inline word of `f`, or `None` when `f` needs a box ([`super::Vm::make_float`] makes it).
    #[inline]
    pub fn float_inline(f: f64) -> Option<Value> {
        let bits = f.to_bits();
        // Bits 60-62 are 011 or 100 iff adding 1 to them gives 10x.
        if ((bits >> 60) + 1) & 0b110 == 0b100 && bits != FLOAT_ZERO_CLASH {
            Some(Value(bits.rotate_left(3) & !FLOAT_MASK | TAG_FLOAT))
        } else if bits == 0 {
            Some(Value(FLOAT_ZERO))
        } else {
            None
        }
    }
    /// The f64 iff this is an inline float, else `None` (a boxed float yields `None`).
    #[inline]
    pub fn as_float_inline(self) -> Option<f64> {
        if self.0 & FLOAT_MASK != TAG_FLOAT {
            None
        } else if self.0 == FLOAT_ZERO {
            Some(0.0)
        } else {
            // Bits 60-62 were 011 when bit 63 is set and 100 when it is clear.
            let top = 2 - (self.0 >> 63);
            Some(f64::from_bits((self.0 & !FLOAT_MASK | top).rotate_right(3)))
        }
    }
    /// The handle of the `Obj::FloatBox` iff this is a boxed float, else `None`.
    #[inline]
    pub fn boxed_float_ref(self) -> Option<GcRef> {
        if self.0 & IMM_MASK == BOXED_FLOAT {
            Some(GcRef((self.0 >> IMM_SHIFT) as u32))
        } else {
            None
        }
    }

    /// `(mask, tag)` of an object reference, for compiled code: the word is `slot << OBJ_SHIFT`.
    #[cfg(feature = "jit")]
    pub(super) const OBJ: (u64, u64) = (TAG_MASK, TAG_OBJ);
    /// `(mask, tag)` of a boxed float, for compiled code.
    #[cfg(feature = "jit")]
    pub(super) const BOX_OF_FLOAT: (u64, u64) = (IMM_MASK, BOXED_FLOAT);
    /// Where the heap slot of an object reference starts in the word.
    pub(super) const OBJ_SHIFT: u32 = 3;
    /// `(mask, tag)` of an [`Value::uninit`] marker, for compiled code.
    #[cfg(feature = "jit")]
    pub(super) const UNINIT: (u64, u64) = (IMM_MASK, UNINIT);

    #[inline]
    pub fn is_int(self) -> bool {
        self.0 & TAG_INT_BIT == TAG_INT_BIT
    }
    /// Recover the inline i64. Only valid for an inline `Int` (bit0=1); a boxed `BigInt` needs
    /// [`super::Vm::int_of`].
    #[inline]
    pub fn as_int(self) -> i64 {
        debug_assert!(self.is_int(), "as_int on non-int");
        (self.0 as i64) >> 1
    }
    /// The inline i64 iff this is an inline `Int`, else `None` (a boxed `BigInt` yields `None`).
    #[inline]
    pub fn as_int_inline(self) -> Option<i64> {
        if self.is_int() {
            Some((self.0 as i64) >> 1)
        } else {
            None
        }
    }
    /// A **true** `Obj` (tag 000): a heap object OR a boxed `BigInt`, but NOT a float.
    #[inline]
    pub fn is_obj(self) -> bool {
        self.0 & TAG_MASK == TAG_OBJ
    }
    /// Heap-free: is this a float, inline or boxed?
    #[inline]
    pub fn is_float(self) -> bool {
        self.0 & FLOAT_MASK == TAG_FLOAT || self.0 & IMM_MASK == BOXED_FLOAT
    }
    /// The heap slot of a **true** `Obj` ([`is_obj`](Value::is_obj)). A boxed float keeps its handle
    /// elsewhere ([`boxed_float_ref`](Value::boxed_float_ref)).
    #[inline]
    pub fn as_gcref(self) -> GcRef {
        debug_assert!(self.is_obj(), "as_gcref on non-obj {self:?}");
        GcRef((self.0 >> Self::OBJ_SHIFT) as u32)
    }
    /// The heap slot iff this is a **true** `Obj` (tag 000: a heap object OR a boxed `BigInt`), else
    /// `None`. A float yields `None` — use `is_float`/`Vm::float_of` for those.
    #[inline]
    pub fn as_obj(self) -> Option<GcRef> {
        if self.is_obj() {
            Some(self.as_gcref())
        } else {
            None
        }
    }
    #[inline]
    pub fn is_nil(self) -> bool {
        self.0 == NIL
    }
    #[inline]
    pub fn as_bool(self) -> Option<bool> {
        match self.0 {
            TRUE => Some(true),
            FALSE => Some(false),
            _ => None,
        }
    }
    /// The GC child handle for this value: `Some` for an `Obj` OR a boxed float — the two
    /// heap-backed forms — else `None`. GC uses this to trace boxed floats/big-ints alongside the
    /// container objects.
    #[inline]
    pub fn child_gcref(self) -> Option<GcRef> {
        self.as_obj().or_else(|| self.boxed_float_ref())
    }

    /// A heap-free classification for `match` sites. Inline `Int` or `Float`, `Bool`, `Nil`, or a heap
    /// handle (`Obj`). A **boxed float** and a **boxed big-int** both surface as `Obj(gcref)` here — resolve
    /// the concrete kind via `heap.get(gcref)` (`Obj::FloatBox` / `Obj::BigInt`), or use the
    /// `is_float` / `Vm::int_of` fast paths for the numeric hot loops.
    #[inline]
    pub fn view(self) -> ValueView {
        if self.0 & TAG_INT_BIT == TAG_INT_BIT {
            ValueView::Int((self.0 as i64) >> 1)
        } else {
            match self.0 {
                NIL => ValueView::Nil,
                TRUE => ValueView::Bool(true),
                FALSE => ValueView::Bool(false),
                _ => match (self.as_float_inline(), self.boxed_float_ref()) {
                    (Some(f), _) => ValueView::Float(f),
                    (None, Some(r)) => ValueView::Obj(r),
                    (None, None) => ValueView::Obj(self.as_gcref()),
                },
            }
        }
    }
}

impl std::fmt::Debug for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.view() {
            ValueView::Int(n) => write!(f, "Int({n})"),
            ValueView::Float(x) => write!(f, "Float({x})"),
            ValueView::Bool(b) => write!(f, "Bool({b})"),
            ValueView::Nil => write!(f, "Nil"),
            ValueView::Obj(r) if self.is_float() => write!(f, "Float(@{})", r.0),
            ValueView::Obj(r) => write!(f, "Obj({})", r.0),
        }
    }
}

/// A heap-free classification of a [`Value`] for `match` sites. Boxed floats and big-ints both
/// surface as `Obj(GcRef)` (they need the heap to resolve); the numeric hot paths use
/// `Value::is_float` / `Vm::int_of` / `Vm::float_of` instead of going through this.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ValueView {
    Int(i64),
    Float(f64),
    Bool(bool),
    Nil,
    Obj(GcRef),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_is_8_bytes() {
        assert_eq!(std::mem::size_of::<Value>(), 8);
    }

    #[test]
    fn int_tag_roundtrips_including_boundary() {
        for n in [
            0i64,
            1,
            -1,
            Value::INT_MAX_INLINE,
            Value::INT_MIN_INLINE,
            1234567890123,
            -1234567890123,
        ] {
            assert_eq!(Value::int(n).as_int(), n, "n={n}");
            assert_eq!(Value::int(n).as_int_inline(), Some(n), "n={n}");
            assert!(Value::int(n).is_int(), "n={n}");
            assert!(matches!(Value::int(n).view(), ValueView::Int(m) if m == n));
        }
    }

    #[test]
    fn tag_classification_is_disjoint() {
        // GcRef(0) is a legitimate Obj (tag 000, payload 0) and must NOT collide with NIL.
        let z = Value::obj(GcRef(0));
        assert!(z.is_obj());
        assert!(!z.is_nil());
        assert_ne!(z, Value::nil());
        assert_eq!(z.as_gcref(), GcRef(0));

        assert!(Value::obj(GcRef(999)).is_obj());
        assert!(!Value::obj(GcRef(999)).is_int());
        assert!(!Value::obj(GcRef(999)).is_float());
        assert_eq!(Value::obj(GcRef(999)).as_gcref(), GcRef(999));

        let f = Value::float_ref(GcRef(7));
        assert!(f.is_float());
        assert!(!f.is_obj());
        assert!(!f.is_int());
        assert_eq!(f.boxed_float_ref(), Some(GcRef(7)));
        assert!(matches!(f.view(), ValueView::Obj(r) if r == GcRef(7)));

        assert!(Value::nil().is_nil());
        assert!(matches!(Value::nil().view(), ValueView::Nil));
        assert_eq!(Value::bool(true).as_bool(), Some(true));
        assert_eq!(Value::bool(false).as_bool(), Some(false));
        assert!(matches!(Value::bool(true).view(), ValueView::Bool(true)));
        assert_eq!(Value::int(5).as_bool(), None);
    }

    #[test]
    fn child_gcref_traces_obj_and_float_only() {
        assert_eq!(Value::obj(GcRef(3)).child_gcref(), Some(GcRef(3)));
        assert_eq!(Value::float_ref(GcRef(4)).child_gcref(), Some(GcRef(4)));
        assert_eq!(Value::int(9).child_gcref(), None);
        assert_eq!(Value::bool(true).child_gcref(), None);
        assert_eq!(Value::nil().child_gcref(), None);
        assert_eq!(Value::uninit(7).child_gcref(), None);
        assert!(!Value::uninit(7).is_nil());
        assert!(Value::uninit(7).is_uninit() && !Value::nil().is_uninit());
        assert_eq!(Value::uninit(7).uninit_line(), 7);
    }

    /// Every form a value word takes, one of each.
    fn one_of_each() -> Vec<(&'static str, Value)> {
        let float = |f| Value::float_inline(f).expect("fits inline");
        vec![
            ("int", Value::int(-3)),
            ("int", Value::int(Value::INT_MAX_INLINE)),
            ("obj", Value::obj(GcRef(0))),
            ("obj", Value::obj(GcRef(u32::MAX))),
            ("float", float(0.0)),
            ("float", float(1.5)),
            ("float", float(-1.5)),
            ("float", float(1e77)),
            ("float", float(-1.8e-77)),
            ("boxed float", Value::float_ref(GcRef(0))),
            ("boxed float", Value::float_ref(GcRef(u32::MAX))),
            ("nil", Value::nil()),
            ("bool", Value::bool(true)),
            ("bool", Value::bool(false)),
            ("uninit", Value::uninit(0)),
            ("uninit", Value::uninit(u32::MAX)),
        ]
    }

    #[test]
    fn every_tag_is_disjoint() {
        for (kind, v) in one_of_each() {
            assert_eq!(v.is_int(), kind == "int", "{v:?}");
            assert_eq!(v.is_obj(), kind == "obj", "{v:?}");
            assert_eq!(v.as_float_inline().is_some(), kind == "float", "{v:?}");
            assert_eq!(v.boxed_float_ref().is_some(), kind == "boxed float");
            assert_eq!(v.is_float(), kind.ends_with("float"), "{kind}");
            assert_eq!(v.is_nil(), kind == "nil", "{kind}");
            assert_eq!(v.as_bool().is_some(), kind == "bool", "{kind}");
            assert_eq!(v.is_uninit(), kind == "uninit", "{kind}");
            let on_heap = kind == "obj" || kind == "boxed float";
            assert_eq!(v.child_gcref().is_some(), on_heap, "{kind}");
        }
        assert_eq!(Value::uninit(u32::MAX).uninit_line(), u32::MAX);
        let far = Value::float_ref(GcRef(u32::MAX));
        assert_eq!(far.child_gcref(), Some(GcRef(u32::MAX)));
    }

    #[test]
    fn inline_floats_round_trip() {
        let clash = f64::from_bits(FLOAT_ZERO_CLASH);
        let fits = [
            0.0,
            1.5,
            -1.5,
            1e77,
            -clash,
            clash.next_up(),
            2.315841784746323e77,
        ];
        for f in fits {
            let v = Value::float_inline(f).expect("fits inline");
            assert_eq!(v.as_float_inline().map(f64::to_bits), Some(f.to_bits()));
        }
        let boxed = [
            -0.0,
            clash,
            clash.next_down(),
            1e-77,
            2.315841784746324e77,
            f64::MAX,
            f64::MIN_POSITIVE,
            f64::from_bits(1),
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            -f64::NAN,
        ];
        for f in boxed {
            assert_eq!(Value::float_inline(f), None, "{f}");
        }
        // Random bit patterns (xorshift64): the same bits come back, and the word is a float's alone.
        let (mut bits, mut inline) = (0x9E37_79B9_7F4A_7C15u64, 0);
        for _ in 0..100_000 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            let Some(v) = Value::float_inline(f64::from_bits(bits)) else {
                continue;
            };
            inline += 1;
            assert_eq!(v.as_float_inline().map(f64::to_bits), Some(bits));
            assert!(v.is_float() && !v.is_int() && !v.is_obj() && v.boxed_float_ref().is_none());
        }
        assert!(inline > 20_000, "only {inline} of 100k fit inline");
    }
}
