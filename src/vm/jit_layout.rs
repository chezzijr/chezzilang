//! Where compiled code finds the data of a heap object (`feature = "jit"`).
//!
//! `Obj` and `Fields` are `repr(u8)`: the tag is byte 0, and the offsets of a variant's fields are fixed.
//! `offset_of!` cannot name an enum variant, so [`ObjLayout::probe`] reads each offset from a built value.

use super::heap::{Fields, Obj};
use super::module_data::ModuleData;
use super::rvec::RVec;
use super::value::Value;

/// Tags and byte offsets from the start of an [`Obj`].
pub(super) struct ObjLayout {
    pub(super) struct_tag: u8,
    pub(super) struct_tid: i32,
    /// Field 0 of a struct with at most [`Fields::INLINE_MAX`] fields.
    pub(super) struct_inline: i32,
    /// The `RVec` of a struct with more fields.
    pub(super) struct_spill: i32,
    pub(super) list_tag: u8,
    /// The `RVec` of a list.
    pub(super) list_items: i32,
    /// The `ModuleData` pointer of a module.
    pub(super) module_data: i32,
    pub(super) enum_tag: u8,
    pub(super) enum_id: i32,
    /// The payload, stored as a struct's fields are.
    pub(super) enum_inline: i32,
    pub(super) enum_spill: i32,
}

/// The tag of `obj`.
fn tag(obj: &Obj) -> u8 {
    // SAFETY: `Obj` is `repr(u8)`, so its first byte is the tag, a valid `u8`.
    unsafe { *std::ptr::from_ref(obj).cast::<u8>() }
}

/// The offset of `field`, a part of `obj`.
fn offset<T>(obj: &Obj, field: &T) -> i32 {
    (std::ptr::from_ref(field).addr() - std::ptr::from_ref(obj).addr()) as i32
}

impl ObjLayout {
    pub(super) fn probe() -> ObjLayout {
        let structure = |n| Obj::Struct {
            tid: 0,
            fields: Fields::from_vec(vec![Value::nil(); n]),
        };
        let variant = |n| Obj::Enum {
            variant_id: 0,
            payload: Fields::from_vec(vec![Value::nil(); n]),
        };
        let (inline, spill) = (structure(1), structure(Fields::INLINE_MAX + 1));
        let (small, big) = (variant(1), variant(Fields::INLINE_MAX + 1));
        let list = Obj::List(RVec::new());
        let module = Obj::Module(Box::new(ModuleData::new(
            "".into(),
            RVec::new(),
            Default::default(),
        )));
        let (
            Obj::Struct {
                tid,
                fields: Fields::Inline { vals, .. },
            },
            Obj::Struct {
                fields: Fields::Spill(block),
                ..
            },
            Obj::List(items),
            Obj::Module(data),
            Obj::Enum {
                variant_id,
                payload: Fields::Inline { vals: values, .. },
            },
            Obj::Enum {
                payload: Fields::Spill(values_block),
                ..
            },
        ) = (&inline, &spill, &list, &module, &small, &big)
        else {
            unreachable!("each value was built as its variant")
        };
        ObjLayout {
            struct_tag: tag(&inline),
            struct_tid: offset(&inline, tid),
            struct_inline: offset(&inline, &vals[0]),
            struct_spill: offset(&spill, block),
            list_tag: tag(&list),
            list_items: offset(&list, items),
            module_data: offset(&module, data),
            enum_tag: tag(&small),
            enum_id: offset(&small, variant_id),
            enum_inline: offset(&small, &values[0]),
            enum_spill: offset(&big, values_block),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::heap_slab::Slot;

    /// The `T` at `at` bytes from the start of `slot`.
    fn read<T: Copy>(slot: &Slot, at: i32) -> T {
        // SAFETY: the test passes an offset of a `T` that `slot` holds.
        unsafe {
            std::ptr::from_ref(slot)
                .cast::<u8>()
                .add(at as usize)
                .cast::<T>()
                .read()
        }
    }

    /// Element `i` of the `RVec` at `at`.
    fn item(slot: &Slot, at: i32, i: usize) -> Value {
        let block: *const u8 = read(slot, at + RVec::<Value>::BLOCK as i32);
        // SAFETY: the caller passes an `RVec` with more than `i` elements.
        unsafe {
            let len = block.add(RVec::<Value>::LEN).cast::<u64>().read();
            assert!((i as u64) < len);
            let word = block.add(RVec::<Value>::DATA).cast::<u64>().add(i).read();
            Value::from_bits(word)
        }
    }

    /// Words written through Rust are read back at the probed offsets, from the heap slot itself.
    #[test]
    fn the_probe_reads_back_every_variant() {
        let l = ObjLayout::probe();
        let slot = |obj| Slot { obj: Some(obj) };
        for n in 0..=5usize {
            let vals: Vec<Value> = (0..n).map(|i| Value::int(70 + i as i64)).collect();
            let s = slot(Obj::Struct {
                tid: 900 + n as u32,
                fields: Fields::from_vec(vals.clone()),
            });
            assert_eq!(read::<u8>(&s, 0), l.struct_tag);
            assert_eq!(read::<u32>(&s, l.struct_tid), 900 + n as u32);
            for (i, &v) in vals.iter().enumerate() {
                let got = if n <= Fields::INLINE_MAX {
                    Value::from_bits(read(&s, l.struct_inline + 8 * i as i32))
                } else {
                    item(&s, l.struct_spill, i)
                };
                assert!(got == v, "field {i} of {n}");
            }
            let e = slot(Obj::Enum {
                variant_id: 800 + n as u32,
                payload: Fields::from_vec(vals.clone()),
            });
            assert_eq!(read::<u8>(&e, 0), l.enum_tag);
            assert_eq!(read::<u32>(&e, l.enum_id), 800 + n as u32);
            for (i, &v) in vals.iter().enumerate() {
                let got = if n <= Fields::INLINE_MAX {
                    Value::from_bits(read(&e, l.enum_inline + 8 * i as i32))
                } else {
                    item(&e, l.enum_spill, i)
                };
                assert!(got == v, "value {i} of {n}");
            }
        }
        let vals = [Value::int(5), Value::nil(), Value::int(-6)];
        let list = slot(Obj::List(RVec::from_slice(&vals)));
        assert_eq!(read::<u8>(&list, 0), l.list_tag);
        let data = ModuleData::new("m".into(), RVec::from_slice(&vals), Default::default());
        let module = slot(Obj::Module(Box::new(data)));
        let data: *const ModuleData = read(&module, l.module_data);
        // SAFETY: the box in `module` is live.
        let globals = unsafe { &(*data).slots };
        for (i, &v) in vals.iter().enumerate() {
            assert!(item(&list, l.list_items, i) == v, "item {i}");
            assert!(globals.get(i) == v, "global {i}");
        }
        // The kinds differ, and a swept slot is none of them.
        let empty = read::<u8>(&Slot { obj: None }, 0);
        let tags = [l.struct_tag, l.list_tag, l.enum_tag, empty];
        assert_eq!(
            tags.iter().collect::<std::collections::HashSet<_>>().len(),
            4
        );
    }
}
