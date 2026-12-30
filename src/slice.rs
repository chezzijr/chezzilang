//! Shared Python-style slice + negative-index resolution.
//!
//! The VM's M:N scheduler calls into this one module so
//! slice/index semantics — including every clamp boundary and the `slice step cannot be zero`
//! fault — stay byte-identical regardless of worker count. Derived from
//! CPython's `PySlice_GetIndicesEx` (`slice.indices`).

/// Normalize a possibly-negative *plain* index `n` against length `len`, Python-style: a negative
/// index counts from the end (`n + len`). Returns `Some(i)` with `i < len` iff the (normalized)
/// index is in bounds; `None` otherwise (the caller faults "index out of bounds"). NOTE: unlike
/// slice bounds, a plain index does NOT clamp — out of range is an error (Python's asymmetry).
#[inline]
pub fn norm_index(n: i64, len: usize) -> Option<usize> {
    let i = if n < 0 { n + len as i64 } else { n };
    if i >= 0 && (i as usize) < len {
        Some(i as usize)
    } else {
        None
    }
}

/// The four fields of a `Range` value (`std/prelude.chz`), read for a slice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RangeParts {
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub step: i64,
    pub inclusive: bool,
}

impl RangeParts {
    /// The first value and how many values a loop over the range gives; `None` with a bound missing
    /// or a step of 0. Counted in `i128`: a gap between two `i64` does not fit one. The one range
    /// with more than `u64::MAX` values, all of `i64`, gives all but its last.
    pub fn counted(&self) -> Option<(i64, u64)> {
        let (start, end) = (self.start?, self.end?);
        let (from, to, step) = (i128::from(start), i128::from(end), i128::from(self.step));
        let gap = match step.signum() {
            1 => to - from,
            -1 => from - to,
            _ => return None,
        };
        let last = if self.inclusive { gap } else { gap - 1 };
        let n = if last < 0 { 0 } else { last / step.abs() + 1 };
        Some((start, u64::try_from(n).unwrap_or(u64::MAX)))
    }
}

/// The positions a `Range` selects, all below the length: a run of neighbours, which a slice copies as
/// one block, or each position of another step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Picked {
    Run(std::ops::Range<usize>),
    Each(Vec<usize>),
}

impl Picked {
    /// The selected elements, read one at a time.
    pub fn collect<T>(self, get: impl Fn(usize) -> T) -> Vec<T> {
        match self {
            Picked::Run(r) => r.map(get).collect(),
            Picked::Each(at) => at.into_iter().map(get).collect(),
        }
    }

    /// The selected bytes of `b`.
    pub fn bytes(self, b: &[u8]) -> Vec<u8> {
        match self {
            Picked::Run(r) => b[r].to_vec(),
            Picked::Each(at) => at.into_iter().map(|i| b[i]).collect(),
        }
    }
}

/// Resolve a `Range` against a length-`len` sequence into the positions to select, in order
/// (TICKET-253). The ONE function every slice site calls: `List`, `str`, `bytes`, `bytearray`,
/// the native `ConcurrentList` read and a user type that wants the standard result.
///
/// The rules, in order: (1) a missing start is 0 and a missing end is `len` (for a negative step:
/// `len - 1` and "before index 0", as CPython); (2) a negative bound `b` becomes `b + len`; (3) an
/// inclusive end moves one position further in the step's direction, AFTER step 2; (4) both bounds
/// clamp to the valid positions; (5) a start at or past the end gives an empty result. A zero step is
/// the one error. For an exclusive range the result equals CPython's `slice.indices` + stepping loop.
#[inline]
pub fn resolve_range(r: &RangeParts, len: usize) -> Result<Picked, &'static str> {
    if r.step == 0 {
        return Err("slice step cannot be zero");
    }
    let n = len as i64;
    let norm = |b: i64| if b < 0 { b.saturating_add(n) } else { b };
    let up = r.step > 0;
    // Positive step: positions in [0, n]. Negative step: [-1, n - 1] (-1 = "before index 0").
    let (lo_c, hi_c) = if up { (0, n) } else { (-1, n - 1) };
    let lo = r
        .start
        .map(norm)
        .unwrap_or(if up { 0 } else { n - 1 })
        .clamp(lo_c, hi_c);
    let hi = r
        .end
        .map(|b| {
            let b = norm(b);
            if !r.inclusive {
                b
            } else if up {
                b.saturating_add(1)
            } else {
                b.saturating_sub(1)
            }
        })
        .unwrap_or(if up { n } else { -1 })
        .clamp(lo_c, hi_c);
    if r.step == 1 {
        let lo = lo as usize;
        return Ok(Picked::Run(lo..(hi as usize).max(lo)));
    }
    let mut out = Vec::new();
    let mut i = lo;
    while (up && i < hi) || (!up && i > hi) {
        out.push(i as usize);
        // A step near `i64::MAX` would wrap `i`; an overflowing step is past the end, as in CPython.
        match i.checked_add(r.step) {
            Some(next) => i = next,
            None => break,
        }
    }
    Ok(Picked::Each(out))
}

