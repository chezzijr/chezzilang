//! `ChzStr` — the storage for an `Obj::Str` (M19 SSO). Short strings live **inline** in the
//! variant (no heap `Box` alloc); longer strings spill to a `Box<str>`. The `str` bench's
//! `"item-N"` parts are all ≤ `INLINE_CAP` bytes, so building 500k of them no longer touches
//! the allocator per element.
//!
//! `Deref<Target = str>` makes every existing `Obj::Str(s)` match arm (`s.chars()`, `s.len()`,
//! `s.as_bytes()`, `&**s`) compile unchanged; `From<&str>` / `From<String>` keep the
//! construction sites (incl. `"x".into()` in tests) untouched. `Clone` and `Hash` delegate to
//! `as_str()`, and `Eq` gives the answer that comparing the two `as_str()` would.
//!
//! Beside its text a string keeps a one-word cache of [`ChzStr::scalar_hash`]. `scalar_hash` is the
//! map/set key hash, so a `str` key no longer re-hashes its bytes on every probe/store. The word is at
//! one offset for every shape of text: compiled code reads it (`vm/jit_layout.rs`).

use std::ops::Deref;
use std::sync::OnceLock;

use super::rvec::RCell;

#[cfg(test)]
thread_local! {
    /// Test-only count of real (uncached) `scalar_hash` computations in this thread.
    static HASH_COMPUTATIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Test-only count of compares that read two texts in this thread.
    static TEXT_COMPARES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Max UTF-8 byte length stored inline. Chosen so `size_of::<Obj>()` is unchanged (the `Str`
/// variant stays far smaller than `Module`/`Closure`). 22 bytes + a 1-byte length + the 1-byte tag of
/// [`Text`] is 24 bytes, and the cached-hash word makes 32.
pub const INLINE_CAP: usize = 22;

/// The byte length from which a non-ASCII string can hold a position table. The table's box is a
/// second allocation: with one for every such string, building strings of 54 bytes took 24% to 50%
/// longer.
const WIDE_MIN: usize = 256;

/// Storage for a Chezzi string value.
#[derive(Clone)]
pub struct ChzStr {
    /// [`ChzStr::scalar_hash`] as `hash + 1`; `0` means not yet computed. One atomic word, so
    /// a racing reader sees either 0 or the complete hash — never a torn pair.
    hash: RCell<u64>,
    text: Text,
}

/// The text: inline for short strings, heap-boxed for the rest. `repr(u8)` fixes the tag at byte 0, so
/// the 24 bytes of two inline texts are the same exactly when the texts are: compiled code compares them
/// as three words. Two boxed texts never have the same words, because each owns its box.
#[derive(Clone)]
#[repr(u8)]
enum Text {
    /// The bytes after `len` are 0.
    Inline { len: u8, bytes: [u8; INLINE_CAP] },
    /// Not ASCII, longer than [`INLINE_CAP`] and shorter than [`WIDE_MIN`]: a letter position is
    /// found by a scan.
    Heap(Box<str>),
    /// Not ASCII, [`WIDE_MIN`] bytes or more. Text and position table share one box: a second
    /// pointer here would grow every `Obj`.
    HeapWide(Box<Wide>),
    /// Heap-boxed, every byte < 0x80, so a codepoint index IS a byte index (TICKET-072).
    HeapAscii(Box<str>),
}

/// The text of a long non-ASCII string, and where its letters start.
#[derive(Clone)]
pub struct Wide {
    text: Box<str>,
    /// Built by the first use of a letter position ([`ChzStr::build_index`]). A `OnceLock`, because
    /// two tasks can read one string at once.
    index: OnceLock<CpIndex>,
}

/// Letters (codepoints) between two entries of a [`CpIndex`], as in PyPy's `rutf8`.
const STRIDE: usize = 64;

/// Turns a letter position into a byte position without a scan of the whole text.
#[derive(Clone)]
struct CpIndex {
    /// The number of letters.
    len: usize,
    /// The byte where letter `STRIDE * (k + 1)` starts, for each such letter before the end.
    at: Box<[usize]>,
}

impl CpIndex {
    fn new(text: &str) -> Self {
        let mut at = Vec::new();
        let mut len = 0;
        for (byte, _) in text.char_indices() {
            if len > 0 && len % STRIDE == 0 {
                at.push(byte);
            }
            len += 1;
        }
        count_walked(len);
        CpIndex { len, at: at.into() }
    }

    /// The byte where the run of `STRIDE` letters number `k` starts.
    fn run_start(&self, k: usize) -> usize {
        k.checked_sub(1).map_or(0, |k| self.at[k])
    }

    fn bytes(&self) -> usize {
        std::mem::size_of_val(&*self.at)
    }
}

/// Test-only count (`STR_INDEX_CHARS`) of the letters a position lookup walked over.
#[inline]
fn count_walked(_letters: usize) {
    #[cfg(test)]
    super::STR_INDEX_CHARS.with(|c| c.set(c.get() + _letters));
}

fn count_letters(text: &str) -> usize {
    let letters = text.chars().count();
    count_walked(letters);
    letters
}

/// The byte where letter `cp` of `text` starts; its end when `text` has exactly `cp` letters.
fn walk(text: &str, cp: usize) -> Option<usize> {
    count_walked(cp.min(text.len()));
    let mut chars = text.chars();
    if let Some(before) = cp.checked_sub(1) {
        chars.nth(before)?;
    }
    Some(text.len() - chars.as_str().len())
}

impl ChzStr {
    /// The place of the cached hash and of the 24 bytes of the text, from the start of a string.
    #[cfg(feature = "jit")]
    pub(super) const HASH: usize = std::mem::offset_of!(ChzStr, hash);
    #[cfg(feature = "jit")]
    pub(super) const TEXT: usize = std::mem::offset_of!(ChzStr, text);
    /// The number of words of the text.
    #[cfg(feature = "jit")]
    pub(super) const TEXT_WORDS: usize = size_of::<Text>() / 8;

    fn new(text: Text) -> Self {
        let hash = RCell::new(0);
        ChzStr { hash, text }
    }

    /// The shape of a text longer than [`INLINE_CAP`]. Every constructor picks it here.
    fn on_heap(s: Box<str>) -> Self {
        ChzStr::new(if s.is_ascii() {
            Text::HeapAscii(s)
        } else if s.len() < WIDE_MIN {
            Text::Heap(s)
        } else {
            let index = OnceLock::new();
            Text::HeapWide(Box::new(Wide { text: s, index }))
        })
    }

    /// The string slice, regardless of storage.
    pub fn as_str(&self) -> &str {
        match &self.text {
            Text::Inline { len, bytes } => {
                // SAFETY: `bytes[..len]` is written only by `From<&str>` (the sole inline writer;
                // `From<String>`/`From<Box<str>>` delegate to it), which `copy_from_slice`s exactly
                // `len` bytes from a validated `&str`. Any new constructor MUST preserve that.
                unsafe { std::str::from_utf8_unchecked(&bytes[..*len as usize]) }
            }
            Text::Heap(s) | Text::HeapAscii(s) => s,
            Text::HeapWide(s) => &s.text,
        }
    }

    /// The pre-cache `Vm::scalar_hash` of the bytes — the same `DefaultHasher` over the same
    /// `&[u8]` — computed at most once per string and then read from the cached word.
    /// The value is byte-identical to the uncached result, so every hash and map iteration order
    /// is unchanged.
    pub fn scalar_hash(&self) -> u64 {
        let cached = self.hash.get();
        if cached != 0 {
            return cached - 1;
        }
        use std::hash::{Hash, Hasher};
        #[cfg(test)]
        HASH_COMPUTATIONS.with(|c| c.set(c.get() + 1));
        let mut hr = std::collections::hash_map::DefaultHasher::new();
        self.as_str().as_bytes().hash(&mut hr);
        let hash = hr.finish();
        // `hash + 1` keeps `0` as "not computed"; `u64::MAX` wraps to 0 and is simply recomputed
        // (one value in 2^64) — the returned hash stays exact.
        self.hash.set(hash.wrapping_add(1));
        hash
    }

    /// Whether the value is stored inline (no heap allocation). Test/diagnostic helper.
    #[cfg(test)]
    pub fn is_inline(&self) -> bool {
        matches!(self.text, Text::Inline { .. })
    }

    /// The bytes of this string IF every byte is ASCII (< 0x80), in which case a byte index is
    /// also a codepoint index. `None` for any non-ASCII string, inline or heap.
    pub fn ascii_bytes(&self) -> Option<&[u8]> {
        match &self.text {
            Text::HeapAscii(s) => Some(s.as_bytes()),
            Text::Heap(_) | Text::HeapWide(_) => None,
            Text::Inline { .. } => {
                let b = self.as_str().as_bytes();
                b.is_ascii().then_some(b)
            }
        }
    }

    /// The position table, once [`ChzStr::build_index`] made one. Without it every lookup below gives
    /// the same answer by a scan.
    fn index(&self) -> Option<&CpIndex> {
        match &self.text {
            Text::HeapWide(s) => s.index.get(),
            Text::Inline { .. } | Text::Heap(_) | Text::HeapAscii(_) => None,
        }
    }

    /// Build the position table if this string needs one and has none. Returns the bytes this call
    /// added, so exactly one caller charges them (`Heap::index_str`).
    pub fn build_index(&self) -> usize {
        let Text::HeapWide(s) = &self.text else {
            return 0;
        };
        let mut added = 0;
        s.index.get_or_init(|| {
            let index = CpIndex::new(&s.text);
            added = index.bytes();
            index
        });
        added
    }

    /// Heap bytes this string owns: its text, its position table and the box that holds the two.
    pub fn owned_bytes(&self) -> usize {
        let holder = match self.text {
            Text::HeapWide(_) => std::mem::size_of::<Wide>(),
            Text::Inline { .. } | Text::Heap(_) | Text::HeapAscii(_) => 0,
        };
        self.len() + holder + self.index().map_or(0, CpIndex::bytes)
    }

    /// Number of codepoints. O(1) for an ASCII string and for one with a position table.
    pub fn char_len(&self) -> usize {
        match (self.ascii_bytes(), self.index()) {
            (Some(b), _) => b.len(),
            (None, Some(index)) => index.len,
            (None, None) => count_letters(self),
        }
    }

    /// The byte where codepoint `cp` starts. The position after the last one is the end of the text;
    /// past that is `None`.
    pub fn byte_of(&self, cp: usize) -> Option<usize> {
        if let Some(b) = self.ascii_bytes() {
            return (cp <= b.len()).then_some(cp);
        }
        let Some(index) = self.index() else {
            return walk(self, cp);
        };
        if cp > index.len {
            return None;
        }
        // The end can fall on a stride, and the table has no entry for it.
        let run = (cp / STRIDE).min(index.at.len());
        let start = index.run_start(run);
        walk(&self[start..], cp - run * STRIDE).map(|b| start + b)
    }

    /// The codepoint that starts at `byte`, which must be a codepoint's start or the end.
    pub fn cp_of(&self, byte: usize) -> usize {
        if self.ascii_bytes().is_some() {
            return byte;
        }
        let (run, start) = self.index().map_or((0, 0), |index| {
            let run = index.at.partition_point(|&b| b <= byte);
            (run, index.run_start(run))
        });
        run * STRIDE + count_letters(&self[start..byte])
    }
}

impl From<&str> for ChzStr {
    fn from(s: &str) -> Self {
        if s.len() <= INLINE_CAP {
            let mut bytes = [0u8; INLINE_CAP];
            bytes[..s.len()].copy_from_slice(s.as_bytes());
            let len = s.len() as u8;
            ChzStr::new(Text::Inline { len, bytes })
        } else {
            ChzStr::on_heap(s.into())
        }
    }
}

impl From<String> for ChzStr {
    fn from(s: String) -> Self {
        if s.len() <= INLINE_CAP {
            ChzStr::from(s.as_str())
        } else {
            ChzStr::on_heap(s.into_boxed_str()) // reuse the existing allocation
        }
    }
}

impl From<Box<str>> for ChzStr {
    fn from(s: Box<str>) -> Self {
        if s.len() <= INLINE_CAP {
            ChzStr::from(&*s) // copy into the inline buffer, drop the box
        } else {
            ChzStr::on_heap(s)
        }
    }
}

impl Deref for ChzStr {
    type Target = str;
    fn deref(&self) -> &str {
        self.as_str()
    }
}

impl std::fmt::Debug for ChzStr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        std::fmt::Debug::fmt(self.as_str(), f)
    }
}

