## 6. Data, text and protocols

These modules are written in Chezzi (`std/*.chz`) and use the same `import std.<name>` surface.

### `std.string` — string helpers
`is_empty(s)` · `repeat(s, n)` · `reverse(s)` · `pad_left(s, width, fill)` · `pad_right(s, width, fill)` · `split_lines(s)` ·
`ends_with(s, suffix)` · `index_of(s, sub) -> int` (or `-1`) · `count(s, sub) -> int` ·
`replace(s, old, new)` · `strip_prefix(s, p)` · `strip_suffix(s, p)`.

Every function in this first set is also available as a receiver method on `str`:
`s.ends_with(x)` ≡ `text.ends_with(s, x)`. `is_empty` is the exception in *where* the method comes
from: `s.is_empty()` is the inherited `Sized.is_empty` default, so it needs `import Sized from
std.collections` (the free `is_empty(s)` needs `import is_empty from std.string`). See the `str`
method table in §2.

**Free functions only** (no receiver-method alias; Python `str` semantics):
- `capitalize(s) -> str`: first char upper, rest lower (`"hello WORLD"` → `"Hello world"`); `""` unchanged.
- `title(s) -> str`: upper the first cased char of each word, lower the rest; any uncased char (space, digit, apostrophe) is a word boundary (`"they're"` → `"They'Re"`).
- `swapcase(s) -> str`: flip the case of each cased char; uncased chars unchanged.
- `find(s, sub, from_index) -> int`: first codepoint index of `sub` at or after `from_index`, `-1` if absent. Negative `from_index` counts from the end (`len + from_index`, clamped to `0`); `from_index` past the end → `-1` (empty `sub` → `from_index` up to `len`). `index_of(s, sub)` is exactly `find(s, sub, 0)`.
- `split(s, sep, maxsplit = -1) -> List[str]`: split from the left into at most `maxsplit + 1` pieces; `maxsplit < 0` (default) is unlimited. Empty `sep` raises a recoverable `split: sep must not be empty` fault (Python `ValueError`).
- `rsplit(s, sep, maxsplit = -1) -> List[str]`: as `split` but matching from the RIGHT (CPython `str.rsplit`): a separator that overlaps itself splits at the right end (`rsplit("aaa", "aa")` → `["a", ""]`). Empty `sep` faults.
- `split_whitespace(s) -> List[str]`: split on runs of whitespace, dropping empty pieces (Python no-arg `str.split()`): `"  a  b "` → `["a", "b"]`, `""` → `[]`.

The case fns are guaranteed for ASCII; full-Unicode case mapping follows Rust (e.g. `ß`→`SS`) and may
differ from Python. `split_whitespace`'s blank class is the native `trim`'s, which matches Python's
`str.split()` blank class exactly.

More free functions (no receiver-method alias):
- `partition(s, sep) -> (str, str, str)` / `rpartition`: split at the first / last `sep` into
  `(before, sep, after)`. A missing `sep` gives `(s, "", "")` for `partition` and `("", "", s)` for
  `rpartition`; an empty `sep` faults.
- `center(s, width, fill = " ") -> str`: pad to `width` using CPython's split; the odd pad goes left
  only when both the gap and `width` are odd (`"abc".center(6, "-")` → `"-abc--"`,
  `"abcd".center(7, "-")` → `"--abcd-"`). A `width` at or below `len` returns `s`. `fill` must be
  exactly one codepoint (otherwise a fault).
- `zfill(s, width) -> str`: left-pad with `0`; a leading `+`/`-` stays in front (`"-42".zfill(5)` →
  `"-0042"`), but a space is not a sign (`" 42".zfill(5)` → `"00 42"`).
- `is_alpha` / `is_digit` / `is_space` / `is_alnum` (whole string, all false for `""`): `is_alpha`
  is true when every codepoint has distinct upper/lower forms (ASCII and accented Latin yes, uncased
  scripts such as CJK no); `is_digit` is ASCII `0`-`9`; `is_space` is the native `trim` class (which
  includes `U+00A0`); `is_alnum` is alpha or digit. The first two differ from CPython's full Unicode
  classes; use them where ASCII is the contract (as `to_int` already is).
- `casefold(s) -> str`: caseless-comparison form, approximated as `upper().lower()`. It matches
  Python on ASCII and the common full folds (`"Straße"` → `"strasse"`, `ﬁ` → `"fi"`), but it is not
  a complete fold (`"ẞ"` → `"ß"` here, `"ss"` in Python).
- `expandtabs(s, tabsize = 8) -> str`: expand `\t` to the next multiple of `tabsize`; `\n`/`\r`
  reset the column; `tabsize <= 0` removes tabs.
