### Parameterized protocols

A protocol may take type parameters. A bound or a type gives the arguments:

```chezzi
protocol Container[T] {
    fn get(self, i: int) -> T
}

fn first[X: Container[int]](c: X) -> int {   # a bound
    return c.get(0)
}
fn next_one(c: Container[int]) -> int {      # a protocol value: get gives an int
    return c.get(0) + 1
}
```

- The number of arguments must fit: `protocol 'Container' takes 1 type argument(s), found 2`.
- `Container[int]` is a type for a parameter, a return, a field or a variable. Its methods and those of its parents are
  callable, except one that takes `Self` ([object safety](07-protocols.md#object-safety)).
- Arguments must match exactly: `Container[int]` and `Container[str]` are different types. A bare `Container` as a type is
  legal, but a type that lists `Container[int]` does not satisfy it, so write the argument.
- **A bound can find its argument** from the element type: `[S: Iterable[T], T]`, `[S: Iterable[(A, B)], A, B]`,
  `[C: Index[int, V], V]`.
- A protocol of another module works in every place: `[T: mod.Named]`, `where T: mod.Named`, `[T: mod.A + mod.B]`, `[S:
  mod.Container[int]]`, `protocol P(mod.Named)`, or `import Named from mod`, also with `as`. The long form `a.b.Named` needs
  `import a.b` without `as`.

#### A parameterized protocol keys overloads

A type may declare one method name several times when it lists a parameterized protocol once per declaration. Without such a
protocol the second one is `method 'parse' is already defined`.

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

a := W.parse(3)            # the int overload
b := W.parse("ab")         # the str overload
c := W.parse[str]("ab")    # names the overload
```

| Requirement | What picks the overload |
|---|---|
| static, with a parameter of the type `S`: `fn parse(x: S) -> Self` | the argument, or `W.parse[str](…)` |
| only `self`, returns the type parameter: `fn into(self) -> T` | `r.into[float]()`, or the type of the slot |

- No other method can have overloads. The protocols of `std.convert` are of these two kinds. Their rules for shape, overlap
  and choice hold for yours too:
  [conversions](../spec/03-semantics-and-conversions.md#from-and-tryfrom-a-conversion-on-the-target).
- The `S` may be a later parameter: with `protocol Build[S] { fn build(n: int, x: S) -> Self }`, `M.build(1, "ab")`,
  `M.build(1, x="ab")` and `M.build[str](1, "ab")` pick by the second argument.
- A module that imports only `W` can call `W.parse("a")`. It does not need `Parse`.
- `[X]` is legal with one declaration too.
- **Several overloads picked by the return type** do not satisfy the protocol, because a call through it cannot pick one:
  `x: Into[int] = r` is `type R does not satisfy Into (its into is picked by the target type…)`. Call `r.into[int]()`.
- Two listed protocols with one method name and another place for `S`: `protocols Parse[S] and Pick[S] both declare 'parse'
  with different overload keys`. One type cannot have a static and an instance method of one name either.

### Iteration: `Iterable[T]` and `Iterator[T]`

| Bound | Takes | In the body |
|---|---|---|
| `[S: Iterable[T], T]` | everything that `for` takes: `List`, `Set`, `Map` (gives `(key, value)`), `str` (gives `str`), `bytes`, `bytearray`, a range, `Channel` (each received value), a cursor, a generator, your types | `for`, `.iter()` |
| `[S: Iterator[T], T]` | a cursor, which has a position: `xs.iter()`, a generator, a type that lists `Iterator` | also `.next() -> T?` |

Use `Iterable` unless you call `next()`.

```chezzi
import Iterable, Iterator from std.iter

struct Down(Iterator[int]) {
    n: int
    fn next(self) -> int? {
        if self.n == 0 { return None }
        self.n -= 1
        return ?self.n
    }
}

fn to_list[S: Iterable[T], T](xs: S) -> List[T] {
    return [x for x in xs]
}
print(to_list(Down(3)))       # [2, 1, 0]
print(to_list("ab"))          # ['a', 'b']
```

- **Your type must list the protocol.** With an unlisted `next` or `iter`, `for` is `cannot iterate over W`.
- For `Iterable[T]` write `iter(self) -> Iterator[T]`, for `Iterator[T]` write `next(self) -> T?`. An `Iterator` is also an
  `Iterable`: its default `iter` returns the value itself.
- `for`, comprehensions, `List.from_iter`, `Set.from_iter`, `Map.from_iter` and an `Iterable` bound take the same values.
- **`iter` wins over `next`** in a type that has both, in all of them. A `next` or `iter` of another signature is an ordinary
  method and changes nothing.
- A type whose `next` and `iter` give different types satisfies `Iterable` but not `Iterator`: `type Both does not satisfy
  Iterator ('next' yields int, 'iter' yields str); the bound needs one element type`. A generic type gets one answer for all
  its instantiations.
- A collection is no cursor: `type List[int] does not satisfy Iterator`. Pass `xs.iter()`.

**As a plain type.** `fn f(xs: Iterable[int])` takes a `List[int]`, and the body may use `for`, a comprehension or
`List.from_iter(xs)`. It has no `next()`: use `xs.iter()`. The argument must match exactly, but a new literal takes its
element type from the slot. This holds for `Iterable`, `Contains`, `Index`, `IndexSet`, `Slice` and `Collection`:

```chezzi fragment
x: Iterable[Any] = [1, "a"]                 # the literal is a List[Any]
m: Index[str, Any] = {"k": 1}               # a Map[str, Any]
ys := [1, 2]
z: Iterable[Any] = ys                       # error: ys is a List[int]
```

A bare `Iterable` with no argument is not iterable.

### One rule for every hook

An operator calls your method (its **hook**) exactly when both hold:

1. The type lists the protocol of the hook: `struct V(Add)`, `struct P(Hashable)`.
2. The method has the signature of the protocol: `self`, the same parameter names and types, the same return type, no type
   parameters of its own.

| Hook | Used by |
|---|---|
| `iter`, `next` | `for` |
| `index`, `slice`, `set_index` | `x[k]`, `x[a..b]`, `x[k] = v` |
| `contains` | `in` |
| `compare` | `<`, `sort`, `min`, `max` |
| `add` and the other arithmetic methods | `+` and the others |
| `hash` | a `Map` key, a `Set` element |
| `eq` | `==` |
| `str` | `print`, `"{x}"` |

The operand of `eq` may have any name.

- In a type that does not list the protocol, a method with the name of a hook is an ordinary method. The operator acts as if
  it were not there: the default display, or an error such as `W does not list Eq` or `cannot iterate over W`. Only an unlisted
  `str(self) -> str` gives a warning.
- If the type lists the protocol, a missing method or a wrong signature is an error at the declaration.
- A hook may use `yield`: `iter` can be a generator.
- `self` is legal only as the first parameter of a method in a struct, enum or protocol.

**A hook with a `where` that the instantiation fails** is a compile error at the operator: ``Box[Q]'s `eq` requires Q:
Comparable``. `print` does not check this. It always runs the `str`, which faults if the body uses the missing operation:
`struct 'Q' has no 'compare' method`. So put the bound on the type parameter, or write a `str` without a bound.

### Display: `Stringable`

`print` and `"{x}"` show every value: `Name(field=value, …)`, `Variant(payload)`. In a type that lists `Stringable`, a
`str(self) -> str` replaces that text, also inside a container:

```chezzi
import Stringable from std.string

struct Point(Stringable) {
    x: int
    y: int
    fn str(self) -> str {
        return "({self.x}, {self.y})"
    }
}

print(Point(1, 2))            # (1, 2)
print("here: {Point(3, 4)}")  # here: (3, 4)
print([Point(5, 6)])          # [(5, 6)]
```

- A `str(self) -> str` in a type that does not list `Stringable` is an ordinary method, and `print` does not use it. The
  checker warns: ``'P' writes `str` but does not list Stringable``.
- The return type may be inferred (`fn str(self): "inf"`) or an alias of `str`.
- Without the list, a static `str`, a `str` with more parameters, or one that returns another type is fine: `print` shows the
  default text, and `Type.str(…)` or `obj.str(…)` work.
- A struct or enum has `x.str()` and satisfies the bound `[T: Stringable]` only when it lists `Stringable`. With no `str`
  written, `x.str()` is `"{x}"`. A container satisfies the bound when its elements do.

**A string inside something else has quotes**, as in Python: in a container, a field or a payload, also in
`Shared(['a'])`. The result of your own `str` has none.

```chezzi
print("a, b")                 # a, b
print(["a", "b"], [""])       # ['a', 'b'] ['']
print({"k": "v"})             # {'k': 'v'}
print(["it's", "a\nb"])       # ["it's", 'a\nb']
```

- The quote is `'`, or `"` when the string has a `'` and no `"`.
- The escapes are `\\`, `\n`, `\t`, `\r`, the quote, and `\xHH`, `\uXXXX` or `\UXXXXXXXX` for a character that is not
  printable. Other non-ASCII text stays as it is: `['é', '😀']`.

**A container inside itself prints as `...`:** `[...]`, `{...}`, `Set(...)`, and `...` for a struct. The same child twice
prints in full: `[[], []]`.

```chezzi
xs: List[Any] = [1]
xs.push(xs)
print(xs)                     # [1, [...]]
m: Map[str, Any] = {}
m["a"] = m
print(m)                      # {'a': {...}}
```

A `str` of your own has no such guard. `==` or a hash on data that contains itself, and `print`, `==` or a hash on data
nested deeper than 10 000 levels, fault with `maximum structural depth (10000) exceeded`. `recover` catches it.

#### Built-in types have the methods too

Each protocol that a built-in type lists gives it a method. The operator and the method give the same result and the same
faults. The full table is in
[conversions](../spec/03-semantics-and-conversions.md#built-in-types-have-the-protocol-methods), and `chezzi docs
std.prelude` shows what each type lists.

```chezzi
xs := [1, 2, 3]
print(xs.index(0), xs.slice(0..2))          # 1 [1, 2]     xs[0], xs[0..2]
xs.set_index(0, 9)                          # xs[0] = 9
print(b"abc".contains(98), (7).add(2))      # true 9       98 in b"abc", 7 + 2
```

- On a protocol value (`x: Hashable = 5`) only a method with no `Self` operand works: `neg()`, `str()`, `hash()`, `index(k)`.
  `add` and `compare` do not ([object safety](07-protocols.md#object-safety)).
- `a.compare(b)` with a `NaN` uses the [order of `sort`](../spec/03-semantics-and-conversions.md#floats), where `0.0` and
  `-0.0` are equal: `[0.0, -0.0].min()` is `0.0`.

### Hashing: `Hashable`

A `Map` key and a `Set` element must be `Hashable`: `hash(self) -> int`, with the parent `Eq`.

| Type | `Hashable` |
|---|---|
| `int`, `str`, `bool`, `bytes` | yes |
| a tuple | when every element type is; else the error names it: `element List[int] is not Hashable` |
| a struct or enum that lists `Hashable` | yes; with no `hash` it gets one from its fields or payloads, and one that is not `Hashable` is an error there |
| a struct or enum that does not list it, also an empty one | no |
| `float`, `List`, `Map`, `Set`, `T?` | no; for an optional key declare an enum |

```chezzi
import Hashable from std.cmp

struct Point(Hashable) {             # hash and == use both fields
    x: int
    y: int
}

label: Map[Point, str] = {}
p := Point(1, 2)
label[p] = "here"
p.x = 9                              # does not change the stored key
print(label[Point(1, 2)])            # here
```

- A struct or enum that lists `Hashable` and writes `eq` must write `hash` too: ``a custom `eq` needs a custom `hash` ``.
- **Two equal keys must have equal hashes.** Two unequal keys may have the same hash, because `eq` decides
  ([limits](07-protocols.md#limits-of-a-user-eq)). A `hash` from the fields fulfils this and never faults.
- `[T: Hashable]` is enough to compare two `T`s and to use `Map[T, V]` and `Set[T]`. Without it, every mention of such a
  type is an error, also `fn h[T](xs: Set[T])`.
- A type whose `eq` has a `where` that fails is no key: ``Set element type Box[Tag]'s `eq` requires Tag: Comparable``.
- `x.hash()` is the number that the container uses. It can be negative and can change with the build.

**A key is copied when it is stored.** Every way to insert copies: `m[k] = v`, a literal, `insert`, `update`, `merge`,
`from_iter`. So a later change of your struct does not change the stored key.

- Not copied: the values of a `Map`, and a key that you only look up.
- The copy includes nested structs, enums and containers. A closure, a `Channel`, a `Shared` or a generator inside stays the
  same object.
- **Do not change a key that you get from the collection:** `for k in m.keys() { k.x = 9 }` breaks the `Map`.
- A key that contains itself, or is nested deeper than 10 000 levels, is stored without a copy. Do not change it after the
  insert.