impl std::fmt::Display for ChzStr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl PartialEq for ChzStr {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        if std::ptr::eq(self, other) {
            return true;
        }
        #[cfg(test)]
        TEXT_COMPARES.with(|c| c.set(c.get() + 1));
        // `From<&str>` zeroes the bytes after the text, so two short texts compare as whole arrays: a
        // compare of `len` bytes is a call into libc.
        if let (
            Text::Inline { len, bytes },
            Text::Inline {
                len: other_len,
                bytes: other_bytes,
            },
        ) = (&self.text, &other.text)
        {
            return len == other_len && bytes == other_bytes;
        }
        self.as_str() == other.as_str()
    }
}

impl Eq for ChzStr {}

impl std::hash::Hash for ChzStr {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.as_str().hash(state);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_string_is_inline() {
        let s: ChzStr = "item-499999".into(); // 11 bytes
        assert!(s.is_inline());
        assert_eq!(s.as_str(), "item-499999");
    }

    #[test]
    fn empty_string_is_inline() {
        let s: ChzStr = "".into();
        assert!(s.is_inline());
        assert_eq!(s.as_str(), "");
        assert_eq!(s.len(), 0);
    }

    #[test]
    fn boundary_cap_minus_one_inline() {
        let raw = "a".repeat(INLINE_CAP - 1);
        let s: ChzStr = raw.as_str().into();
        assert!(s.is_inline());
        assert_eq!(s.as_str(), raw);
    }

