# Chezzi — Syntax Reference

The whole language, by example. The design goals are in the [spec](../spec/01-overview-and-features.md).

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
# A comment starts with '#' and runs to the end of the line.

# The comment lines directly above a declaration are its doc.
# Two lines make one doc.
fn greet(name: str) {
    print("hi {name}")
}

# A blank line below cuts this comment off, so it is not a doc.

struct Point {
    x: int
}
```

**Blocks and `:`**

- A block is `{ … }`. A newline or the `}` ends each statement, and `;` is an error. (The inline examples of this reference
  use `;` for a line end.) `{}` is an empty body.
- After a `:` stands exactly one expression on the same line, and it is the value: `fn dbl(n: int) -> int: n * 2`,
  `if c: print(1)`, `1: "one"`.
- A statement needs a block. The error of `if c: return 1` is
  ``a statement needs a block: write `{ … }`; a `:` takes one expression, the value``.
- A `{` after the `:` is a map or a set: `fn f() -> Set[int]: {1, 2}`. So `if c: {` with statements below it is the error
  ``remove the ':' before the '{'``.

**A `{` is a block or a map/set** by what stands before it:

| before the `{` | it opens |
|---|---|
| a name, a literal, a closing bracket, a postfix `?` or `!`, `..` | a block |
| `else`, `recover`, `spawn`, `defer`, `parallel`, `wait` | a block |
| an operator, `:`, `:=`, `return`, `in`, the start of a line | a map or a set |

So `spawn` and `defer` on a map literal need parentheses: `defer ({"a": 1}).keys()`.

**Lines and characters**

- Indentation has no meaning, except that a [method chain](03-operators-and-functions.md#4-operators--precedence) goes on
  over a line end: the next line is indented deeper, and it starts with `.` or `?.`, or the line before ends with one. A line
  that starts with a dot at the same or a smaller indent is a syntax error.
- A tab in indentation is a lex error. A line with only spaces, tabs or a comment counts as blank.
- A struct, enum, protocol or native body takes one declaration per line: two fields, or a variant and a method, on one line
  are a parse error.
- Files are UTF-8. One byte-order mark at the start of a file (`chezzi.toml` too) is skipped; a `U+FEFF` anywhere else is a
  lex error.
- `\r\n` is one newline everywhere, inside string and bytes literals too. A lone `\r` is not a newline.
- An identifier is a letter or `_`, then letters, digits and `_`. Case matters.

**Doc comments**

- The `#` lines directly above a `fn`, method, `struct`, `enum`, `protocol`, `type` alias, top-level binding, struct field,
  enum variant or protocol member are its doc. One leading `# ` is removed from each line. A comment at the end of the
  declaration's own line is not a doc, and neither is a comment above an [attribute](16-macros.md#attributes): write the doc
  below the attribute.
- A doc never changes how a program checks or runs. Macros read docs through [`std.meta`](16-macros.md#stdmeta).

**In the editor (LSP)**

- Hover shows the type and the doc of functions, methods, struct constructors, top-level bindings and std members. A declared
  function, method or constructor also shows its parameter names, with variadic (`...xs: T`) and keyword-only ones. An enum
  variant shows its signature (`Val(int)` is `fn(int) -> Col`, `Full(T)` is `fn(T) -> Box[T]`). The doc of an `enum`, a
  `protocol`, a `type` alias and a variant does not show.
- A `.` after an expression completes its members (`xs.`, `self.cfg.`, `math.`, `f().`, `xs[0].`), with signature and doc. A
  `.` in a string or a comment completes nothing.
- Hover and completion work while a line below has a syntax error or any line has a type error. They give nothing when the
  first syntax error is on that line or above it.
- Highlighting stops at the first lex error, and the text before it keeps its colors.
- After an upgrade, install the server again: `cargo install --path . --features lsp --bin chezzi-lsp`.

## 2. Literals

```chezzi fragment
42  1_000_000                  # int (64-bit); '_' only between digits
0xFF  0b1010  0o17  0x_ff      # int: hex, binary, octal; one '_' may follow the prefix
-9223372036854775808           # the smallest int; without the '-' the number is too large (also -0x8000000000000000)
3.14  1_234.567_8              # float (64-bit)
6.022e23  1e3  1.5e-9  1e+5    # float: any exponent makes a float, so 1e3 is 1000.0
true  false                    # bool
"hello"  'hello'               # str: both quotes mean the same
"""say "hi" out loud"""        # str: triple quotes, "…" or '…', may hold lone quotes
"hi {name}"                    # str with interpolation, see §10
"\u{1F600}, \u{41}"            # str: \u{HEX} with 1 to 6 hex digits
r"\d+\s"  R'C:\tmp'           # str: raw
r"""{"k": [1,2]}"""            # str: raw, triple quotes
b"\x01\x02AB"  B'\xff'        # bytes
[1, 2, 3]                      # List[int]
{"a": 1}                       # Map[str, int]
{1, 2}                         # Set[int]
```

**Raw strings.** A raw string is an ordinary `str` with no escapes and no interpolation: `r"\d+"` keeps its backslash, and
`r"{x}"` is the text `{x}`.

- The `r` or `R` must touch the quote, so a variable may be named `r`.
- The short form cannot hold its own quote. The triple form can hold lone quotes, so use it for JSON.
- There is no `rb"..."` and no `r#"..."#`.

**`bytes` and `bytearray`**

| | `bytes` | `bytearray` |
|---|---|---|
| can change | no | yes |
| make one | `b"..."` | no literal: `bytearray()`, `bytearray.zeroed(n)`, `bytearray.from_iter(xs)` with any iterable of `int` 0 to 255 |
| `b[i]` | `int` 0 to 255 | the same |
| `b[a..b]` | `bytes` | a new `bytearray` (a copy) |
| `b[i] = x` | type error | changes the byte in place |
| `Hashable` | yes | no |
| prints as | `b'...'` | `bytearray(b'...')` |
| copy to the other | `bytearray.from_iter(b)` | `bytes.from_iter(ba)` |

- Escapes in `b"..."`: `\xHH`, `\n \t \r \\ \" \' \0`. A byte from 0x80 up needs `\xHH`. `\u{…}`, a non-ASCII character and
  interpolation do not work there.
- Indexes and slices count bytes. A slice takes the same bounds and step as a list slice
  ([§6b](04-function-values-and-control-flow.md#6b-indexing--slicing)).
- An index out of range, or a stored value outside 0 to 255, is a panic that `recover` catches.
- `for x in b` gives `int`s, and `b.len()` is the number of bytes.
- `==` compares the content, also between the two types.
- `bytearray` methods: `len()`, `push(int)`, `pop() -> int?`, `get(i) -> int?`, `set(i, x) -> bool`,
  `extend(bytes | bytearray | List[int])`. `get` gives `None` and `set` gives `false` where the index form panics.
- A task gets the same `bytearray`, not a copy: its writes are visible to the parent.
- There is no `byte`/`u8` scalar type.

**Conversions**

| From → to | Form | Gives |
| --- | --- | --- |
| str → bytes | `s.encode()` | `bytes`, never fails |
| bytes or bytearray → str | `b.decode()` | `str!` |
| bytes → str, with bad bytes replaced | `b.decode_lossy()` | `str`, never fails |
| iterable → list | `List.from_iter(it)` | `List[T]` |
| iterable → set | `Set.from_iter(it)` | `Set[T]`, duplicates removed; `T` must be `Hashable` |
| iterable of `(K, V)` → map | `Map.from_iter(it)` | `Map[K, V]`, the last value of a key wins; `K` must be `Hashable` |

- `encode` and `decode` are UTF-8 only. The errors are `!"decode: invalid UTF-8 at byte 2 (0xff)"` and, when the input ends
  inside a character, `!"decode: incomplete UTF-8 sequence at byte 0"`.
- `from_iter` takes everything that `for x in it` takes: a list, a set, a `str` (its characters), bytes, a map (its pairs), a
  range, a channel (until it is closed and empty), and a type that lists `Iterator[T]` or
  `Iterable[T]`.
- Elements of `Map.from_iter` must be 2-tuples; anything else is a type error.
- Type arguments check the elements and never convert them: `List[int].from_iter(["a"])` and `List[int?].from_iter([5])` are
  errors (`iterator element type str does not match the declared element type int`); `List[int?].from_iter([?5])` is fine.
- A call on the type's name makes only an empty value: `List[int]()`, `Map[K, V]()`, `Set[T]()`. `List([1])` is an error that
  names `List.from_iter(xs)`. There is no empty set literal, so write `Set()`.
- `List()`, `Map()`, `Set()`, `[]` and `{}` take their type from an annotation (`xs: List[int] = []`) or, for a local, from a
  later use. See [Inference](12-strings.md#inference).

**Several lines and trailing commas.** Inside `[]`, `()` and a map or set, newlines are ignored. One comma may stand before
the closing bracket: `[1, 2,]` is `[1, 2]`. A lone comma (`[,]`, `(,)`, `f(,)`) is an error.

```chezzi
m := {
    "a": 1,
    "b": 2,
}
```

**Tuples**

```chezzi fragment
t := ("a", 1)
print(t.0, t.1)            # a 1
t[0]                       # ✗ cannot index into (str, int)
t.0 = "b"                  # ✗ cannot assign to field '0' of (str, int)
a, b := t                  # unpack
c, d := 1, 2               # a value list is a tuple
x := 1, 2                  # x is (1, 2); also `x = 3, 4`, `return a / b, a % b`, `yield a, b`
one := (1,)                # a one-element tuple; prints (1,), its type is (int,)
```

- `(x)` is `x`, and `(x,)` is a one-element tuple, as a value, a type and a pattern.
- A value list takes no trailing comma: `x := 1,` is an error.
- The `N` of `.N` is a literal. `t.0.1` is the second element of `t.0`. Use `.N` where you cannot bind names:
  `xs.sort_by_key(fn(p) -> int: p.1)`.

**One unpacking grammar.** `:=`, `=`, `for`, a comprehension clause and a `wait` arm take the same target: names with commas
between them, a nested target in parentheses, and `_` for a slot you skip.

```chezzi fragment
a, (b, _) := (1, (2, 3))
a, := one                          # a one-element tuple
for k, (a, b) in xs {}
[a for a, (_, c) in xs]
```

- The whole target takes no parentheses, unlike Python: `(a, b) := t`, `(a,) := t` and `for (a, b) in xs` are errors.
  `(a) := t` is `a := t`.
- Outside `match` only tuples unpack, from any iterable: a map gives `(key, value)` pairs. A struct or an enum variant
  unpacks in `match` only. There is no list pattern and no `*rest`.
- Errors: `tuple pattern has 2 element(s), but the value has 3`; `tuple pattern cannot match a value of type int`.
- `_` is never a value: `for _ in xs: print(_)` is `cannot use '_' as a value`.
