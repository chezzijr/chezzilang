# Chezzi — Syntax Reference

A scannable cheat-sheet for the whole language. Revise from this; feed it to an LLM as context.
For the *why* behind each choice see [`spec.md`](../spec/01-overview-and-features.md); for token names see
[`src/lexer/mod.rs`](../../../src/lexer/mod.rs).

Chapters (`chezzi docs syntax` prints them in this order):

1. [Lexical basics and literals](01-lexical-and-literals.md) (§1, §2)
2. [Variables and types](02-variables-and-types.md) (§3)
3. [Operators](03-operators-and-functions.md) (§4)
4. [Functions](03-operators-and-functions.md) and [function values](04-function-values-and-control-flow.md) (§5)
5. [Control flow, indexing, comprehensions](04-function-values-and-control-flow.md) (§6, §6b, §6c)
6. [Structs](05-structs.md) (§7)
7. [Generics](06-generics.md), [protocols](07-protocols.md) and [protocol hooks](08-protocol-hooks.md) (§7b)
8. [Enums and pattern matching](09-enums-and-match.md) (§8)
9. [Errors](10-errors.md) (§9)
10. [Testing and program entry](11-testing-and-entry.md) (§9c, §9b)
11. [Strings and interpolation](12-strings.md) (§10)
12. [Concurrency](13-concurrency.md) (§11b)
13. [Imports and modules](14-imports.md) (§12)
14. [FFI](15-ffi.md) (§12b)
15. [Macros](16-macros.md) (§19)
16. [Native declarations, stdlib, full example](17-native-decls.md) (§12c to §13)
17. [Macros that rewrite a function](18-function-macros.md) (§19b)

---

## 1. Lexical basics

```chezzi
# comments start with '#' and run to end of line

# A '#' comment block touching a declaration (no blank line between) is its DOC-COMMENT,
# shown on editor hover (LSP) above the type. Stacked '#' lines join into one doc.
fn greet(name: str) {           # ^ this two-line block documents `greet`
    print("hi {name}")
}

# detached — a BLANK line below breaks the run, so this line is NOT part of the doc

# this line IS the doc for Point (adjacent, no gap)
struct Point {
    x: int
}
```

- **Blocks = `{ … }`.** A block holds statements; a newline or the `}` ends each one, and `;` is an
  error (in the inline examples of this reference a `;` stands for a line end). After a `:` stands exactly one expression, which is the value: `fn dbl(n: int) -> int: n * 2`,
  `if c: print(1)`, `1: "one"`. A statement needs a block: `if c: return 1` is ``a statement needs a
  block: write `{ … }`; a `:` takes one expression, the value``. `{}` is an empty body.
- **A `{` after a body's `:` is a map or a set, so `if c: {` with statements below it is an error**:
  ``remove the ':' before the '{'``. A set there starts on the line of its `{` (`fn f() -> Set[int]: {1, 2}`)
  or stands in parentheses. A map may start on the next line.
- **A `{` opens a block or a map/set.** After what can end a value or a type (a name, a literal, a
  closing bracket, a postfix `?`/`!`), after `..`, and after `else`, `recover`, `spawn`, `defer`,
  `parallel` and `wait` it opens a block. Everywhere else (after an operator, `:`, `:=`, `return`, `in`,
  or at the start of a line) it is a map or a set. So `spawn` and `defer` on a map literal need
  parentheses: `defer ({"a": 1}).keys()`.
- **Indentation has no meaning**, except that a method chain continues on a deeper line (below). A tab
  in indentation is a lex error. A line that holds only spaces or tabs, or only spaces or tabs and then
  a comment, is skipped as a blank line.
- **Source encoding:** files are UTF-8. One byte-order mark (`U+FEFF`) at the start of a file is
  stripped, as CPython and Go do. A `U+FEFF` anywhere else, including a second one at the start, is a
  lex error. A `chezzi.toml` whose first bytes are `EF BB BF` parses as the same file without them.