    #[test]
    fn boundary_exactly_cap_inline() {
        let raw = "a".repeat(INLINE_CAP);
        let s: ChzStr = raw.as_str().into();
        assert!(s.is_inline());
        assert_eq!(s.as_str(), raw);
    }

    #[test]
    fn boundary_cap_plus_one_heap() {
        let raw = "a".repeat(INLINE_CAP + 1);
        let s: ChzStr = raw.as_str().into();
        assert!(!s.is_inline());
        assert_eq!(s.as_str(), raw);
    }

    #[test]
    fn from_string_owned_selects_same() {
        let inline: ChzStr = String::from("hi").into();
        let heap: ChzStr = "x".repeat(INLINE_CAP + 5).into();
        assert!(inline.is_inline());
        assert!(!heap.is_inline());
    }

    #[test]
    fn multibyte_utf8_counts_bytes_not_chars() {
        // 8 emoji × 4 bytes = 32 bytes > CAP, even though only 8 chars.
        let raw = "😀".repeat(8);
        assert!(raw.len() > INLINE_CAP);
        let s: ChzStr = raw.as_str().into();
        assert!(!s.is_inline());
        assert_eq!(s.as_str(), raw);
    }

    #[test]
    fn multibyte_utf8_short_is_inline_and_roundtrips() {
        let raw = "héllo"; // 6 bytes (é is 2), ≤ CAP
        let s: ChzStr = raw.into();
        assert!(s.is_inline());
        assert_eq!(s.as_str(), raw);
        assert_eq!(s.chars().count(), 5);
    }

