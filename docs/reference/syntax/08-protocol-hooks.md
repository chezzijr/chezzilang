### Parameterized protocols

A protocol may take type parameters (`protocol Container[T]`). A bound supplies the arguments, and a
type satisfies it with them substituted:

```chezzi
protocol Container[T] {
    fn get(self, i: int) -> T
}

fn first[X: Container[int]](c: X) -> int {   # T pinned to int; c.get(0) is int
    return c.get(0)
}
```

- The number of args must match the arity (a bare protocol takes none).
- A parameterized protocol is a value type too: `c: Container[int]` is a valid parameter, return,
  field or reassignment slot (an existential). Its methods and its embeds' methods are callable,
  except a method taking `Self`. The args are checked at every store/pass and erased at runtime. A
  method that returns the protocol's param recovers the arg: `c.get(0)` on a `Container[int]` is `int`.
- Value-position protocols are invariant: `Container[int]`, `Container[str]` and bare `Container` are
  three distinct types (no `Iterator[int]`→`Iterable[int]` subsumption). A bare generic protocol as a
  value type has unbound params, so a struct with a concrete-typed method does not conform; supply the args.

```chezzi
protocol Container[T] {
    fn get(self, i: int) -> T
}

fn first(c: Container[int]) -> int {   # existential value slot
    return c.get(0) + 1               # c.get(0) recovers to int
}
```

#### A parameterized protocol keys overloads

