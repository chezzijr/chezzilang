//! Where compiled code finds the data of a heap object (`feature = "jit"`).
//!
//! `Obj` and `Fields` are `repr(u8)`: the tag is byte 0, and the offsets of a variant's fields are fixed.
//! `offset_of!` cannot name an enum variant, so [`ObjLayout::probe`] reads each offset from a built value.

use super::chzstr::ChzStr;
use super::heap::{Fields, Obj};
use super::items::Items;
use super::map_data::{MapData, SetData, Table};
use super::module_data::ModuleData;
use super::rvec::{CachedHash, Elem, Numbered, NumberedSlot, RCell, RVec};
use super::value::{GcRef, Value};

/// Tags and byte offsets from the start of an [`Obj`].
pub(super) struct ObjLayout {
    pub(super) struct_tag: u8,
    pub(super) struct_tid: i32,
    /// Field 0 of a struct with at most [`Fields::INLINE_MAX`] fields.
    pub(super) struct_inline: i32,
    /// The `RVec` of a struct with more fields.
    pub(super) struct_spill: i32,
    pub(super) list_tag: u8,
    /// The `Items` of a list.
    pub(super) list_items: i32,
    /// The `ModuleData` pointer of a module.
    pub(super) module_data: i32,
    pub(super) enum_tag: u8,
    pub(super) enum_id: i32,
    /// The payload, stored as a struct's fields are.
    pub(super) enum_inline: i32,
    pub(super) enum_spill: i32,
    pub(super) map: TableLayout,
    pub(super) set: TableLayout,
    pub(super) iter: IterLayout,
    pub(super) str: StrLayout,
}

/// Where a string keeps its cached hash and its text (`vm/chzstr.rs`).
pub(super) struct StrLayout {
    pub(super) tag: u8,
    /// The hash + 1, or 0 when it is not computed.
    pub(super) hash: i32,
    /// The [`ChzStr::TEXT_WORDS`] words of the text: the same words are the same text.
    pub(super) text: i32,
}

/// Where a cursor (`Obj::Iter`) keeps its fields.
pub(super) struct IterLayout {
    pub(super) tag: u8,
    pub(super) src: i32,
    pub(super) pos: i32,
    pub(super) last: i32,
    pub(super) limit: i32,
}

/// Where a map or a set keeps an entry. `entries` and `index` count from the start of the [`Obj`]; the
/// others from the start of the entry block, for entry 0.
pub(super) struct TableLayout {
    pub(super) tag: u8,
    /// The `RVec` of the entries.
    pub(super) entries: i32,
    /// The `RVec` of the index slots.
    pub(super) index: i32,
    pub(super) stride: i32,
    pub(super) hash: i32,
    pub(super) key: i32,
    /// The last word of the entry: a map's value.
    pub(super) last: i32,
    /// The number word: negative when the entry is removed.
    pub(super) num: i32,
}