/// CPython's repr quote choice, shared by `str`, `bytes` and `bytearray`: `'` normally, `"` only
/// when the text holds a `'` and no `"`.
fn repr_quote(has_single: bool, has_double: bool) -> char {
    if has_single && !has_double { '"' } else { '\'' }
}

/// Python `bytes` `repr`: `b'...'` with printable ASCII shown literally, `\n \t \r \\` and the chosen
/// quote escaped, and every other byte as `\xHH` (lowercase hex). The quote follows [`repr_quote`]
/// (`b"'"`). This is the single implementation `display_guarded` calls, so the representation is
/// consistent everywhere bytes are rendered — interpolation and bare `print(bytes)`.
pub fn bytes_repr(bytes: &[u8]) -> String {
    bytes_repr_quoted(bytes, false)
}

/// [`bytes_repr`]; `always_escape_single` is CPython's `bytearray` quirk: it picks the quote the same
/// way but still escapes every `'` (`bytearray(b"\'")`).
fn bytes_repr_quoted(bytes: &[u8], always_escape_single: bool) -> String {
    use std::fmt::Write;
    let quote = repr_quote(bytes.contains(&b'\''), bytes.contains(&b'"'));
    let mut out = String::with_capacity(bytes.len() + 3);
    out.push('b');
    out.push(quote);
    for &b in bytes {
        match b {
            b'\n' => out.push_str("\\n"),
            b'\t' => out.push_str("\\t"),
            b'\r' => out.push_str("\\r"),
            b'\\' => out.push_str("\\\\"),
            b'\'' if always_escape_single || quote == '\'' => out.push_str("\\'"),
            // Printable ASCII (space..=~, the escapes above already handled) prints literally.
            0x20..=0x7E => out.push(b as char),
            // Everything else (control chars, ≥0x80) as `\xHH`.
            _ => {
                let _ = write!(out, "\\x{b:02x}");
            }
        }
    }
    out.push(quote);
    out
}

/// Python `bytearray` `repr`: `bytearray(b'...')` — the bare `b'...'` of [`bytes_repr`] wrapped in
/// `bytearray(...)`. This is the single implementation the VM calls, so the mutable buffer's
/// `Display`/interpolation stay consistent, distinct from `bytes`' bare `b'...'`.
pub fn bytearray_repr(bytes: &[u8]) -> String {
    format!("bytearray({})", bytes_repr_quoted(bytes, true))
}