A type may declare one method name several times when its declaration lists a parameterized protocol
that keys it, one declaration per argument (Rust's several `impl Parse<S> for W`). The key is the
requirement's parameter that names the protocol's type parameter (a static `fn parse(x: S) -> Self`:
the argument picks), or the return of a `self`-only method that is the type parameter
(`fn into(self) -> T`: the call's `[T]` or its annotation picks). `m[X]` names the type at the key,
one declaration or several: `W.parse[str]("ab")` runs the `str` overload, `r.into[float]()` the
`float` one. `std.convert`'s `From`, `TryFrom`, `Into` and `TryInto` are such protocols; any user
protocol is too:

```chezzi
protocol Parse[S] {
    fn parse(x: S) -> Self
}

struct W(Parse[int], Parse[str]) {
    n: int
    fn parse(x: int) -> W {
        return W(x)
    }
    fn parse(x: str) -> W {
        return W(x.len())
    }
}

a := W.parse(3)       # the int overload
b := W.parse("ab")    # the str overload
```

- Only a parameterized protocol the DECLARATION LISTS keys its methods: overloading `from` needs
  `From[int]`/`From[str]` in the struct's list (and `import From from std.convert` to spell the
  name). Without one, a repeat is *method 'parse' is already defined*, as is every repeated plain
  method (no free overloading, as in Rust, Go and Python).
- The key is decided once, at the declaration, and travels with the type: a module that imports only
  `W` calls `W.parse("a")` with no import of `Parse`.
- The receiver decides which protocols can key a method: a static `parse` is keyed only by a
  static requirement (`Parse[S]`'s `parse(x: S)`), an instance one only by an instance requirement
  (`Emit[T]`'s `parse(self) -> T`), so two listed protocols do not conflict. Two listed protocols
  whose requirements of one receiver key one name differently (`parse(x: S)` and
  `parse(n: int, x: S)`) are *protocols Parse[S] and Pick[S] both declare 'parse' with different
  overload keys*.
- Several declarations keyed by the RETURN make the type no value of the protocol: a call through a
  protocol value, a bound or `P.m(x)` names the method alone, and generics are erased, so it cannot
  pick one. `x: Into[int] = r` is *type R does not satisfy Into (its into is picked by the target
  type…)*. Call `r.into[int]()`, or declare one `into`.
- The key may be a later parameter: `protocol Build[S] { fn build(n: int, x: S) -> Self }` picks by
  the second argument (`M.build(1, "ab")`, `M.build(1, x="ab")`, `M.build[str](1, "ab")`).
- The declaration rules (shape, overlap) and the picks are the conversions' rules:
  [`03-semantics-and-conversions.md`](../spec/03-semantics-and-conversions.md).

> **A protocol crosses a module boundary like any other declaration.** `mod.Named` and
> `import Named from mod` (with or without `as`) resolve, in a bound too: `[T: mod.Named]`,
> `where T: mod.Named`, `[T: mod.A + mod.B]`, `[S: mod.Container[int]]` and a parent
> `protocol P(mod.Named)`. A static requirement dispatches as for `[T: Named]`. The last segment is the protocol
> and the rest is the module: `[T: a.b.Named]` names module `a.b` and needs an un-aliased `import a.b`.

### Iteration: `Iterable[T]` and `Iterator[T]`

The `std.iter` protocols `Iterable[T]` and `Iterator[T]` are parameterized bounds that **recover** `T` from the
iterand's element (user protocols take their args explicitly). `T` then reaches the loop variable and
the return type. Recovery unifies structurally, so `Iterable[(A, B)]`, `Iterable[A?]` and
`Index[int, (A, B)]` recover every type param they mention. The two differ in what they accept (Rust's
`IntoIterator` vs `Iterator`):

- `[S: Iterable[T], T]`: **anything you can iterate.** Built-in `list`/`set`/`map`/`str`/`bytes`/
  `bytearray` (str → str, map → (key, value) pairs, a Channel → each received value), a `.iter()`
  cursor, a generator, and any struct with `next(self) -> T?`. Use this by default.
- `[S: Iterator[T], T]`: **a cursor** that holds a position, so the body may call `s.next()`. A
  `.iter()` cursor, a generator, or a struct with `next`. A raw collection does not satisfy it; pass `xs.iter()`.

```chezzi
import Iterable from std.iter

fn to_list[S: Iterable[T], T](xs: S) -> List[T] {
    out: List[T] = []
    for x in xs {            # x : T
        out.push(x)
    }
    return out
}
to_list("ab")              # ["a", "b"]   (T = str)
```

`Iterable[T]` promises only `.iter() -> Iterator[T]`; `Iterator[T]` also promises `.next()`. Every
`Iterator` is `Iterable`: `iter` is a default of `Iterator` that returns the value itself. A type that
lists `Iterator[T]` fits an `Iterator[T]` slot, bound or not, unless its own `iter` yields another
element type (below) or has a `where` that the value fails. A struct with only
`iter(self) -> Iterator[E]` satisfies `Iterable` and is for-iterable, but its element is not recovered
in bound position: bound it with a concrete arg (`[S: Iterable[int]]`) or annotate the parameter
`Iterable[int]`.

**`iter` wins over `next`.** A type with both hooks is iterated through `iter` by every consumer:
`for`, a comprehension, `List()`, `Set()`, `Map()`, a `[S: Iterable[T]]` bound and `.iter()` (Python's
`for` calls `__iter__`). A `next` that does not satisfy `Iterator`'s requirement (extra parameters, a
return that is not `E?`, no `self`) is an ordinary method: it never runs under `for` and does not stop
a conforming `iter`.

**The `Iterator[T]` bound has one element type.** In a `[S: Iterator[T], T]` body, `s.next()` runs
`next` while `for q in s` and `List.from_iter(s)` run `iter`. A type whose two hooks yield different types does
not satisfy `Iterator` (it still satisfies `Iterable`). A generic `Both[T]` gets one answer for every
instantiation.

```
import Iterable, Iterator from std.iter

struct Both(Iterable[str], Iterator[int]) {
    n: int
    fn next(self) -> int? { return None }
    fn iter(self) -> Iterator[str] { return ["a", "b"].iter() }
}

for q in Both(2): print(q)                 # a, b: `iter` wins
fn first[S: Iterator[T], T](s: S) -> T? { return s.next() }
first(Both(2))
# error: type Both does not satisfy Iterator ('next' yields int, 'iter' yields str); ...
```

`Iterable[T]` also works as a plain parameter type (`fn f(xs: Iterable[int])`): the body may
`for v in xs`, `[v for v in xs]` or `List.from_iter(xs)`. It is invariant: a `List[int]` value is an
`Iterable[int]`, not an `Iterable[Any]`. A new literal takes its element type from the protocol, for every
protocol that its type lists (`Iterable`, `Contains`, `Index`, `IndexSet`, `Slice`, `Collection`):

```chezzi fragment
x: Iterable[Any] = [1, "a"]                 # ok: the literal is a List[Any]
m: Index[str, Any] = {"k": 1}               # ok: a Map[str, Any]
ys := [1, 2]
z: Iterable[Any] = ys                       # error: ys is a List[int] already
```

A bare `Iterable` with no arg is not iterable. An `Iterable[T]` value has no
`.next()`; take a cursor with `xs.iter()`.

### One rule for every hook

A method is the hook an operator calls (`iter` / `next` for `for`, `str` for `print`, `index` /
`slice` / `set_index` for `x[k]`, `contains` for `in`, `eq` for `==`, `hash`, `compare`, the arithmetic
methods) exactly when the type **lists** the hook's protocol (`struct P(Stringable)`,
`struct V(Add)`, `enum E(Eq)`) and writes the method with the builtin protocol's requirement:
`self` first, the protocol's parameter and return types, no type parameters of its own — with ONE
exception. **`Eq` and `Stringable` are free**: every struct/enum has them, so an
`eq(self, other: Self) -> bool` or `str(self) -> str` with those exact parameter TYPES is the hook
without a listing. For those two, parameter NAMES are not checked (labels are surface-only), so
`fn eq(self, o: P)` and `fn eq(self, other: P)` are the same hook. Listing either protocol for the
hook changes no behaviour. An unlisted method of any OTHER hook's name is an ordinary method.

- A method with a hook's name that does not satisfy the requirement is an ordinary method. The
  operator acts as if there were no hook (default display, structural `==`, the usual "cannot iterate
  / index" error), the bound `T: P` rejects the type, and a call by name (`Temp.str(21)`) works.
- A hook may use `yield`; the operator then gets the generator.
- `self` is the receiver only as the first parameter of a method in a struct, enum or protocol body.
  Any other parameter named `self` is an error.

There is no near-miss warning: an unlisted (or wrongly-shaped) method of a hook's name is simply an
ordinary method, and the operator behaves as if the type had no such method — except the free `Eq`
and `Stringable` hooks above. A listed protocol whose method is missing or has the wrong signature
is a declaration error instead.

**A conditional hook whose `where` bound fails the instantiation.** `==` and an explicit
`Stringable` slot reject it (`Box[Q]`'s `eq` requires `Q: Comparable`). A bare `print` /
interpolation has no check-time decider for `str`, so a conditional `str` whose bound fails faults at
run time; put the bound on the type parameter or write an unconditional `str`.

### Display: `Stringable`

The prebuilt **`Stringable`** protocol (`str(self) -> str`) sets how a value renders. A struct or enum
that lists `Stringable` and writes `str(self) -> str` replaces its default repr (`Name(field=value, …)`, `Variant(payload)`) in
`print` and `{…}` interpolation, also when nested in a list / tuple / map / set / enum
payload. It works as a bound (`fn show[T: Stringable](v: T)`).

`int`/`float`/`bool`/`str` satisfy `Stringable`; `v.str()` renders as `"{v}"`, in an erased body and
on a concrete value alike: `(5).str()` is `"5"` (wave 24 F4). A built-in type never meets a user
protocol, also not one of the same shape.

**A protocol a built-in type lists is a method of the type, and the operator gives the same result.** Call
it on a value, in a `[T: P]` body, or through a protocol value:

```chezzi
xs := [1, 2, 3]
print(xs.index(0), xs.slice(0..2))          # 1 [1, 2]     xs[0], xs[0..2]
xs.set_index(0, 9)                          # xs[0] = 9
print({"a": 5}.index("a"))                  # 5
print(b"abc".contains(98), (7).add(2))      # true 9       98 in b"abc", 7 + 2
```

`chezzi docs std.prelude` shows what each type lists: `native struct List[T](…, Index[int, T], …)`.

- `a.add(b)` ≡ `a + b` (same overflow / divide-by-zero fault); `c.index(k)` ≡ `c[k]` (negative
  indexing, same out-of-bounds message); `c.slice(0..2)` ≡ `c[0..2]`; `x.hash()` is the hash `x` gets
  as a key. A type that defines the method gets its own.
- Through a protocol-typed value (`x: Hashable = 5`) only grants with no `Self` argument are callable:
  `neg()`, `str()`, `hash()`, `index(k)`. `add`/`sub`/`mul`/`div`/`mod`/`compare` are rejected:
  `method 'add' is not callable through the protocol value Add — ... Bind the receiver with a generic
  parameter instead: `[T: Add]``.
- `Iterator`'s `next` on a raw collection faults (use `for`, or `.iter()`).
- `a.compare(b)` with a NaN never faults: it uses the total order of `sort()` / `.min()` / `.max()`
  (`f64::total_cmp`), while `<`/`<=`/`>`/`>=` stay IEEE (`false` for NaN). `+0.0` and `-0.0` are equal
  in that order (a stable sort keeps their order; `[0.0, -0.0].min()` is `0.0`, like CPython).

**Display-hook resolution.** `print` and interpolation use your `str` method only when it conforms
to `Stringable`: one `self` parameter and a `str` return (written, inferred, or a `str` alias). A static
`str`, a `str` with extra parameters, or one that returns another type is not the display hook: the
value prints with the default repr, `print` never calls the method, and `obj.str(…)` / `Type.str(…)`
work as written. The checker decides this once.

```chezzi
struct Point {
    x: int
    y: int
    fn str(self) -> str {
        return "({self.x}, {self.y})"
    }
}

print(Point(1, 2))            # (1, 2)        — not Point(x=1, y=2)
print("here: {Point(3, 4)}")  # here: (3, 4)
print([Point(5, 6)])          # [(5, 6)]      — dispatches when nested too
```

**A nested `str` is quoted (`str` vs `repr`).** A string on its own prints bare. Inside something
else (a list/tuple/map/set element, a struct field, an enum payload) it is quoted and escaped, as in
Python:

```chezzi fragment
print("a, b")                 # a, b
print(["a", "b"])             # ['a', 'b']       — two elements
print(["a, b"])               # ['a, b']         — one element (was identical before)
print([""])                   # ['']             — one empty element (printed as [] before)
print({"k": "v"})             # {'k': 'v'}
print(["it's", "a\nb"])       # ["it's", 'a\nb'] — CPython quote choice + escapes
print(Point(1, 2))            # (1, 2)           — a `str` hook's output is NOT quoted
```

- The quote is `'`, or `"` when the string contains a `'` and no `"`.
- Escapes: `\\`, `\n`, `\t`, `\r`, the quote, and every non-printable character (`\xHH` / `\uXXXX` /
  `\UXXXXXXXX`, CPython's widths). Printable non-ASCII stays literal (`['é', '😀']`).
- A combining mark such as `U+0301` is escaped (CPython prints it literally).
- The rule applies inside a wrapper: `print(Shared(["a"]))` is `Shared(['a'])`. A `str(self)` hook's
  result is never quoted.

**A container that contains itself prints the back edge as `...`** (CPython's rule): `[...]`, `{...}`,
`Set.from_iter(...)` or `...`. Only an object still being rendered counts, so a shared acyclic child prints in full:

```chezzi
xs: List[Any] = [1]
xs.push(xs)
print(xs)                     # [1, [...]]
m: Map[str, Any] = {}
m["a"] = m
print(m)                      # {'a': {...}}
x: List[Any] = []
print([x, x])                 # [[], []]       — shared, not cyclic
```

A `str(self)` hook is not guarded. `==` and hashing on cyclic data fault with `maximum structural
depth` (`recover` catches it). An acyclic nest deeper than 10 000 levels faults on print.

### Hashing: `Hashable`

The prebuilt **`Hashable`** protocol (`hash(self) -> int`, and it embeds `Eq`) governs `map` keys and
`set` elements.

- `int`/`str`/`bool`/`bytes` satisfy it. A struct satisfies it by listing `Hashable`; if it writes no
  `hash(self) -> int`, one is DERIVED from its fields (every field must be `Hashable`, and a failing
  field is an error at that field). An enum still writes `hash` itself (the derive covers structs).
  `Hashable` embeds `Eq`, so listing it also grants the `Eq` hook: a written
  `eq(self, other: Self) -> bool` is the equality `==` and a `Map`/`Set` key use; with no
  `eq`, equality stays structural. A custom `eq` needs a custom `hash` (the derived field-wise hash
  would disagree with it), so writing one without the other is an error. No struct or enum is a key
  on its own, not even an empty struct. `float` is rejected (NaN).
- The derived hash xors the field hashes (addition would fault on i64 overflow), so it never
  faults on a value and equal values hash equal. Collisions are allowed; `eq` confirms each probe.
- A tuple is `Hashable` when every element type is: `{(1, 2): "a"}` and `{("a", true)}` work. A
  rejection names the element (`element List[int] is not Hashable`).
- `T?` is not a key; declare an enum with `hash` and `eq`. A wrapper type takes none of `T`'s
  protocols (owner decision 2026-10-21; Rust accepts a nullable wrapper of an integer as a key).
- A struct or enum key is hashed by `hash()` and confirmed by its own `eq`.
- Contract: two keys that `==` calls equal must hash equal (see the `eq` limits in
  [Protocols](07-protocols.md#equality-eq)).
- In a `[T: Hashable]` body `x.hash()` is the hash the container uses. The number is unspecified (a
  build-dependent 64-bit value, possibly negative).

**`Hashable` embeds `Eq`, so `[T: Hashable]` is enough for a `Map`/`Set` keyed on `T`.** A
`[T: Hashable]` body may write `a == b`, `Set.from_iter(xs)` or `{x: 1}`; a redundant `+ Eq` still checks and
says the same. The key check runs on every `Map[T, _]`/`Set[T]` type the signature or body spells,
even a bare mention, and a bound-free `fn h[T](xs: Set[T])` is rejected. A type whose `eq` cannot
hold for the instantiation (`Box[Tag]` with `eq ... where T: Comparable`) is not `Hashable`, so it
is no key. This is Go's `comparable` and Python's `__hash__` plus `__eq__` pairing; Rust spells it
`Eq + Hash`.

**Keys are value types (Go model).** A `struct`/`enum` key or element is deep-copied when stored, so
mutating your original after the insert cannot corrupt the stored key.

- Every insert path copies: `m[k] = v`, `{k: v}` and `{a, b}` literals, `set.insert`, `Map.insert`, `Map.update` /
  `Map.merge`, `Map.from_iter(it)` / `Set.from_iter(it)`.
- Map **values** are not copied. A lookup key (`m[k]`, `k in m`, `s.contains(k)`) is not copied.
  Scalar keys need no copy.
- The copy covers mutable aggregates (nested structs/enums/lists/maps/sets). A by-reference value
  inside (a closure, `Channel`, `Shared`, a live generator) stays shared; it compares by identity.
- A cyclic key, or one nested deeper than `MAX_STRUCTURAL_DEPTH` (10000), is stored by reference, so
  mutating it after insert can corrupt the collection. Use shallow acyclic keys.
- A key from `keys()` or from iterating a `map`/`set` is the stored key. Mutating it
  (`for k in m.keys() { k.x = 9 }`) corrupts the collection. Do not mutate keys you get from iteration.

```chezzi
import Hashable from std.cmp

struct Point(Hashable) {
    x: int
    y: int
    fn hash(self) -> int {
        return self.x * 31 + self.y
    }
    fn eq(self, other: Point) -> bool {
        return self.x == other.x and self.y == other.y
    }
}

label: Map[Point, str] = {}
label[Point(1, 2)] = "here"      # struct key — hashed via Point.hash
print(label[Point(1, 2)])        # here

p := Point(1, 2)
label[p] = "again"
p.x = 9                          # mutating the original can't touch the stored key
print(label[Point(1, 2)])        # still "again" — the stored key was snapshotted
```