- **Logical lines** end at a newline. A CRLF pair (`\r\n`) is one newline everywhere, inside string
  and bytes literals too, as in CPython, Go and Rust; a lone `\r` is not a newline. Blank / comment-only lines are ignored. A struct, enum, protocol
  or native body takes one declaration per logical line: two fields, two variants, or a variant and a
  method on one line is a parse error.
- **A method chain continues a logical line across a newline** when the next content line is indented
  deeper and either it opens with `.` / `?.` or the line before ends with `.` / `?.`. Those lines
  are one logical line. Any other next line ends the statement.
  A dot at the same indent or a smaller one is a syntax error. See
  [operators](03-operators-and-functions.md#4-operators--precedence).
- **Identifiers:** letter or `_`, then letters/digits/`_`. Case-sensitive.
- **Doc-comments:** the plain `#` lines *immediately above* a declaration (`fn`/method, `struct`,
  `enum`, `protocol`, `type` alias, top-level binding, struct field, enum variant or protocol
  member) are its doc; one leading `# ` is stripped, and a blank line detaches the comment.
  - LSP hover shows the doc for free functions, methods, struct constructors and top-level bindings.
    For `enum`, `protocol` and `type` aliases the doc is parsed and attached but does not show on hover.
  - Macros read docs through `std.meta`: `Struct.doc`, `Enum.doc`, `Field.doc`, `Variant.doc`,
    `Member.doc` and `Item.doc()` (see [macros](16-macros.md#stdmeta)).
  - The stdlib follows the same rule: the `#` line above a `native fn` / `native ctor` in
    `std/*.chz` is what hover shows for that builtin or std function (`math.sqrt`, `xs.push`,
    `s.upper`), and it is the only copy of that one-line text. The same declarations generate the
    stdlib reference (`chezzi docs std.<module>`). `std/` is embedded in the binary as source, so
    no reinstall is needed after a plain `cargo build`.
  - LSP completion offers the members of the expression left of a `.` in code (`xs.`, `self.cfg.`,
    `math.`, `f().`, `xs[0].`, `xs.map(f).`), each with the same signature and doc hover shows. A `.`
    inside a string literal or a comment is not a member access and completes nothing.
  - Semantic highlighting is lossy on purpose: when lexing stops at an error, every token before the
    broken text still highlights, so a buffer mid-edit keeps its colors. An unterminated `"`, `b"` or
    triple-quoted literal only leaves its own text, to EOF, unhighlighted. Diagnostics still report
    the real error at its real span.
  - Hover and completion are best effort on a buffer mid-edit. When the first lex/parse error sits
    strictly BELOW the line being probed, the probe runs on a copy that keeps everything through
    that line, drops the rest, and appends the `)` / `]` / `}` still open on the kept prefix. An
    error on or above the probed line answers nothing (the probed code is inside the broken text),
    and a hover or completion on the buffer being repaired never changes the diagnostics: they
    always describe the real buffer.
  - A hover on a DECLARED function, method or struct constructor also lists its parameter names
    (`fn(a: int, b: str) -> bool`), including a variadic slot (`...xs: T`) and keyword-only
    parameters. A synthetic builtin constructor with no named parameters (`Shared(0)`) shows only
    its types. Hover still works when another line has a type error.
  - An enum-variant constructor name hovers its signature at the declaration and at a use
    (`Val(int)` → `fn(int) -> Col`, generic `Full(T)` → `fn(T) -> Box[T]`). A variant has no doc of its own.
  - The doc is the contiguous run of comment lines with no blank line before the declaration. Stacked
    lines join with newlines (one leading `# ` stripped per line). A trailing comment on the decl line
    is not a doc. Doc-comments never affect type-checking or execution.
  - Reinstall the LSP after an upgrade (`cargo install --path . --features lsp --bin chezzi-lsp`).

## 2. Literals

```chezzi fragment
42            # int   (i64)
1_000_000     # int   — '_' is a digit-group separator (only between digits)
0xFF 0b1010 0o17   # int — hex / binary / octal literals ('_' ok between digits, and ONE right after the prefix: `0x_ff`)
-9223372036854775808   # int — the i64::MIN boundary literal (the magnitude 2^63 is legal ONLY when
              #       immediately negated; a bare `9223372036854775808` is "number too large"); also `-0x8000000000000000`
3.14          # float (f64)
1_234.567_8   # float — '_' works in both parts
6.022e23  1e3  1.5e-9  2E10  1e+5   # float — scientific notation (any exponent ⇒ float, so 1e3 = 1000.0)
true  false   # bool
"hello"       # str
'hello'       # str — single quotes are equivalent to double (same escapes & interpolation)
"""say "hi" out loud"""  # str — triple-quoted; unescaped quotes allowed inside (same escapes & interpolation)
'''it's "ok"'''  # str — triple single-quote, equivalent
"hi {name}"   # str with interpolation — see §10
"emoji \u{1F600}, A=\u{41}"   # str — \u{HEX} unicode escape (1-6 hex digits)
r"\d+\s"      # str — raw string: VERBATIM; no escapes (\ is literal), no interp ({ } are literal)
r'C:\tmp'     # str — raw, single-quote / uppercase R"…" both work; cannot contain its own quote
r"""{"k": [1,2]}"""  # str — triple raw: embeds quotes + braces verbatim (best for JSON / brace-heavy)
b"\x01\x02AB"  # bytes — byte-string literal; \xHH hex byte + \n \t \r \\ \" \' \0; no \u, no interp
b'\xff'       # bytes — single quotes / uppercase B'…' both work; raw byte >=0x80 must use \xHH
bytearray.from_iter([1, 2, 3])  # bytearray — MUTABLE byte buffer; no literal, see below
[1, 2, 3]     # List[int]
{"a": 1}      # Map[str, int]
```

**`bytes` — immutable byte sequence (Python `bytes` model).**

- Escapes: `\xHH` (two hex digits, one byte `0x00`–`0xFF`, the only way to write a byte ≥ 0x80) and
  `\n \t \r \\ \" \' \0`. `\u{…}` and a raw non-ASCII source char are rejected. No interpolation.
- `b[i]` → `int` 0–255 (out of range is a recoverable panic). `b[a..b]` → `bytes` over byte offsets
  (open bounds, `Range` step, `reversed()`, negative). `for x in b` yields `int`. `b.len()` is the
  byte count.
- `==`/`!=` are structural. `bytes` is `Hashable` (a valid `map`/`set` key). `b[i] = x` is a type error.
- `print(b)` and interpolation use the Python `b'...'` repr (printable ASCII literal, others `\xHH`).

**Raw strings — `r"..."` / `r'...'` and triple `r"""..."""` / `r'''...'''`.** A raw string is an
ordinary `str`, lexed verbatim:

- No escape processing: `r"\d+"` is a backslash, `d`, `+`; `r"C:\tmp"` is a literal Windows path.
- No interpolation: `r"{}"` prints `{}`, and `r"{x}"` stays `{x}` even with `x` in scope. Use it
  instead of doubling braces (`"{{}}"`).
- The `r`/`R` prefix applies only when a quote follows at once, so a variable named `r` is unaffected (same as `b`).
- The short form cannot contain its own closing quote. The triple form embeds lone quotes, for
  example JSON: `r"""{"k": [1,2]}"""`.
- Not supported: a raw-bytes prefix `rb"..."` and Rust-style `r#"..."#` delimiters.

**`bytearray` — the MUTABLE sibling (Python `bytearray` model).** No literal:
`bytearray()` (empty), `bytearray.zeroed(N)` (N zero bytes), `bytearray.from_iter(xs)` (the bytes of
any iterable of `int`: a `bytes`, a `bytearray`, a `List[int]`, a `Range`; each element 0–255).

- `ba[i]` → `int` 0–255. `ba[i] = x` mutates in place; the value must be 0–255 and the index in range,
  else a recoverable panic. `ba[a..b]` → a NEW `bytearray` (copy, byte offsets).
- `for x in ba` yields `int`. Methods: `ba.len()`, `.push(int)`, `.pop() -> int?`,
  `.get(i) -> int?`, `.set(i, x) -> bool` (`None` / `false` where the index forms panic),
  `.extend(bytes | bytearray | List[int])`.
- `==`/`!=` are structural; `b"a" == bytearray.from_iter([97])` is content-equal (as in Python).
- `bytearray` is NOT `Hashable` (mutable, like `list`/`set`/`map`).
- Repr: `bytearray(b'...')`. `bytes.from_iter(ba)` gives an immutable snapshot; `bytearray.from_iter(b)` a mutable copy.
- A task gets a `bytearray` by handle, like a `list` (M3.4): a write in the task lands on the parent's buffer.
- Not supported: a `byte`/`u8` scalar, non-UTF-8 codecs, base64/hex.

**Built-in conversions.**

| Conversion | Form | Gives | Notes |
| --- | --- | --- | --- |
| str → bytes (UTF-8) | `s.encode()` | `bytes` | method on `str`; always succeeds (str is UTF-8 internally) |
| bytes → str (UTF-8) | `b.decode()` | `str!` | method on `bytes`; invalid UTF-8 gives an error that names the byte |
| bytearray → str (UTF-8) | `ba.decode()` | `str!` | identical to `bytes.decode()` (decodes the current buffer) |
| any iterable → list | `List.from_iter(it)` | `List[T]` | `it` is any **for-iterable**; `T` is the element type. `List[T]()` / `List()` are the empty forms. |
| any iterable → set | `Set.from_iter(it)` | `Set[T]` | dedup; `T` must be `Hashable`; `Set[T]()` / `Set()` (0 args) is the empty set |
| iterable of 2-tuples → map | `Map.from_iter(it)` | `Map[K, V]` | `it` yields `(K, V)` pairs; last-wins on dup keys; `K` `Hashable`. `Map[K, V]()` / `Map()` are the empty forms. |

`.encode()`/`.decode()` are UTF-8 only; there is no encoding-name argument.
`"héllo".encode().decode() == ?"héllo"` round-trips. `b"hi\xff".decode()` is
`!"decode: invalid UTF-8 at byte 2 (0xff)"`, and a sequence that the end of the input cuts off is
`!"decode: incomplete UTF-8 sequence at byte 0"` (`b"\xc3"`). `b.decode_lossy()` cannot fail.

`List.from_iter(it)` / `Set.from_iter(it)` / `Map.from_iter(it)` (the static `from_iter` of each type's
`native struct` decl in `std/prelude.chz`) accept any for-iterable, the same set `for x in it` accepts:
`list`, `set`, `str` (per-char `str`), `bytes`/`bytearray` (per-byte `int`), `map` (`(key, value)` pairs),
`Channel` (`List.from_iter(ch)` drains it until the channel is closed and empty), a `Range` value, and a user
struct with `next(self) -> T?`. They do not need an `Iterable[T]` bound. A call on the type's name
makes only an empty value: `List([1])` is a type error whose help names `List.from_iter(xs)`.

- `List[T]()` / `Map[K, V]()` / `Set[T]()` take a turbofish that pins the types.
- The bare `List()` / `Map()` / `Set()` take their type from the expected type on the same statement
  (`xs: List[int] = List()`), like `[]` / `{}`; in a fn or block body an unannotated local binding
  may also keep the type open and take it from a later use in its scope. A module-level untyped
  `xs := List()` is an error on its own line, and an unresolved local errors at its binding line
  when its scope ends (see "Inference" in §10). The literals stay the idiomatic empty forms.
- A turbofish on the static checks the elements: `List[int].from_iter([1, 2])` is fine,
  `List[int].from_iter(["a"])` is a static error (`iterator element type str does not match the
  declared element type int`). The elements keep their own type, so `List[int?].from_iter([5])` is
  an error too (help: `write each element as \`?x\``), and `List[int?].from_iter([?5])` checks.
- `Map.from_iter(it)`'s element must be exactly a 2-tuple `(K, V)`; anything else is a static type error.

> **`Map.from_iter(it)` vs `xs.map(f)` do not clash.** `Map.from_iter(pairs)` is a static method of the type;
> `xs.map(f)` is the `List` method. `Map.from_iter([(1, "a")])` builds a `Map[int, str]` while
> `[1, 2].map(double)` transforms a list.

**Multi-line literals & trailing commas.** Inside `[]`, `()` and a map or set newlines are
ignored, so a literal, a call's arguments or a parameter list may span lines. One optional trailing
comma is allowed before the closing delimiter: `[1, 2,]` is `[1, 2]` (a lone `[,]` / `(,)` / `f(,)`
is an error):

```chezzi
nums := [
    1, 2, 3,
    4, 5, 6,
]
m := {
    "a": 1,
    "b": 2,
}
t := (
    1,
    2,
)
```

**`(x)` is `x`; `(x,)` is a one-element tuple**, as a value, a type and a pattern. It prints with
the comma: `print((1,))` writes `(1,)`, as in Python, and its type prints `(int,)`. `fn one() -> (int,)`
returns one (Rust `(i64,)`); `a, := t` unpacks one (CPython `a, = t`); a nested one is `(b,)`
(`a, (b,) := (1, (2,))`); a `match` arm takes `(a,)`. A value list takes no trailing comma:
`x := 1,` is an error.

**Tuple elements are read with `.0`, `.1`, … (Rust's spelling), never `t[0]`.** The index must be a
literal. Tuples are immutable, so `.N` is read-only. Accesses chain: `t.0.1` is the second element of
`t.0` (the lexer never reads `0.1` after a field `.` as a float):

```chezzi fragment
t := ("a", 1)
print(t.0)        # a
print(t.1)        # 1
# t[0]  → type error: cannot index into (str, int)   (a tuple is not Indexable)
# t.0 = "b"  → type error: cannot assign to field '0' of (str, int)
a, b := t         # destructuring is the other way in — see §3
a, b := 1, 2      # a value list destructures the same way (Go, CPython)
a, (b, c) := (1, (2, 3))   # a nested target takes parentheses; `_` skips a slot
x := 1, 2         # a bare tuple ends a statement: `x` is `(1, 2)` (CPython); so do `x = 3, 4`,
                  # `return a / b, a % b` and `yield a, b`
```

**One unpacking grammar.** `:=`, `=`, `for`, a comprehension clause and a `wait` arm share one
target grammar: names separated by commas, a nested target in parentheses, `_` for a skipped slot
(`a, (b, c) := t`, `for k, (a, b) in xs`, `[a for a, (_, c) in xs]`).

- The whole target takes no outer parentheses: `(a, b) := t`, `(a,) := t` and `for (a, b) in xs`
  are errors (CPython accepts all three). A one-name group `(a) := t` is `a := t`.
- Outside `match` only tuples unpack. The element of any iterable unpacks the same way:
  `for a, b in {(1, "x")}` over a Set, a Map's `(key, value)` pair, a generator, a channel.
- A struct or an enum variant unpacks in `match` only. There is no list pattern and no `*rest`.
- Arity errors: `tuple pattern has 2 element(s), but the value has 3`; `tuple pattern cannot match a
  value of type int`.
- `_` is never a value: `for _ in xs: print(_)` is `cannot use '_' as a value`.

Use `.N` where you cannot bind names, for example in a single-expression closure:
`xs.sort_by_key(fn(p) -> int: p.1)`.
