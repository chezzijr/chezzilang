## 10. Strings & interpolation

```chezzi
name := "chezzi"
age := 30
print("hi {name}, next year {age + 1}")   # {expr}: any expression
print("{{not interpolated}}")             # '{{' and '}}' are literal braces
print("\\d{4}", r"\d{4}")                 # \d{4} \d{4}: a hole with only digits is text
```

- Every string literal interpolates, without a prefix. The exceptions are a raw string and the name in `extern "lib"`
  (`an extern library name cannot interpolate`).
- **Quotes.** `"…"` and `'…'` are the same. The other quote needs no escape inside, and `\'` and `\"` work in both.
- **Triple quotes.** `"""…"""` and `'''…'''` have the same escapes and interpolation, and quotes inside need no escape. All
  forms can span lines.
- **Raw strings.** `r` or `R` before any quote form turns off escapes and interpolation: `r"{x}\d"` is `{x}\d`. Use them for
  regexes and JSON (`r"""{"k": [1,2]}"""`). Full rules in [§2](01-lexical-and-literals.md#2-literals).
- **Escapes.** `\n` `\t` `\r` `\\` `\"` `\'` `\0`, and `\u{HEX}` with 1 to 6 hex digits: `\u{1F600}` is 😀. An unknown escape,
  an empty `\u{}`, a missing brace, a non-hex digit, a surrogate (`D800` to `DFFF`) and a value above `10FFFF` are errors.
- An escaped brace is text: `"\u{7B}x\u{7D}"` is `{x}`, not a hole.

### What goes inside `{…}`

Any expression, with the rules of the code around the string. A call takes named arguments, defaults and variadics.

```chezzi
fn greet(name: str, greeting: str = "hi") -> str {
    return "{greeting}, {name}"
}

d := {"k": 1}
c := true
print("{greet(greeting="yo", name="ada")}")   # yo, ada: the same quotes may stand inside
print("{d["k"]} { {1, 2}.len() }")            # 1 2: a space before a set or map literal
print("{(if c: 1 else: 2):>5}")               # parentheses, because of the ':'
```

- **The first `:` outside brackets and nested strings starts the format spec.** So `{if c: 1 else: 2}`, `{fn(): 1}` and a bare
  `match` or `recover` are errors that tell you to add parentheses. `{x:=5}` is the spec `=5`. The `:` in `{m["a:b"]}` or in a
  slice is not a separator.
- **No backslash in the code of a hole:** `"{d[\"k\"]}"` and `"{x\t+ 1}"` are errors. Escapes work in the text, in a format spec
  and in a nested string: `"{'\\n'.len()}"` is `2`.
- **Line breaks and spaces** in a hole are ignored, in every quote form.
- **A `}`** in a nested string or in brackets belongs to the expression.
- **A `#`** starts a comment to the end of the line. On one line it would hide the closing `}`, which is a compile error. In a
  nested string (`{d['#']}`) or in a spec (`{n:#x}`) it is text.
- **Holes nest up to 149 levels**; one more is `too many nested interpolated strings`. A hole is one level of expression depth,
  as a parenthesis is.

**Differences from CPython's f-strings:** a nested string interpolates too, so double its braces (`"{'}}'}"` is `}`; a lone `}`
there is `unmatched '}'`), and an all-digit hole is text (`"a{4}b"` is `a{4}b`).

### Format specifiers

`{expr:spec}` takes the format spec of Python:

```
{expr:[[fill]align][sign][z][#][0][width][grouping][.precision][type]}
```