/// Python `str` `repr`: the quoted, escaped form used whenever a string is rendered **nested inside**
/// something else — a list/tuple/map/set element, a struct field, an enum payload. Top-level
/// `"{s}"` / `print(s)` stay the bare characters, exactly like CPython's `str` vs `repr` split.
/// Without it, `["a", "b"]` and `["a, b"]` both printed `[a, b]` and `[""]` printed `[]` — different
/// values with identical output (§W7-25).
///
/// Quote choice follows CPython: `'` normally, switching to `"` only when the string contains a `'`
/// and no `"`. Escapes `\\`, `\n`, `\t`, `\r`, the chosen quote, ASCII control characters (`\xHH`),
/// and every NON-PRINTABLE character (`\xHH` / `\uXXXX` / `\UXXXXXXXX`, CPython's widths and
/// lowercase hex) — otherwise `["\u{a0}"]` and `[" "]` would print identically, which is the whole
/// defect this function exists to remove. Printable non-ASCII stays literal (`repr('é')` is `'é'`).
///
/// Printability comes from `char::escape_debug` (Rust's own Unicode tables), with `crate::printable`
/// as a correction layer: a combining mark (`U+0301`) now stays literal via that generated table,
/// matching CPython. **The residual divergence runs the other way:** 4764 codepoints that CPython
/// escapes as unassigned (`Cn`) print literally here, because rustc's Unicode tables are newer than
/// the CPython build this was measured against — a Unicode-version skew, not a design choice
/// (§W7-25).
pub fn str_repr(s: &str) -> String {
    use std::fmt::Write;
    let quote = repr_quote(s.contains('\''), s.contains('"'));
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\\' => out.push_str("\\\\"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            // Non-printable: ASCII controls, and (via Rust's Unicode tables) anything else that
            // would render invisibly or ambiguously. CPython's escape widths.
            c if (c as u32) < 0x20
                || c as u32 == 0x7F
                || (!c.is_ascii()
                    && c.escape_debug().count() > 1
                    && !crate::printable::is_cpython_printable_mark(c)) =>
            {
                let n = c as u32;
                if n <= 0xFF {
                    let _ = write!(out, "\\x{n:02x}");
                } else if n <= 0xFFFF {
                    let _ = write!(out, "\\u{n:04x}");
                } else {
                    let _ = write!(out, "\\U{n:08x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The counts are CPython's `len(range(start, end, step))`, the end moved one value on for an
    /// inclusive range.
    #[test]
    fn a_range_counts_its_values() {
        let count = |start, end, step, inclusive| {
            let r = RangeParts {
                start: Some(start),
                end: Some(end),
                step,
                inclusive,
            };
            r.counted().map(|(_, n)| n)
        };
        assert_eq!(count(0, 10, 3, false), Some(4));
        assert_eq!(count(0, 9, 3, false), Some(3));
        assert_eq!(count(0, 9, 3, true), Some(4));
        assert_eq!(count(5, 0, -2, false), Some(3));
        assert_eq!(count(0, 5, -1, false), Some(0));
        assert_eq!(count(5, 5, 1, true), Some(1));
        assert_eq!(count(i64::MIN, i64::MAX, 1, false), Some(u64::MAX));
        assert_eq!(count(i64::MIN, i64::MAX, 1, true), Some(u64::MAX));
        assert_eq!(count(i64::MAX, i64::MIN, i64::MIN, true), Some(2));
        assert_eq!(count(0, 5, 0, false), None);
    }

    /// Cross-checked against CPython 3.14: `repr` of each of these strings is byte-identical.
    #[test]
    fn str_repr_python_style() {
        assert_eq!(str_repr(""), "''");
        assert_eq!(str_repr("a"), "'a'");
        assert_eq!(str_repr("a, b"), "'a, b'");
        // A `'` flips the quote to `"`; a string with both keeps `'` and escapes the inner one.
        assert_eq!(str_repr("it's"), "\"it's\"");
        assert_eq!(str_repr("it's \"q\""), "'it\\'s \"q\"'");
        assert_eq!(str_repr("a\nb"), "'a\\nb'");
        assert_eq!(str_repr("a\tb\rc"), "'a\\tb\\rc'");
        assert_eq!(str_repr("back\\slash"), "'back\\\\slash'");
        assert_eq!(str_repr("\u{0}\u{1f}\u{7f}"), "'\\x00\\x1f\\x7f'");
        // Printable non-ASCII stays literal, like CPython 3.
        assert_eq!(str_repr("é😀"), "'é😀'");
        // Non-printable non-ASCII escapes at CPython's widths — otherwise `["\u{a0}"]` and `[" "]`
        // print identically. Values cross-checked against CPython 3.14 `repr`.
        assert_eq!(str_repr("\u{a0}"), "'\\xa0'");
        assert_eq!(str_repr("\u{85}"), "'\\x85'");
        assert_eq!(str_repr("\u{200b}"), "'\\u200b'");
        assert_eq!(str_repr("\u{2028}"), "'\\u2028'");
        assert_eq!(str_repr("\u{1d173}"), "'\\U0001d173'");
    }

    #[test]
    fn bytes_repr_python_style() {
        assert_eq!(bytes_repr(b""), "b''");
        assert_eq!(bytes_repr(b"hi"), "b'hi'");
        assert_eq!(bytes_repr(b"hi\n"), "b'hi\\n'");
        assert_eq!(bytes_repr(&[0xFF]), "b'\\xff'");
        assert_eq!(bytes_repr(&[0x00, 0x01]), "b'\\x00\\x01'");
        // CPython's quote choice (W19 S1): `"` when the bytes hold a `'` and no `"`.
        assert_eq!(bytes_repr(b"a'b"), "b\"a'b\"");
        assert_eq!(bytes_repr(b"a'b\""), "b'a\\'b\"'");
    }

    #[test]
    fn bytearray_repr_wraps_bytes_repr() {
        assert_eq!(bytearray_repr(b""), "bytearray(b'')");
        assert_eq!(bytearray_repr(b"hi"), "bytearray(b'hi')");
        assert_eq!(bytearray_repr(&[0x00, 0xFF]), "bytearray(b'\\x00\\xff')");
    }

    fn parts(start: Option<i64>, end: Option<i64>, step: i64, inclusive: bool) -> RangeParts {
        RangeParts {
            start,
            end,
            step,
            inclusive,
        }
    }

    fn range_indices(r: &RangeParts, len: usize) -> Result<Vec<usize>, &'static str> {
        resolve_range(r, len).map(|p| p.collect(|i| i))
    }

    fn idx(start: Option<i64>, end: Option<i64>, step: Option<i64>, len: usize) -> Vec<usize> {
        range_indices(&parts(start, end, step.unwrap_or(1), false), len).unwrap()
    }

    #[test]
    fn basic_forward() {
        // xs[1..3] on len 5 -> [1, 2]
        assert_eq!(idx(Some(1), Some(3), None, 5), vec![1, 2]);
        // xs[1..] -> [1,2,3,4]
        assert_eq!(idx(Some(1), None, None, 5), vec![1, 2, 3, 4]);
        // xs[..3] -> [0,1,2]
        assert_eq!(idx(None, Some(3), None, 5), vec![0, 1, 2]);
        // xs[..] -> all
        assert_eq!(idx(None, None, None, 5), vec![0, 1, 2, 3, 4]);
        // xs[1..99] clamps end
        assert_eq!(idx(Some(1), Some(99), None, 5), vec![1, 2, 3, 4]);
        // xs[3..1] -> empty
        assert_eq!(idx(Some(3), Some(1), None, 5), Vec::<usize>::new());
    }

    #[test]
    fn step_and_reverse() {
        // (0..5).by(2) -> [0,2,4]
        assert_eq!(idx(Some(0), Some(5), Some(2), 5), vec![0, 2, 4]);
        // (..).by(-1) -> [4,3,2,1,0]
        assert_eq!(idx(None, None, Some(-1), 5), vec![4, 3, 2, 1, 0]);
        // (4..0).by(-1) -> [4,3,2,1]
        assert_eq!(idx(Some(4), Some(0), Some(-1), 5), vec![4, 3, 2, 1]);
    }

    #[test]
    fn negative_bounds_clamp() {
        // xs[-100..] clamps start to 0 (no fault on slices)
        assert_eq!(idx(Some(-100), None, None, 5), vec![0, 1, 2, 3, 4]);
        // xs[-2..] -> [3,4]
        assert_eq!(idx(Some(-2), None, None, 5), vec![3, 4]);
        // xs[..-1] -> [0,1,2,3]
        assert_eq!(idx(None, Some(-1), None, 5), vec![0, 1, 2, 3]);
        // negative-step over-range start clamps to len-1
        assert_eq!(idx(Some(100), None, Some(-1), 5), vec![4, 3, 2, 1, 0]);
    }

    #[test]
    fn empty_sequence() {
        assert_eq!(idx(None, None, None, 0), Vec::<usize>::new());
        assert_eq!(idx(None, None, Some(-1), 0), Vec::<usize>::new());
    }

    #[test]
    fn zero_step_errs() {
        assert_eq!(
            range_indices(&parts(None, None, 0, false), 5),
            Err("slice step cannot be zero")
        );
    }

    /// Owner answer B: a negative bound counts from the end in every form, inclusive included, and
    /// an inclusive end adds one AFTER the negative bound is normalized. `xs = [10, 20, 30]`.
    #[test]
    fn inclusive_and_negative_bounds_follow_answer_b() {
        let xs = [10, 20, 30];
        let at = |p: RangeParts| -> Vec<i32> {
            range_indices(&p, 3)
                .unwrap()
                .into_iter()
                .map(|i| xs[i])
                .collect()
        };
        assert_eq!(at(parts(Some(-2), None, 1, false)), vec![20, 30]);
        assert_eq!(at(parts(Some(0), Some(-1), 1, true)), vec![10, 20, 30]);
        assert_eq!(at(parts(Some(2), Some(1), 1, false)), Vec::<i32>::new());
        assert_eq!(at(parts(Some(-1), Some(0), 1, false)), Vec::<i32>::new());
        assert_eq!(at(parts(Some(1), Some(99), 1, false)), vec![20, 30]);
        assert_eq!(at(parts(Some(-99), Some(2), 1, false)), vec![10, 20]);
        assert_eq!(at(parts(None, Some(-1), 1, false)), vec![10, 20]);
        assert_eq!(at(parts(None, None, -1, false)), vec![30, 20, 10]);
        // A negative step with an inclusive end moves the end down by one.
        assert_eq!(at(parts(Some(2), Some(0), -1, true)), vec![30, 20, 10]);
        assert_eq!(at(parts(Some(0), Some(-10), 1, true)), Vec::<i32>::new());
        assert_eq!(
            at(parts(Some(0), Some(i64::MAX), 1, true)),
            vec![10, 20, 30]
        );
        // Adding 1 BEFORE the negative-bound step would read `xs[0..=-10]` on 8 elements as `xs[0..7]`.
        assert_eq!(
            range_indices(&parts(Some(0), Some(-10), 1, true), 8).unwrap(),
            Vec::<usize>::new()
        );
    }

    #[test]
    fn norm_index_python() {
        assert_eq!(norm_index(0, 5), Some(0));
        assert_eq!(norm_index(4, 5), Some(4));
        assert_eq!(norm_index(-1, 5), Some(4));
        assert_eq!(norm_index(-5, 5), Some(0));
        assert_eq!(norm_index(5, 5), None);
        assert_eq!(norm_index(-6, 5), None);
        assert_eq!(norm_index(-100, 5), None);
    }
}