impl TableLayout {
    fn of<E: CachedHash>(obj: &Obj, table: &Table<E>) -> TableLayout {
        type Slot<E> = NumberedSlot<<E as Elem>::Slot>;
        let table = offset(obj, table);
        let entry = |word: usize| (RVec::<Numbered<E>>::DATA + word) as i32;
        TableLayout {
            tag: tag(obj),
            entries: table + Table::<E>::ENTRIES as i32,
            index: table + Table::<E>::INDEX as i32,
            stride: size_of::<Slot<E>>() as i32,
            hash: entry(Slot::<E>::HASH),
            key: entry(Slot::<E>::KEY),
            last: entry(Slot::<E>::LAST),
            num: entry(Slot::<E>::NUM),
        }
    }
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
        let list = Obj::List(Items::new());
        let map = Obj::Map(MapData::default());
        let set = Obj::Set(SetData::default());
        let cursor = Obj::Iter {
            src: GcRef(0),
            pos: RCell::new(0),
            last: RCell::new(0),
            limit: 0,
        };
        let string = Obj::Str("".into());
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
            Obj::Map(map_table),
            Obj::Set(set_table),
            Obj::Iter {
                src,
                pos,
                last,
                limit,
            },
            Obj::Str(text),
        ) = (
            &inline, &spill, &list, &module, &small, &big, &map, &set, &cursor, &string,
        )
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
            map: TableLayout::of(&map, map_table),
            set: TableLayout::of(&set, set_table),
            iter: IterLayout {
                tag: tag(&cursor),
                src: offset(&cursor, src),
                pos: offset(&cursor, pos),
                last: offset(&cursor, last),
                limit: offset(&cursor, limit),
            },
            str: StrLayout {
                tag: tag(&string),
                hash: offset(&string, text) + ChzStr::HASH as i32,
                text: offset(&string, text) + ChzStr::TEXT as i32,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vm::heap::Heap;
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
        let list = slot(Obj::List(Items::from_slice(&vals)));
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
        for (vals, layout) in [
            (vec![Value::bool(true), Value::bool(false)], Items::BYTES),
            (vec![Value::nil(); 2], 2),
            (vals.to_vec(), Items::WORDS),
            (vec![], Items::WORDS),
        ] {
            let list = slot(Obj::List(Items::from_slice(&vals)));
            let block: *const u8 = read(&list, l.list_items + Items::BLOCK as i32);
            // SAFETY: a list always has a block with a word after its header.
            let word = |at: usize| unsafe { block.add(at).cast::<u64>().read() };
            assert_eq!(word(Items::LAYOUT) >> Items::LAYOUT_SHIFT, layout.into());
            let words = layout == Items::WORDS;
            let len = if words { vals.len() } else { 0 };
            assert_eq!(word(RVec::<Value>::LEN), len as u64);
            if !words {
                assert_eq!(word(Items::COUNT), 2);
            }
            if layout == Items::BYTES {
                // SAFETY: the block holds two bytes.
                let bytes = unsafe { block.add(Items::FIRST_BYTE).cast::<[u8; 2]>().read() };
                assert_eq!(bytes, [1, 0]);
            }
        }
        let heap = Heap::new();
        let (m, s) = (MapData::default(), SetData::default());
        for i in 0..5i64 {
            m.push(&heap, 40 + i as u64, Value::int(i), Value::int(-i));
            s.push(&heap, 40 + i as u64, Value::int(i));
        }
        m.remove_at(&heap, 2);
        s.remove_at(&heap, 2);
        for (table, l) in [(slot(Obj::Map(m)), &l.map), (slot(Obj::Set(s)), &l.set)] {
            assert_eq!(read::<u8>(&table, 0), l.tag);
            let entries: *const u8 = read(&table, l.entries + RVec::<Value>::BLOCK as i32);
            let index: *const u8 = read(&table, l.index + RVec::<Value>::BLOCK as i32);
            // SAFETY: both blocks are live, and entry `i` is below the five the block holds.
            let word =
                |block: *const u8, at: i32| unsafe { block.add(at as usize).cast::<u64>().read() };
            assert_eq!(word(entries, RVec::<Value>::LEN as i32), 5);
            assert_eq!(word(index, RVec::<Value>::LEN as i32), 16);
            for i in 0..5 {
                let at = |field: i32| word(entries, field + i * l.stride);
                assert_eq!(at(l.hash), 40 + i as u64);
                let live = i != 2;
                assert_eq!((at(l.num) as i64) >= 0, live, "the mark of entry {i}");
                if live {
                    let sign = if l.last == l.key { 1 } else { -1 };
                    let i = i64::from(i);
                    assert!(Value::from_bits(at(l.key)) == Value::int(i));
                    assert!(Value::from_bits(at(l.last)) == Value::int(sign * i));
                }
            }
        }
        let cursor = slot(Obj::Iter {
            src: GcRef(11),
            pos: RCell::new(12),
            last: RCell::new(13),
            limit: 14,
        });
        assert_eq!(read::<u8>(&cursor, 0), l.iter.tag);
        assert_eq!(read::<u32>(&cursor, l.iter.src), 11);
        assert_eq!(read::<u64>(&cursor, l.iter.pos), 12);
        assert_eq!(read::<u64>(&cursor, l.iter.last), 13);
        assert_eq!(read::<u64>(&cursor, l.iter.limit), 14);
        // The kinds differ, and a swept slot is none of them.
        let empty = read::<u8>(&Slot { obj: None }, 0);
        let tags = [
            l.struct_tag,
            l.list_tag,
            l.enum_tag,
            l.map.tag,
            l.set.tag,
            l.iter.tag,
            l.str.tag,
            empty,
        ];
        assert_eq!(
            tags.iter().collect::<std::collections::HashSet<_>>().len(),
            8
        );
    }

    /// For each shape of text (`vm/chzstr.rs`): the hash is at one offset, and two short strings have the
    /// same text words exactly when they are equal.
    #[test]
    fn a_string_keeps_its_hash_in_one_place() {
        let l = ObjLayout::probe().str;
        assert_eq!(ChzStr::TEXT_WORDS, 3);
        let texts = [
            "".into(),
            "\0".into(),
            "a".into(),
            "é".into(),
            "a".repeat(22),
            "a".repeat(23),
            "é".repeat(12),
            "a".repeat(300),
            "é".repeat(150),
        ];
        let words = |s: &Slot| -> [u64; 3] {
            std::array::from_fn(|i| read::<u64>(s, l.text + 8 * i as i32))
        };
        for text in &texts {
            let s = Slot {
                obj: Some(Obj::Str(text.as_str().into())),
            };
            assert_eq!(read::<u8>(&s, 0), l.tag);
            assert_eq!(read::<u64>(&s, l.hash), 0, "not computed yet");
            let Some(Obj::Str(string)) = &s.obj else {
                unreachable!("built as a string")
            };
            let hash = string.scalar_hash();
            assert_eq!(read::<u64>(&s, l.hash), hash.wrapping_add(1), "{text:?}");
            if text.len() > 22 {
                continue;
            }
            for other in texts.iter().filter(|t| t.len() <= 22) {
                let slot = Slot {
                    obj: Some(Obj::Str(other.as_str().into())),
                };
                assert_eq!(words(&s) == words(&slot), text == other);
            }
        }
    }
}