| Example | Gives | Meaning |
|---|---|---|
| `{"ab":<6}` `{"ab":>6}` `{"ab":^6}` | `ab    ` `    ab` `  ab  ` | left, right, center |
| `{"ab":*^6}` | `**ab**` | fill character |
| `{-42:=10}` | `-       42` | fill between sign and digits |
| `{42:06}` `{-7:06}` | `000042` `-00007` | zeros |
| `{5:+d}` `{42: d}` | `+5` ` 42` | sign |
| `{1234567:,}` `{1234567:_}` | `1,234,567` `1_234_567` | grouping |
| `{255:x}` `{255:X}` `{255:b}` `{255:o}` `{255:#x}` | `ff` `FF` `11111111` `377` `0xff` | other bases |
| `{3.14159:.2f}` `{0.1357:.1%}` | `3.14` `13.6%` | decimals, percent (×100) |
| `{12345.678:.2e}` `{1234567.0:g}` | `1.23e+04` `1.23457e+06` | scientific, general |
| `{-0.0001:z.1f}` | `0.0` | no `-` on a float rounded to zero |
| `{"hello":.3}` | `hel` | cut a string |
| `{s:<{w}}` `{x:{w}.{p}f}` | | width and precision from variables |

- **align**: `<`, `>`, `^`, or `=` (numbers only), with an optional **fill**: any character, except that the quote of the
  literal ends the spec. An escape works too: `{x:\u{3E}4}` is `{x:>4}`. The default is a space, right for numbers and left for
  everything else.
- **sign**: `+`, a space, or `-` (the default). Numbers only.
- **`z`**: floats only.
- **`#`**: adds `0x`, `0X`, `0o` or `0b` to `x`, `X`, `o`, `b`. On a float it forces a decimal point (`{0.5:#.0f}` is `0.`), but
  not on `inf` or `nan`. It does nothing on `d` and is an error on a string.
- **`0`**: numbers only. Sets the fill to `0` if you wrote none, and the align to `=` if you wrote none: `{-42:08}` is
  `-0000042`, `{-42:>08}` is `00000-42`, `{42:<08}` is `42000000`, `{42:*>08}` is `******42`.
- **width**: the minimum, at most 4096.
- **grouping**: `,` or `_` every three digits. `_` groups `x`, `X`, `b` and `o` in fours, and `,` is an error with them. Both are
  errors on a string. With zeros the field never starts with a separator: `{1000:08,}` and `{1000:=08,}` are `0,001,000`, nine
  characters.
- **precision** `.N`: decimals of a float, or the number of characters of a string. At most 4096. An error on an int, except
  with a float type.
- **type**:

  | Type | Meaning |
  |---|---|
  | `d` | int |
  | `x` `X` `b` `o` | int in hex, binary, octal |
  | `f` `F` | fixed, never scientific, 6 decimals by default |
  | `e` `E` | scientific, 6 decimals by default, exponent with a sign and at least 2 digits |
  | `g` `G` | fixed when the exponent is from `-4` to below the precision, else scientific; no trailing zeros unless `#`; default precision 6, minimum 1 |
  | `%` | times 100, then `%` |
  | none, with `.N` | general, but it goes scientific one exponent earlier than `g` and a whole number keeps `.0`: `{123.456:.3}` is `1.23e+02`, `{100.0:.6}` is `100.0` |

  A float type accepts an int. `E`, `F` and `G` print `INF`, `-INF` and `NAN`.

**A nested field** `{expr}` may stand only as the width or the precision (`format spec: a nested field is allowed only as the
width or the precision`).

- It must be an `int`, also in a generic function: `format spec: a nested width field must be an int, found str`. It cannot have
  a spec (`{w:3}`) or be empty.
- The value runs first, then the width, then the precision.
- A bad value faults, and `recover` catches it: `format spec: width exceeds maximum 4096`,
  `format spec: precision exceeds maximum 4096`, `format spec: width must not be negative, got -1`.

**Errors come at check time**, where Python raises `ValueError` at run time:

- An unknown type character, extra text, or a literal width or precision above 4096 is a parse error.
- A spec that does not fit the type is a type error: `{name:d}` or `{name:.2f}` on a string, `{x:d}` on a float, `{n:.3d}` on an
  int.
- A value that is not a number is formatted as its text (`bool`, a collection, `T?`, `T!E`, a struct, an enum, `bytes`, a
  function), so only the string rules fit it: `{xs:d}` on a list and `{n:+}` on an `int?` are errors, `{o:>12}` is not.
- Only a value whose type is open (a generic `T`, an `Any` or another protocol) is checked at run time, with the same text.