    #[test]
    fn eq_and_hash_match_across_storage() {
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};
        let a: ChzStr = "same".into();
        let b: ChzStr = "same".into();
        assert_eq!(a, b);
        let h = |s: &ChzStr| {
            let mut hh = DefaultHasher::new();
            s.hash(&mut hh);
            hh.finish()
        };
        assert_eq!(h(&a), h(&b));
        // Hash must equal that of the underlying &str (content semantics).
        let mut sh = DefaultHasher::new();
        "same".hash(&mut sh);
        assert_eq!(h(&a), sh.finish());
    }

    #[test]
    fn obj_size_unchanged_by_sso() {
        // SSO must not grow `Obj` (the heap-slot footprint, 40B since M2.3: `MapData`/`SetData`
        // hold two `RVec` pointers, entries and index). `Box<str>`→`ChzStr` adds 8 bytes to the
        // `Str` variant, which still fits. (M19 lever #3 shrank `Closure` from 88B to 64B —
        // captures moved from a `HashMap<String,Value>`(48) to a positional `Vec<Value>`(24); lever #2
        // shrank `Enum` — two per-instance `Box<str>`(32) replaced by one `variant_id: u32`;
        // `Module`'s payload is now boxed (`Box<ModuleData>`), so it no longer sets the cap.)
        assert_eq!(std::mem::size_of::<crate::vm::heap::Obj>(), 40);
    }

    #[test]
    fn deref_gives_str_methods() {
        let s: ChzStr = "Hello, World".into();
        assert!(s.starts_with("Hello"));
        assert_eq!(&s[..5], "Hello");
        assert_eq!(s.to_uppercase(), "HELLO, WORLD");
    }

    #[test]
    fn a_string_equals_itself_without_reading_its_text() {
        let s = ChzStr::from("hello");
        let before = TEXT_COMPARES.with(|c| c.get());
        let same = &s;
        assert!(s == *same);
        assert_eq!(TEXT_COMPARES.with(|c| c.get()), before);
        assert!(s == ChzStr::from("hello"));
        assert!(s != ChzStr::from("hallo"));
        assert_eq!(TEXT_COMPARES.with(|c| c.get()), before + 2);
    }

    /// Texts around the inline limit, one a prefix of another and one with NUL bytes at its end.
    #[test]
    fn two_strings_are_equal_exactly_when_their_texts_are() {
        let long = "a".repeat(INLINE_CAP);
        let longer = "a".repeat(INLINE_CAP + 1);
        let texts = ["", "\0", "a", "a\0", "ab", "é", &long[1..], &long, &longer];
        for a in texts {
            for b in texts {
                assert_eq!(ChzStr::from(a) == ChzStr::from(b), a == b, "{a:?} {b:?}");
            }
        }
    }

    #[test]
    fn heap_ascii_string_exposes_its_bytes() {
        let s: ChzStr = "a".repeat(100).into();
        assert_eq!(s.ascii_bytes().map(<[u8]>::len), Some(100));
        assert_eq!(s.char_len(), 100);
    }

    #[test]
    fn heap_non_ascii_string_has_no_ascii_bytes() {
        let s: ChzStr = "é".repeat(100).into();
        assert!(s.ascii_bytes().is_none());
        assert_eq!(s.char_len(), 100);
        assert_eq!(s.as_str().chars().count(), 100);
    }

    #[test]
    fn inline_non_ascii_has_no_ascii_bytes() {
        let s: ChzStr = "héllo".into();
        assert!(s.is_inline());
        assert!(s.ascii_bytes().is_none());
        assert_eq!(s.char_len(), 5);
    }

    /// Texts around the stride of the position table, for each width of letter.
    fn position_texts() -> Vec<String> {
        let mut out = vec![String::new(), "a".repeat(200)];
        for unit in ["é", "語", "😀", "aé", "é語a😀b"] {
            for n in [
                1, 5, 63, 64, 65, 127, 128, 129, 191, 192, 193, 256, 257, 1000,
            ] {
                out.push(unit.chars().cycle().take(n).collect());
            }
        }
        out.push(format!("{}é{}", "a".repeat(100), "b".repeat(100)));
        out
    }

    #[test]
    fn positions_match_a_scan() {
        for text in position_texts() {
            let plain: ChzStr = text.as_str().into();
            let s = plain.clone();
            s.build_index();
            let starts: Vec<usize> = text
                .char_indices()
                .map(|(b, _)| b)
                .chain([text.len()])
                .collect();
            for (cp, &byte) in starts.iter().enumerate() {
                for s in [&s, &plain] {
                    assert_eq!(s.byte_of(cp), Some(byte), "letter {cp} of {text:?}");
                    assert_eq!(s.cp_of(byte), cp, "byte {byte} of {text:?}");
                }
            }
            assert_eq!(plain.char_len(), starts.len() - 1);
            let table = s.owned_bytes() - plain.owned_bytes();
            assert_eq!(plain.build_index(), table, "no lookup built it");
            assert_eq!(s.byte_of(starts.len()), None, "past the end of {text:?}");
            assert_eq!(s.byte_of(usize::MAX), None);
            assert_eq!(s.char_len(), starts.len() - 1);
            let copy = s.clone();
            assert_eq!(copy.byte_of(starts.len() - 1), Some(text.len()));
        }
    }

    /// The table is built once, and only for a non-ASCII string of [`WIDE_MIN`] bytes or more. Its size
    /// is one word for each 64 letters after the first 64.
    #[test]
    fn the_position_table_is_built_once_and_sized() {
        let wide = std::mem::size_of::<Wide>();
        for (text, holder, table) in [
            ("é".repeat(11), 0, 0),
            ("a".repeat(1000), 0, 0),
            ("é".repeat(127), 0, 0),
            ("é".repeat(128), wide, 8),
            ("😀".repeat(64), wide, 0),
            ("é".repeat(1000), wide, 15 * 8),
        ] {
            let s: ChzStr = text.as_str().into();
            assert_eq!(s.owned_bytes(), text.len() + holder);
            assert_eq!(s.build_index(), table);
            assert_eq!(s.build_index(), 0, "the second call builds nothing");
            assert_eq!(s.owned_bytes(), text.len() + holder + table);
        }
    }

    #[test]
    fn four_threads_can_ask_a_new_string_at_once() {
        for _ in 0..50 {
            let s: ChzStr = "aé語".repeat(500).into();
            let before = s.owned_bytes();
            let added: usize = std::thread::scope(|scope| {
                let asks: Vec<_> = (0..4)
                    .map(|t| {
                        let s = &s;
                        scope.spawn(move || {
                            let added = s.build_index();
                            assert_eq!(s.byte_of(3 * (100 + t)), Some(6 * (100 + t)));
                            added
                        })
                    })
                    .collect();
                asks.into_iter().map(|a| a.join().unwrap()).sum()
            });
            assert_eq!(added, s.owned_bytes() - before, "charged once");
        }
    }

    #[test]
    fn chzstr_layout_carries_the_hash_cache() {
        assert_eq!(std::mem::size_of::<ChzStr>(), 32);
    }

    /// The pre-cache `Vm::scalar_hash` for an `Obj::Str`: the same `DefaultHasher` over the same
    /// bytes. The cache must return exactly this for every storage shape and byte content.
    fn pre_cache_hash(s: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hr = std::collections::hash_map::DefaultHasher::new();
        s.as_bytes().hash(&mut hr);
        hr.finish()
    }

    #[test]
    fn cached_str_hash_equals_the_pre_cache_output() {
        let short = "a";
        let cap_plus_one = "x".repeat(INLINE_CAP + 1);
        let non_ascii = "héllo wörld 😀";
        let cases: [(&str, &str); 5] = [
            ("", ""),
            ("short", short),
            ("23 bytes", "abcdefghijklmnopqrstuvw"),
            ("heap-ascii", &cap_plus_one),
            ("heap-non-ascii", non_ascii),
        ];
        for (label, raw) in cases {
            let s: ChzStr = raw.into();
            assert_eq!(s.scalar_hash(), pre_cache_hash(raw), "case: {label}");
        }
    }

    #[test]
    fn string_hash_is_computed_once() {
        let s: ChzStr = "item-499999".into();
        let before = HASH_COMPUTATIONS.with(|c| c.get());
        let first = s.scalar_hash();
        let second = s.scalar_hash();
        let computed = HASH_COMPUTATIONS.with(|c| c.get()) - before;
        assert_eq!(first, second);
        assert_eq!(computed, 1, "the second hash must read the cache");
    }

    #[test]
    fn clone_copies_the_cached_hash() {
        let s: ChzStr = "shared".into();
        let first = s.scalar_hash();
        let before = HASH_COMPUTATIONS.with(|c| c.get());
        let copy = s.clone();
        assert_eq!(copy.scalar_hash(), first);
        assert_eq!(HASH_COMPUTATIONS.with(|c| c.get()), before);
    }
}