- `lstrip(s, chars: str? = None) -> str` / `rstrip`: strip whitespace (or any codepoints in `chars`)
  from one edge only. `None` (the default) means whitespace; an explicit `""` strips nothing, and a
  non-empty string is a character set. The both-ends form remains the native `s.trim()`.

`removeprefix`/`removesuffix` are not added: `strip_prefix`/`strip_suffix` already own that job.

### `std.binary` — byte-string helpers
Pure Chezzi over the builtin `bytes`/`bytearray` primitives. `import std.binary` (or `as bin`). This is
the byte twin of `std.string`; every result is `bytes` (the binary-carrier rule,
[`stdlib-gaps.md`](../../design/stdlib-gaps.md#1-the-binary-carrier-standard-normative)), so a text
view is an explicit `.decode()` / `.decode_lossy()`. It is **not** named `std.bytes`: a module named
`bytes` would collide with the builtin type in `bytes.find(...)` (the std precedent is `std.string`).

| fn | signature | semantics |
| --- | --- | --- |
| `find` / `rfind` | `(b: bytes, needle: bytes) -> int?` | First / last index, or `None`. The empty needle is at `0` / `b.len()`. A **carrier**, not the `-1` sentinel (that hazard is documented for `str.index_of`). |
| `starts_with` / `ends_with` | `(b: bytes, x: bytes) -> bool` | Prefix/suffix test; the empty pattern is always true. |
| `split` / `rsplit` | `(b: bytes, sep: bytes) -> List[bytes]` | Split on every non-overlapping `sep`, keeping empty fields (`b"a,,b"` → `[b"a", b"", b"b"]`). An empty `sep` faults, as `str.split` does. `rsplit(b"aaa", b"aa")` → `[b"a", b""]`. |
| `split_at` | `(b: bytes, i: int) -> (bytes, bytes)` | `(b[..i], b[i..])`, clamped; a negative `i` counts from the end. |
| `join` | `(parts: List[bytes], sep: bytes) -> bytes` | Join with `sep`; `[]` → `b""`. |
| `replace` | `(b: bytes, old: bytes, new: bytes) -> bytes` | Every non-overlapping `old`. An empty `old` interleaves `new` between every byte and at both ends. |
| `strip` / `lstrip` / `rstrip` | `(b: bytes, chars: bytes = b" \t\n\r\v\f") -> bytes` | Strip the given byte set from both ends / left / right. |
| `strip_prefix` / `strip_suffix` | `(b: bytes, p: bytes) -> bytes` | Remove the prefix/suffix if present. |
| `hex` | `(b: bytes) -> str` | Lowercase hex (`b"\x00\xff"` → `"00ff"`). |
| `from_hex` | `(s: str) -> bytes!` | Parse hex; an odd length or a non-hex digit is a clean `!e`. |

All functions are pure CPU (no I/O) and run inline. A built-up buffer is a `bytearray`; freeze it with
`bytes.from_iter(ba)` before passing it to an API. There is no `to_int`/varint/struct pack helper yet;
those stay in the gap list.

### `std.csv` — RFC 4180 CSV read/write (pure Chezzi)
`parse(text: str) -> List[List[str]]` · `format(rows: List[List[str]]) -> str`. String scanning over
the core `str` primitives; no native seam.

- `parse`: RFC 4180 quote state machine. Fields are separated by `,`, records by CRLF **or** LF. A
  double-quote-wrapped field may contain commas, CR, LF and escaped quotes (`""` inside a quoted field
  → one literal `"`). Leading/trailing spaces are significant (never trimmed). A trailing record
  separator produces **no** empty final record. Empty input → `[]`. A blank interior line → an **empty**
  record `[]`, matching CPython `csv.reader`. A record with one empty field (`[""]`) is written as a
  quoted empty field (`""`), which `format` emits and `parse` reads back distinctly from a blank line.
- **Bare quotes.** A `"` opens a quoted field **only at FIELD START**. Anywhere else it is an ordinary
  character kept **literally**: `parse("a,b\"c")` → `[["a", "b\"c"]]`,
  `parse("a,b\"c\"d")` → `[["a", "b\"c\"d"]]`, `parse("a,b\"\"c")` → `[["a", "b\"\"c"]]` (**two**
  literal quotes, because `""` collapses to one only *inside* a quoted field). This matches CPython
  `csv.reader`; Go errors (`bare " in non-quoted-field`), but `parse` has no error channel. A quote that
  *starts* the field still opens a quoted one, so `parse("a,\"b\"c")` → `[["a", "bc"]]` and
  `parse("\"a\"b,c")` → `[["ab", "c"]]`.
- `format`: the inverse. A field is quoted **iff** it contains a `,`, `"`, CR, or LF; embedded quotes
  are doubled. Each record is **terminated** by CRLF (`\r\n`, per RFC 4180), not separator-joined, so
  `format([["a","b"]])` == `"a,b\r\n"`. `parse` accepts CRLF or LF; a lone CR is field data
  (`parse("a\rb")` → `[["a\rb"]]`, Go `encoding/csv`), except a final CR at end of input, which ends the
  record. `format([])` → `""`.
- **Round-trip guarantee:** `parse(format(rows)) == rows` holds for all rows, also with an embedded
  comma, escaped quote, embedded newline, empty field, unicode, an empty record `[]` and a sole or
  trailing single-empty-field record `[""]`: `format([[]])` == `"\r\n"` and `parse("\r\n")` == `[[]]`,
  while `format([[""]])` == `"\"\"\r\n"` and `parse("\"\"\r\n")` == `[[""]]`. This matches CPython's
  `csv`.
- Not provided: streaming/Reader-based parsing, header→`Map` row mapping, and a custom-delimiter/TSV
  `parse_sep(text, sep)`.

### `std.path` — unix lexical path manipulation
Pure lexical ops on **unix `/` paths**, with **NO filesystem I/O** (that is `std.fs`). Separator: `/`
only; there is no Windows `\` handling. Edge cases follow Python `os.path` (basename/dirname/split/
splitext) and Go `path.Clean` (`normalize`). `import std.path` (or `as p`).

**`PathLike` in, `Path` out.** Every helper takes a `PathLike` (a bare `str` literal, a `bytes`, a
`bytearray`, or another `Path`; no annotation, no turbofish) and returns a **`path.Path`**. The
algorithms work on the **raw OS bytes**, so a filename that is not valid UTF-8 survives a
`basename`/`join`/`normalize`. Ops therefore **chain** (`path.with_ext(path.join(parts), "txt")`) and
you convert **once at the end** (`.str()` lossy display / `.decode()` exact / `.bytes()` raw; see
[`path.Path`](#pathpath) below). The `-> str` examples in the table show the value of `.str()` on the
returned `Path`.

| fn | signature | semantics |
| --- | --- | --- |
| `is_abs` | `(p: PathLike) -> bool` | `p` starts with `/`. `""` → `false`. |
| `is_rel` | `(p: PathLike) -> bool` | `not is_abs(p)`. |
| `basename` | `(p: PathLike) -> Path` | Final component (after the last `/`), on the **raw** string. A trailing slash yields `""`: `basename("a/b/")` → `""`, `basename("a/b")` → `"b"`, `basename("/")` → `""`, `basename("")` → `""`, `basename("a")` → `"a"`. |
| `dirname` | `(p: PathLike) -> Path` | Everything before the final component; the head's trailing slash is stripped **unless** the head is all slashes. `dirname("a/b")` → `"a"`, `dirname("a/b/")` → `"a/b"`, `dirname("/a")` → `"/"`, `dirname("a")` → `""`, `dirname("/")` → `"/"`, `dirname("")` → `""`. |
| `split` | `(p: PathLike) -> (Path, Path)` | `(dirname(p), basename(p))` as a 2-tuple, so `d, b := path.split(p)`. `split("a/b/")` → `("a/b", "")`. |
| `ext` | `(p: PathLike) -> Path` | Final extension of the basename, **including the leading dot**. A leading-dot-only hidden file has **no** ext, and only the basename is inspected: `ext("a/b.tar.gz")` → `".gz"`, `ext("a.txt")` → `".txt"`, `ext("README")` → `""`, `ext(".bashrc")` → `""`, `ext("a.")` → `"."`, `ext("dir.d/file")` → `""`. |
| `stem` | `(p: PathLike) -> Path` | `basename` with its `ext` removed: `stem("a/b.tar.gz")` → `"b.tar"`, `stem(".bashrc")` → `".bashrc"`, `stem("a.txt")` → `"a"`. |
| `with_ext` | `(p: PathLike, e: PathLike) -> Path` | Replace the final ext with `e`. A non-empty `e` gets exactly one leading dot (`"md"` ≡ `".md"`; a run of leading dots collapses to one, `"..d"` → `".d"`); `""` strips it: `with_ext("a/b.txt", ".md")` → `"a/b.md"`, `with_ext("a/b", ".md")` → `"a/b.md"`, `with_ext("a/b.txt", "")` → `"a/b"`. **Faults** on an extension that is all dots or contains `/` (CPython `PurePath.with_suffix` raises `ValueError: Invalid suffix` only for the separator case; the all-dots fault is Chezzi's own choice). Trailing `/` and `/.` are trimmed first, like `pathlib` (`with_ext("a/", "txt")`, `("a//", …)`, `("a/.", …)` → `"a.txt"`; `("/a/", …)` → `"/a.txt"`; `("a/..", …)` → `"a/...txt"`), and a path with **no name** (`""`, `"."`, `"./"`, `"/"`, `"//"`, `"/."`) **faults** `with_ext: path has an empty name: '…'` (CPython `ValueError: … has an empty name`). |
| `normalize` | `(p: PathLike) -> Path` | Go `path.Clean` lexical clean (no filesystem): collapse `//`, drop `.`, resolve `..` against the preceding real element. `""` → `"."`; a leading `..` is **kept** on a relative path, but a `..` past root on an **absolute** path is dropped. `normalize("/")` → `"/"`, `normalize("//")` → `"/"`, `normalize("..")` → `".."`, `normalize("a/b/../c")` → `"a/c"`, `normalize("a/./b")` → `"a/b"`, `normalize("a/b/")` → `"a/b"`, `normalize("./a")` → `"a"`, `normalize("/..")` → `"/"`, `normalize("/a/../../b")` → `"/b"`, `normalize("a/../../b")` → `"../b"`. |
| `join` | `[T](parts: List[T]) -> Path where T: PathLike` | **Go `path.Join` style** (NOT Python's absolute-resets-earlier behavior): drop empty parts, join with `/`, then `normalize`. All-empty → `""`: `join(["a","b","c"])` → `"a/b/c"`, `join(["a/","b"])` → `"a/b"`, `join(["","b"])` → `"b"`, `join([])` → `""`, `join(["a","","c"])` → `"a/c"`, `join(["/a","b"])` → `"/a/b"`. **Generic over the element type, not `List[PathLike]`**: Chezzi containers are invariant, so a `List[PathLike]` parameter would accept only a list *literal*. Any **homogeneous** list works: `path.join(xs)` for `xs: List[str]`, `path.join(names)` for `names: List[Path]`. A *heterogeneous* literal (`[a_path, "sub"]`) has no single element type and is rejected at the literal. |

<a id="pathpath"></a>
#### `path.Path` — the OUTPUT position of the filesystem surface

An **ordinary Chezzi struct** over the raw OS bytes (`raw: bytes`). `fs.list_dir`/`walk`/`glob`/
`canonicalize`, `os.getcwd()` and every `std.path` helper return it, and it satisfies `PathLike`
structurally, so `fs.exists(p)` takes it directly.

| method | signature | semantics |
| --- | --- | --- |
| `bytes` | `(self) -> bytes` | The raw OS bytes. Byte-exact, never faults. |
| `decode` | `(self) -> str!` | **EXACT** conversion. A non-UTF-8 path gives the error `bytes.decode()` gives (`!"decode: invalid UTF-8 at byte 1 (0xff)"`). |
| `str` | `(self) -> str` | **LOSSY display** (`Stringable`): each maximal invalid UTF-8 subsequence → one `U+FFFD`. **Never faults**, so `print(p)` / interpolation always work. |
| `as_path` | `(self) -> bytes` | `PathLike` conformance. |

`Path` splits DISPLAY (`str`) from CONVERSION (`decode`), as Rust does (its `Path` implements no
`Display`). The static `Path.new` takes any `PathLike` (`str`, `bytes`, `bytearray`, another `Path`):
`path.Path.new("/a/b")` and `path.Path.new(b"/a/b")` build the same value; `Path(raw)` only sets the
`raw: bytes` field. Convert to a mutable buffer with
`bytearray.from_iter(p.bytes())` (there is no `bytearray` method).

> **Hazard:** `fs.exists(p.str())` on a non-UTF-8 path names a *different* (usually nonexistent) file,
> because the display is lossy. `PathLike` accepts a `Path` **directly**, so write `fs.exists(p)`. Use
> `.str()` only to *display* a path.

### `std.datetime` — civil-calendar date/time (UTC + timezones)
Pure-Chezzi civil-calendar decomposition, construction and duration arithmetic on top of the native
`std.time` clock (`time.now_ms()` only), plus a pure-Chezzi TZif reader over the system timezone
database. It uses pure integer math (Howard Hinnant's branch-free civil-calendar algorithms), so
results are **identical across runs**. `import std.datetime` (or `as dt`).

**Contract:**
- **`DateTime` IS UTC.** It never carries an offset, so `to_iso8601(dt)` always ends in `Z` and cannot
  lie. A timezone is a **lookup**: `zone(name)` reads the system tz database (`/usr/share/zoneinfo`:
  the TZif v1/v2+ transition tables plus the POSIX footer rule beyond the last transition), and
  `in_zone` returns a **`Zoned`** local view — wall-clock fields + offset + abbreviation — not a
  shifted `DateTime`.
- **Timezones are Linux-only.** `zone` on another OS is a clean `!e`
  (`datetime.zone: unsupported on <platform>`); an unknown name, an absolute name or a `..` component
  is `!e` too.
- **WEEKDAY ORIGIN = `Sunday=0`, Monday=1, …, Saturday=6.** This matches the native `std.time` civil
  math (epoch 0 == 1970-01-01 is a **Thursday == weekday 4**). It differs from Python's
  `datetime.weekday()` (Monday=0).
- **NEGATIVE epochs (pre-1970) are correct.** Chezzi `/` and `%` truncate **toward zero**, so every
  split of an epoch into days+seconds uses the internal `fdiv`/`fmod` **floor-division** helpers.
  `from_epoch(-1)` → 1969-12-31 23:59:59 (Wednesday); `to_epoch` round-trips it.
- **DURATION arithmetic operates on epoch INTS (seconds), not `DateTime`**. Calendar-aware work goes
  through `from_epoch`/`to_epoch`.

```chezzi
struct DateTime:
    year: int
    month: int
    day: int
    hour: int
    minute: int
    second: int
    weekday: int    # 0=Sunday .. 6=Saturday (contractual)
    milli: int = 0  # 0..999, milliseconds past `second`; APPENDED, so 7-arg construction still works

struct Zoned:                # a LOCAL VIEW of one instant (not a DateTime)
    dt: DateTime             # the wall-clock fields in the zone
    offset: int              # seconds EAST of UTC at that instant
    abbr: str                # "EDT", "UTC", "+05"
```

| fn | signature | semantics |
| --- | --- | --- |
| `zone` | `(name: str) -> Zone!` | Parse `/usr/share/zoneinfo/<name>` (`"America/New_York"`, `"UTC"`, `"Etc/GMT+5"`). A malformed file or an unknown/suspicious name is a clean `!e`. |
| `Zone.offset_at` | `(epoch: int) -> int` | Seconds **east** of UTC in effect at `epoch`: New York `2026-01-15` → `-18000`, `2026-07-01` → `-14400`. Before the first transition the first standard type applies (CPython `zoneinfo`); after the last, the footer's POSIX rule (`M`/`J`/day rules), which also governs a file with no transitions at all. |
| `DateTime.in_zone` | `(z: Zone) -> Zoned` | This instant as a local view: fields shifted by the zone's offset, `milli` preserved, `offset`/`abbr` for rendering. |
| `Zoned.epoch` | `() -> int` | The instant back as Unix epoch seconds (`to_epoch(dt) - offset`). |
| `Zoned.to_iso8601` | `() -> str` | `"2026-07-01T08:00:00-04:00"` (``…Z`` at offset 0), `.SSS` only when `milli != 0`; a sub-minute historical offset keeps its seconds (`"-00:44:30"`). |
| `Zoned.str` | `() -> str` | `Stringable`: `"2026-07-01 08:00:00 EDT"`. |
| `Zoned.strftime` | `(fmt: str) -> str` | `strftime` with the zone's own `%z`/`%Z`. |
| `strftime` | `(dt: DateTime, fmt: str) -> str` | Format a UTC `DateTime`; `%z` is `"+0000"` and `%Z` is `"UTC"`. |
| `strptime` | `(s: str, fmt: str) -> DateTime!` | Parse back into a UTC `DateTime`; bad fields/widths/trailing text are a clean `!e`. |
| `from_epoch` | `(epoch: int) -> DateTime` | Decompose Unix epoch-seconds (UTC) into a `DateTime`. Negative epochs floored. |
| `to_epoch` | `(dt: DateTime) -> int` | Recompose to Unix epoch-seconds. `to_epoch(from_epoch(e)) == e`. |
| `to_epoch_ms` | `(dt: DateTime) -> int` | Recompose to Unix epoch **milliseconds**: `to_epoch(dt) * 1000 + dt.milli`. `to_epoch` stays seconds. |
| `now` | `() -> DateTime` | Current UTC date/time, millisecond precision (`from_epoch(time.now_ms()` seconds `)` plus `milli`); the only clock use. |
| `days_from_civil` | `(y, m, d) -> int` | Days since 1970-01-01 (Hinnant). `(1970,1,1)`→0, `(1969,12,31)`→-1, `(2024,2,29)`→19782. A month outside `1..12` or a day outside `1..days_in_month(y, m)` **faults** (`days_from_civil: month out of range: 13`), like CPython `date()`; it never normalizes `(2023,13,1)` to 2024-01-01. `from_epoch`/`to_epoch` round-trip the whole i64 range, including within 86 399 s of `i64::MIN`. |
| `civil_from_days` | `(z) -> (int, int, int)` | Inverse: `(year, month, day)` tuple. `0`→`(1970,1,1)`, `-1`→`(1969,12,31)`. |
| `is_leap_year` | `(y) -> bool` | Proleptic Gregorian: `2000`→true, `1900`→false, `2024`→true. |
| `days_in_month` | `(y, m) -> int` | Leap-aware. `(2024,2)`→29, `(2023,2)`→28, `(2024,4)`→30. A month outside `1..12` **faults** (recoverable via `recover:`), like Python `calendar.monthrange`. |
| `weekday` | `(epoch: int) -> int` | Weekday (Sunday=0..Saturday=6) of an epoch value. `weekday(0)`→4 (Thu). |
| `weekday_name` | `(wd: int) -> str` | English name: `weekday_name(0)`→`"Sunday"`, `weekday_name(4)`→`"Thursday"`. |
| `to_iso8601` | `(dt) -> str` | `"YYYY-MM-DDTHH:MM:SSZ"`; `".SSS"` goes before the `Z` **only when `milli != 0`** (CPython `isoformat`'s rule): `"2026-09-21T12:34:56.789Z"`. `from_epoch(0)`→`"1970-01-01T00:00:00Z"`. |
| `to_date_string` | `(dt) -> str` | `"YYYY-MM-DD"`. |
| `to_time_string` | `(dt) -> str` | `"HH:MM:SS"`. |
| `to_string` | `(dt) -> str` | `std.time.format` style `"YYYY-MM-DD HH:MM:SS"`. |
| `parse_iso8601` | `(s: str) -> DateTime!` | The **inverse** of `to_iso8601`. See below. |
| `add_seconds` | `(epoch, n) -> int` | `epoch + n`. |
| `add_days` | `(epoch, n) -> int` | `epoch + n*86400` (negative `n` subtracts). |
| `diff_seconds` | `(a, b) -> int` | `a - b`. |
| `diff_days` | `(a, b) -> int` | Whole days `b`→`a`, **floored**: `diff_days(-1, 0)` → -1. |

```chezzi
ny := dt.zone("America/New_York")?
z := dt.from_epoch(1782907200).in_zone(ny)      # 2026-07-01T12:00:00Z
print("{z}")                                     # 2026-07-01 08:00:00 EDT
print("{z.offset}")                              # -14400
print(z.strftime("%Y-%m-%d %H:%M %z"))           # 2026-07-01 08:00 -0400
```

The two DST boundaries of `America/New_York` in 2026, as `offset_at` answers them: `1772953199`
(last EST second) → `-18000`, `1772953200` (first EDT second) → `-14400`; `1793512799` (last EDT
second) → `-14400`, `1793512800` (first EST second) → `-18000`. Because the v2 transition table ends
in 2037, later instants come from the footer rule (`EST5EDT,M3.2.0,M11.1.0`), which is why
`2050-07-01` still answers `-14400`.

`strftime` supports `%Y %y %m %d %H %M %S %j %a %A %b %B %p %I %s %z %Z %%`; an unknown directive is
copied through as `%X` (CPython). `strptime` is the inverse for the **numeric** fields
(`%Y %m %d %H %M %S %j`), at the exact widths `strftime` emits (4/2/3 digits), so every field `f`
names round-trips; a field `f` omits takes its default (time `00:00:00`) and `milli` has no
directive. `%Y` plus (`%m` and `%d`) or `%j` is required. Text directives
(`%a`/`%b`/`%p`), `%e`/`%f`, locale text (`%c`/`%x`/`%X`) and `strptime` on a `Zoned` are not
provided, and there is no local-wall-clock → `Zone` conversion (so a DST-ambiguous local time is not
a surface at all).

`parse_iso8601` parses ISO-8601 / RFC-3339, a SUBSET of Python's `datetime.fromisoformat`:
- Date: `"YYYY-MM-DD"` **or** the ISO basic `"YYYYMMDD"` (date-only means midnight).
- Time: `"HH:MM:SS"`, `"HH:MM"` (seconds default 0), `"HHMMSS"` or `"HHMM"`, after a `'T'` **or** `' '`.
- Offset (optional): `'Z'`, `'+HH:MM'`/`'-HH:MM'`, or `'+HHMM'`/`'-HHMM'`, **normalized to UTC** (Go
  `time.Parse`).
- Fraction (optional): `.fff`. The first three digits become `DateTime.milli`; a shorter fraction is
  right-padded (`.5` → 500); digits past the third are **truncated**, not rounded (`.9999` → 999), as
  CPython `fromisoformat`.
- Malformed or out-of-range fields (month 13, day 32, hour 25, second 60, non-digits, wrong widths) are
  a **clean `!e`**, never a fault. Every field is **width-checked**: month/day/time are exactly 2 digits
  and the year is **4+** digits (as `to_iso8601` pads), so `"24-01-01"` is an `!e`, not year 24.
- Round-trips: `parse_iso8601(to_iso8601(dt)) == dt` for every year of 9 digits or fewer (a wider year,
  reachable only from an epoch near the `int` limit, `!e`s).
- CPython 3.14.7 accepts more: an hour-only time (`"...T12"`), a `"+HH"` offset, a `"+HH:MM:SS"` offset,
  and ISO week dates (`"2024W011"`) are all `!e` here.
- Two limits under the UTC-only contract: precision below one millisecond is truncated, and a non-`Z`
  offset normalizes to a UTC epoch instead of round-tripping to itself.

The `DateTime` struct lives in the module (`datetime.DateTime`); if your program also defines a
top-level `struct DateTime`, use the module-qualified name.

### `std.collections` — generic single-threaded data structures
Pure-Chezzi generic structs over `T` on top of the builtin `list`/`map`, with no native surface.
`import std.collections` (or `as col`).

**Empty semantics:** every removal/peek returns `T?`. An empty container yields `None`, never a fault,
like the builtin `list.pop() -> T?`. `Sized` (`fn len(self) -> int`) also carries `is_empty()`
(`self.len() == 0`) as a **default**: `Heap`/`Deque` inherit it (they no longer declare a copy), and so
does every builtin that lists `Sized` (`List`, `Map`, `Set`, `Channel`, `str`, `bytes`, `bytearray`).
A direct call on a builtin needs `import Sized from std.collections`; a `Sized` value or bound already
names it.

**`Heap[T]`**: a binary heap over a backing `List[T]` with a comparator **closure**. The comparator
contract: `less(a, b) == true` means `a` is **more extreme** than `b`, so `a` pops **first**. Pass
`fn(a,b): a < b` for a **min-heap** (smallest first) and `fn(a,b): a > b` for a **max-heap**. This works
for any `T` (floats, custom priorities, `(priority, item)` tuples) with **no `Comparable` impl**
required. With an empty backing list the element type `T` cannot come from the data, so the binding,
return or parameter **annotation** supplies it: `h: Heap[int] = Heap([], fn(x, y): x < y)` type-checks
(the `Heap[int]` pins `T=int`, which gives the comparator `x, y: int`); a turbofish
`Heap[int]([], …)` or annotated comparator params (`fn(x: int, y: int): …`) work too.

| member | signature | semantics / complexity |
| --- | --- | --- |
| `Heap` | `Heap(data: List[T], less: fn(T,T)->bool)` | Raw constructor; `Heap([], cmp)` for an empty heap with comparator `cmp`. |
| `min_heap` | `() -> Heap[int]` | Int min-heap factory (`a < b`). |
| `max_heap` | `() -> Heap[int]` | Int max-heap factory (`a > b`). |
| `from_list` | `(xs, less) -> Heap[T]` | Heapify (push-loop, **O(n log n)**, NOT bottom-up O(n)); `xs` untouched. |
| `.push(x)` | `(T) -> None` | Sift-up. **O(log n)**. |
| `.pop()` | `() -> T?` | Remove+return the extremum (sift-down), `None` if empty. **O(log n)**. |
| `.peek()` | `() -> T?` | The extremum without removing, `None` if empty. **O(1)**. |
| `.len()` / `.is_empty()` | `() -> int` / `-> bool` | **O(1)**. |
| `.iter()` | `() -> Iterator[T]` | A snapshot cursor over the elements in no particular order (Rust `BinaryHeap::iter`); iterating does not pop. `for`, comprehensions and `List()` use it. **O(n)**. |

**`Deque[T]`**: double-ended queue, **amortized O(1) at both ends** with the **two-stack** design
(`front`/`back` backing lists; a pop whose near stack is empty drains the far stack into it once, so
each element moves between stacks at most once). `peek` reads the head/tail without rebalancing, so
peek is worst-case O(1). Construct directly, with the type written:
**`d: Deque[int] = Deque([], [])`** or **`Deque[int]([], [])`**. An unannotated local
`d := Deque([], [])` takes `T` from a later use in its scope (`d.push_back(1)`) and errors at its
binding line if its scope ends unresolved; at module level it is an error on that line. (There is no
`deque()` factory: a no-argument generic factory cannot bind `T`.)

| member | signature | semantics / complexity |
| --- | --- | --- |
| `.push_front(x)` / `.push_back(x)` | `(T) -> None` | **O(1)**. |
| `.pop_front()` / `.pop_back()` | `() -> T?` | Remove+return the head/tail, `None` if empty. **Amortized O(1)**. |
| `.peek_front()` / `.peek_back()` | `() -> T?` | Head/tail without removing, `None` if empty. **O(1)**. |
| `.len()` / `.is_empty()` | `() -> int` / `-> bool` | **O(1)**. |
| `.iter()` | `() -> Iterator[T]` | A snapshot cursor, front to back (Python `deque`, Rust `VecDeque::iter`). `for`, comprehensions and `List()` use it. **O(n)**. |

**`Counter[T: Hashable]`**: a frequency table over `Map[T, int]` (`T` must be `Hashable`,
like any map key; `Hashable` embeds `Eq`). Construct directly:
**`c: Counter[str] = Counter({})`** or **`Counter[str]({})`**. An unannotated local
`c := Counter({})` takes `T` from a later use in its scope (`c.add("a")`) and errors at its binding
line if its scope ends unresolved; at module level it is an error on that line. (No `counter()`
factory, for the same reason as `Deque`.)

| member | signature | semantics / complexity |
| --- | --- | --- |
| `.add(x)` | `(T) -> None` | `add_n(x, 1)`. **O(1)**. |
| `.add_n(x, n)` | `(T, int) -> None` | Increment by `n` (creates the entry if absent; `n` may be negative). **O(1)**. |
| `.count(x)` | `(T) -> int` | Count of `x`, **0 if never added**. **O(1)**. |
| `.total()` | `() -> int` | Sum of all counts. **O(n)**. |
| `.most_common(k)` | `(int) -> List[(T, int)]` | Top `k` `(item, count)` pairs by **descending count**; `k` clamped to `[0, len]` (`k<=0`→`[]`, `k>=len`→all). **O(n log n)**. |
| `.iter()` | `() -> Iterator[(T, int)]` | A snapshot cursor over the `(item, count)` pairs in insertion order, as a `Map` iterates; `for k, n in c` works. **O(n)**. |

**Counter tie-break:** equal counts keep **insertion order**, because `map.keys()` yields insertion
order **and** the list `sort_by` is a **stable** merge sort. Do not swap `sort_by` to an unstable sort.

**Sorted-list binary-search helpers (formerly `std.bisect`):** `bisect_left(xs, x) -> int` (leftmost
insertion index), `bisect_right(xs, x) -> int` (alias `bisect(xs, x)`, rightmost), `insort_left(xs, x)`
and `insort_right(xs, x)` (insert in place, keeping the list sorted). They take a `List[T: Comparable]`
that is already sorted ascending and compare with `<`; there is no `key` variant.

**No ordered-map wrapper:** the builtin `map` is **already insertion-ordered**
(`map.keys()`/`values()`/`for k,v in m` iterate in insertion order; `std.json`'s round-trip relies on
it). Use the builtin `map`. There is no `OrderedMap` (and no move-to-end / LRU `popitem` primitive).

### `std.codec` — schema derive, `Value` and `Shape`
`import std.codec`. Declares the `Schema` protocol (`shape`, `build`, `dump`), the attribute macros
`@rename("wire")` and `@rename_all("style")`, and the derive that generates the protocol methods for
a struct or enum that lists `Schema`. `decode[T: Schema](s: str) -> T!` and
`encode[T: Schema](v: T) -> str!` are the JSON-string pair.

The module also owns the document model the derive works over (previously `std.experiment`):
`Value` (`Null`, `Bool`, `Int`, `Float`, `Str`, `Arr`, `Obj` with checked `as_*`/`field` accessors),
`Shape`, `ShapeField`, `ShapeVariant`, and the converters `value_of(json.Json) -> Value!` and
`json_of_value(Value) -> json.Json!`. A listing module imports these names from `std.codec` too,
because the protocol signatures and generated bodies spell them there. The derive handles scalar
struct fields and scalar enum payloads only.

### `std.meta` — compile-time macro syntax tree
`import std.meta`. The AST types a `@macro` receives and returns: `Span`, `Stmt`, `Expr`,
`ExprKind`, `Pat`, `Arm`, `TypeExpr`, `Attr`, `Field`, `Param`, `Member`, `Struct`, `Variant`,
`Enum`, `Item`. Helpers: `ident(name)`, `gensym(prefix)`, `with_span(expr, span)`, `render(kind)`,
`to_source` (on `Expr`), `pat_source(pat)` (on `Pat`), `quote_str`, and `compile_error[T](msg, span)` which stops expansion
with a diagnostic. Attribute macros return `Attr`; declaration-position macros return `Item` or
`Expr` as the marking requires. See [macros](../syntax/16-macros.md).

### `std.ops` — operator and container protocols
`import Add, Sub, ... from std.ops`. Protocol declarations only; operators need no import when the
type lists the protocol. Arithmetic: `Add`, `Sub`, `Mul`, `Div`, `Mod`, `Neg`, `BitAnd`, `BitOr`,
`BitXor`, `Shl`, `Shr`, the bundle `Arithmetic`, and `Num` (sealed to `int` and `float`).
Containers: `Index[K, V]`, `IndexSet[K, V]`, `Slice[R]`, `Contains[Item]`.

### `std.convert` — conversions between types
`import From, TryFrom, Into, TryInto from std.convert`. `From[S]` (`from(x: S) -> Self`) and
`TryFrom[S]` (`try_from(x: S) -> Self!`) are static; `Into[T]` (`into(self) -> T`) and
`TryInto[T]` (`try_into(self) -> T!`) are instance methods overloaded by target type. A pair has at
most one conversion direction.