**Printing a float** gives the text of CPython's `repr`, with one difference: `NaN`, where CPython prints `nan`. This holds for
`print`, a hole with or without a spec, and an element of a collection. Test with `math.is_nan`, not with the text.

- It is the shortest text that reads back as the same float. A whole float keeps `.0` (`5.0`).
- It is scientific when the exponent is below `-4` or at least 16: `1e+16`, `1000000000000000.0`, `1e-05`, `1.5e+300`.
- `json.stringify` writes floats in the same way.

### Built-in methods on core types

None of these needs an import. `chezzi docs std.prelude` has every signature. A character is a `str` of length 1; there is no
`char` type.

| `str` | |
|---|---|
| size, case | `len()` `upper()` `lower()` `capitalize()` `title()` `swapcase()` `casefold()` |
| trim | `trim()` `strip()` `lstrip()` `rstrip()`; with `?"xy"` the last three strip these characters instead of blanks; `strip_prefix(p)` `strip_suffix(s)` |
| split | `split(sep)` `split(sep, 1)` (at most 1 split) `rsplit(sep, 1)` (from the right) `split_whitespace()` (no empty pieces) `split_lines()` (LF, CRLF, lone CR) `chars()`: all `List[str]` |
| split in three | `partition("=")` `rpartition("=")`: `(before, sep, after)` at the first or last `=` |
| join, build | `",".join(parts)` `a + b` `repeat(n)` `reversed()` `replace(old, new)` |
| pad | `pad_left(4, "0")` `pad_right(4, " ")` `center(9, "*")` `zfill(5)` `expandtabs(4)` |
| search | `contains(x)` `starts_with(x)` `ends_with(x)` `count(x)` `index_of(x)` `index_of(x, start)`: `-1` if absent |
| test | `is_digit()` `is_alpha()` `is_alnum()` `is_space()` `is_cased()` |
| convert | `try_into[int]()` → `int!`, `try_into[float]()` → `float!`; `ord(c)` and `chr(n)` fault on a bad value, `c.to_ord()` → `int?` and `n.to_chr()` → `str?` do not |

| `List` | |
|---|---|
| change in place | `push(x)` `pop()` → `T?` `extend(ys)` `reverse()` `sort()` `sort_by(fn(a, b) -> int)` (negative: `a` first) `sort_by_key(fn(x) -> K)` (`K`: `Comparable`); the sorts are stable and ascending |
| new list | `concat(ys)` `copy()` (shallow) `sorted()` `map(f)` `filter(p)` `flat_map(f)` `partition(p)` → `(matching, rest)` |
| one value | `len()` `contains(v)` `index_of(v)` `sum()` (empty: `0`, or `0.0` for `List[float]`) `any(p)` `all(p)` `find(p)` → `T?`, the first match; `fold(init, f)` `reduce(f)` (faults on an empty list) |

An index that may be out of range has a form that does not fault. The index rule is that of `xs[i]`, so `-1` is the last one:

| Faults | Does not fault |
|---|---|
| `xs[i]` (also on `str`, `bytes`, `bytearray`) | `xs.get(i)` → `T?` |
| `xs[i] = v` (also on `bytearray`) | `xs.set(i, v)` → `bool`: `false` and no change on a bad index (or a bad byte) |
| `xs.remove(i)` | `xs.try_remove(i)` → `T?` |

Other iterables (a set, a map, a string, a range, a generator) use the lazy functions of `std.iter`:
`for i, c in iter.enumerate("ab")`, `List.from_iter(iter.map(gen(), f))`.

**`Map`:** `get(k)` → `V?` `contains(k)` `keys()` `values()` `items()` → `List[(K, V)]` `remove(k)` → `V?` `len()` `copy()`
(shallow) `merge(n)` (a new map; `n` wins) `update(n)` (in place). `m[k]` faults on a missing key; `m[k] = v` inserts or updates.
A map iterates over `(key, value)` pairs in insertion order; `k in m` tests a key.

**`Set`:** `{a, b, c}` removes duplicates and keeps the insertion order. `{}` is the empty *map*; write `Set()`, or
`Set.from_iter(xs)`. Elements must be [`Hashable`](08-protocol-hooks.md#hashing-hashable): `int`, `str`, `bool`, a
tuple of these, or a struct or enum with `hash` and `eq`; a `float` is not. `insert(x)`, `remove(x)` and
`contains(x)` → `bool`; `len()` `union(t)` `intersection(t)` `difference(t)` `copy()` (shallow). `==` ignores the order.

### Inference

**Signatures are written; bodies are inferred.** A value such as `[]`, `{}`, `Set()` or `None` has an open type. Where it can
get its type depends on where it is bound:

- **A local** may get it from a later use, until its scope ends: a method call, an assignment, a call, an index, a field, a
  comparison, a `return`.
- **A module global** must get it on its own statement.

```chezzi
g: List[int] = []            # a global: annotate it, or write List[int]()

fn f() {
    xs := []
    m := {}
    xs.push(1)               # xs is a List[int]
    m["a"] = 2               # m is a Map[str, int]
    print(xs, m)
}
```

| You write | Verdict |
|---|---|
| a global with an open type: `xs := []`, `m := {}`, `s := Set()`, `z := None`, `h := [None]`, `t := ([], 1)`, `c := Shared(None)`, `v := Box.new()`, `e := Bx.Empty`, `ys := id([])` | error at its line |
| a local that no use decides before its scope ends: `fn f() { xs := [] }` | error at the line of the binding |
| a local with a later use: `xs.push(1)`, `m["a"] = 2`, `s.insert(3)`, `ys := [xs]` then `ys[0].push(1)`, `g := ident` then `g(5)`, `g := fn(): xs.push(7)` | accepted |
| the parts of an open element: `for r, c in buckets[0] { … }`, then `buckets[0].push((1, 2))` | accepted |
| the type in the same statement: `xs: List[int] = []`, `List[int]()`, `z: int? = None`, `Box[int].new()`, `Bx[int].Empty`, `f([])` for a typed parameter, `return []` in a typed function, a typed field or element | accepted |
| values that give a type: `[1, 2]`, `[None, ?7]` (`List[int?]`), `if c: None else: ?7`, `?5` (`int?`), a lambda, `id(5)` | accepted |
| an open value that is not stored: `print(None)`, `print([])`, `[] == []`, `for x in []`, `[].len()` | accepted |

**Which uses decide a type.** A place that takes one type decides it: a parameter, a return type or a field; an index or a range
bound (`int`); a condition or an operand of `and`, `or`, `not` (`bool`); a literal or tuple pattern; the item of `x in c`; the
other operand of a comparison, of a bitwise operator, or of `+` with a `str` or a list. So a loop above the `push` may use its
variable: `for r, c in buckets[i] { print(grid[r][c]) }`.

A place that takes several types decides nothing: `x + 1` (`int` or `float`), `-x`, `x in b"ab"`. The same holds for an `Any`
parameter, so a list that is only printed stays open.

**The errors:**

- A use that needs a known type (a method, field, index, operator or call on the open value) is one error at that use:
  ``this value's type is not known here — annotate the binding that declares it (e.g. `xs: List[int] = ...`)``.
- A binding that stays open is one error at its line, and the types in it are examples:
  ``cannot infer the element type of `xs`: write `xs: List[int] = ...` or `xs := List[int]()` ``. Other forms:
  ``cannot infer the key and value types of `m` ``, ``cannot infer the type of `z` from `None` ``,
  ``cannot infer the success type of `r` `` (write `r: int! = recover: ...`), ``cannot infer the type arguments of `c` ``.
- A later use with another type is a mismatch at that use: `argument 1 of 'push': expected int, found str`. For mixed elements,
  annotate with a protocol: `shapes: List[Shape] = []`.
- A generic function as a value needs a type or a later call in its scope, else
  `'ident' is generic and T is not determined here, so it cannot become a function value`. Write `g := ident[int]` or
  `g: fn(int) -> int = ident`.
- A closure parameter that gets its type from an open argument is an error that names it: in
  `fold(xs, [], fn(acc, x): acc + [x])`, pass `List[int]()`.
- A closure with an open body is `cannot infer return type of '<closure>'; add a -> annotation`: `g := fn(): []`.
