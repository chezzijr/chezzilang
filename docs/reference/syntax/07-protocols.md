### Protocols

A **protocol** is a named set of methods. A method without a body is **required**. A method with a body is a **default**.
A type satisfies a protocol only when its declaration **lists** it. In Python and Go the right methods are enough; here
they are not.

```chezzi
protocol Shape {
    fn area(self) -> int
    fn describe(self) -> str { return "area {self.area()}" }    # a default
}

struct Sq(Shape) {
    side: int
    fn area(self) -> int { return self.side * self.side }
}

fn show[T: Shape](x: T) { print(x.describe()) }      # a bound
s: Shape = Sq(3)                                     # a protocol value
print(s.area())                                      # 9
show(Sq(2))                                          # area 4
```

- An enum and a generic type list protocols in the same way: `enum E(P)`, `struct Box[T](P)`.
- With the method but not the list: ``type S does not satisfy P (S does not list P; add it: `struct S(P)`)``.
- The type writes each required method with the types and [parameter names](#protocol-parameter-names) of the protocol.
  `Self` in a signature is the type that lists the protocol.
- A protocol declares each method name once.
- From another module: `import Shape from shapes`, or `shapes.Shape`.

#### Defaults

A type that lists the protocol gets its defaults. A method of the same signature **overrides** the default, also through a
protocol value and a bound.

```chezzi
protocol B {
    fn b(self) -> int
    fn a(self) -> int { return 1 }
}
struct Over(B) {
    fn b(self) -> int { return 5 }
    fn a(self) -> int { return 7 }            # overrides
}
struct Other(B) {
    fn b(self) -> int { return 5 }
    fn a(self, k: int) -> str { return "own" } # another signature: an ordinary method
}
fn call[T: B](x: T) -> int { return x.a() }
x: B = Over()
print(x.a(), call(Over()), B.a(Over()))       # 7 7 1
print(call(Other()), Other().a(2))            # 1 own
```

- The signature is the parameter types and the return type. The same types with other parameter names are an error (the names
  of `eq`, `ne` and `str` are free).
- **A method of another signature is ordinary:** `d.m()` calls it, and a protocol value, a bound and `Protocol.m(d)` run the
  default.
- A type that lists a protocol twice (`P[int], P[str]`) overrides only with a signature that fits both. A method with a
  `where` that some instantiation fails does not override.
- A data field with the name of a default is no method: `d.m` reads the field and `d.m()` runs the default. A field that
  holds a function wins: `d.m()` calls it.
- The body of a default may call the required methods and the other defaults on `self`. It sees no fields and cannot call a
  static method through `Self` (`Self.make()`).
- Two listed protocols that default one name: `'O' inherits 'a' from both A and B`, until the type writes that method.
- **A default is not a hook.** A default `str` or `eq` in your protocol does not change `print` or `==`.

The std defaults are `Sized.is_empty` (`self.len() == 0`), `Eq.ne` (`not self.eq(other)`), `Iterator.iter` (the value itself)
and `Error.origin` ([errors](10-errors.md)). To call one, import its protocol: `xs.is_empty()` without
`import Sized from std.collections` is `type List[int] has no method 'is_empty'`. A bound in your code names the protocol
already, and `origin` needs no import. `!=` never calls your `ne`: it negates `eq`.

#### Calling a method through the protocol: `Protocol.method(value, …)`

`Shape.area(sq)`, `Error.origin(e)`, `Eq.eq(1, 2)`: the receiver is the first argument. A default runs the body of the
**protocol**, also when the type overrides it. A required method runs the one of the receiver.

- The receiver must satisfy the protocol that you name, also for a method of a parent: `Kid.first(x)` needs an `x` that lists
  `Kid`.
- The list of the receiver gives the type: with `struct S(P[int])`, `P.get(S(1))` is an `int`. Written type arguments must be
  listed ones, and they pick one of two: `Sh[str].show(Two(), "x")`.
- A static requirement has no receiver, so `P.mk()` is an error. Call it on a type or through a bound.
- `defer P.m(x)` and `spawn P.m(x)` read `x` at the statement.

| Program | Error |
|---|---|
| `Sized.len(5)` | `type int does not satisfy Sized` |
| `P[str].get(S(1))` with `struct S(P[int])` | `type S does not satisfy P[str] (S lists P[int])` |
| `Sh.show(Two(), 1)` or `Two().show(1)`, with `struct Two(Sh[int], Sh[str])` and a default `show(self, x: T)` | `type Two does not satisfy Sh in one way (Two lists Sh[int], Sh[str])` |
| `Add.add(a, b)` or `a.add(b)` on two values of a `protocol V(Add)` | `method 'add' is not callable through the protocol value V` (see [object safety](#object-safety)); `Eq.eq(a, b)` runs |
| `x: P[int] = Two()` where `Two` lists `P[int], P[str]` and has a `get` for each | `type Two does not satisfy P (its get is picked by the target type…)`. Call `Two().get[int]()` |

#### Which protocols a type has

- A type lists every protocol itself. A protocol that builds on another one needs that parent in the list too, except `Eq`
  and `Stringable`: a listed protocol that builds on one of them brings it.
- **Four std protocols need no method.** A type that lists `Eq`, `Stringable`, `Hashable` or `Comparable` and writes no method
  of it gets it from its fields or payloads, and each of them must have the protocol too. A method that you write wins.
- `print` and `"{x}"` work for every type, listed or not.
- A built-in type satisfies only the std protocols that its declaration lists, and has their methods. It never satisfies a
  protocol of yours: `a built-in type satisfies only the std protocols it lists`.
- A generic `struct Box[T](P)` satisfies `Comparable`, `Eq`, `Hashable` and `Stringable` for `Box[X]` only when `X`
  does. With an `eq` of its own it is `Eq` for every `X` that meets the `where` of that `eq`. An own `str` does the same for
  `Stringable`.

**Where the std protocols live.** A bound, a list or a type names a std protocol after an import. Without it:
`unknown name 'Add'`. Operators and `for` need no import. `Any` and `Error` are global.

| Module | Protocols |
|---|---|
| `std.ops` | `Add`, `Sub`, `Mul`, `Div`, `Mod`, `Neg`, `BitAnd`, `BitOr`, `BitXor`, `Shl`, `Shr`, `Arithmetic`, `Num`, `Index`, `IndexSet`, `Slice`, `Contains` |
| `std.cmp` | `Eq`, `Comparable`, `Hashable` |
| `std.iter` | `Iterator`, `Iterable` |
| `std.collections` | `Sized`, `Collection` |
| `std.string` | `Stringable` |
| `std.path` | `PathLike` |
| `std.binary` | `BytesLike` |
| `std.convert` | `From`, `TryFrom`, `Into`, `TryInto` |

`iter.Iterator[T]` works after `import std.iter as iter`. `chezzi docs std.ops` prints the signatures.

#### Protocol parameter names

A call through a protocol passes named arguments by the names of the protocol. So a method must use the same names in the
same positions:

```chezzi
protocol Rep {
    fn replace(self, old: str, new: str) -> str
}

struct Doc(Rep) {
    text: str
    fn replace(self, old: str, new: str) -> str {
        return self.text.replace(old, new)
    }
}
```

With `replace(self, new: str, old: str)` this is `'Doc' lists Rep but does not satisfy it (method 'replace' parameter 1 is
named 'new', but Rep declares 'old')`.

- **The names of the std protocols:** `other` for `compare` and the operator methods, `k` for `index`, `k` and `v` for
  `set_index`, `r` for `slice`, `item` for `contains`. So `fn compare(self, o: P) -> int` does not fit.
- A method with a wrong name is no hook, and the error says why: `cannot index into V (method 'index' parameter 1 is named
  'i', but Index declares 'k')`, `cannot apply + to W and W (method 'add' parameter 1 is named 'o', but Add declares
  'other')`.
- The operand of `eq` may have any name.
- A direct call `"ab".replace(old="a", new="c")` uses the names of the declaration too.

#### `Self` in a struct or enum

`Self` is a keyword for the enclosing type with its own type arguments. No variable, field, variant or type can have the
name.

```chezzi
struct Node[T] {
    v: T
    next: Self?                                   # Node[T]?
    fn dup(self) -> Self {
        return Self(self.v, self.next)
    }
}
```

- It is legal in field types, enum payloads (`Cons(T, Self)`), signatures, bodies and a `fn` inside a method. `Self(...)`,
  `Self.m()` and `Self.Variant` are values.
- A `-> Self` method that returns another type is a type error.
- Outside the declaration it is `unknown type 'Self'`.

### Ordering: `Comparable`

`< <= > >=` call `compare`, which returns a negative number, zero or a positive number for less, equal or greater. They work
in a body with `[T: Comparable]` too.

```chezzi
import Comparable, max from std.cmp

struct Point(Comparable) {
    x: int
    y: int
    fn compare(self, other: Point) -> int {
        return (self.x + self.y) - (other.x + other.y)
    }
}

print(Point(1, 1) < Point(5, 5))         # true
print(max(Point(1, 2), Point(3, 1)).x)   # 3
```

| Type | Order |
|---|---|
| `int`, `float`, `bool`, `str`, `bytes`, `bytearray` | built in; `false < true` |
| a tuple, `List[T]` | by the first element that differs, and a shorter prefix comes first; every element type must be `Comparable` |
| a struct that lists `Comparable` with no `compare` | by the first field that differs; a field that is not `Comparable` is an error at that field |
| an enum that lists `Comparable` with no `compare` | by the place of the variant in the declaration, then by the first payload that differs (Rust's derived order); a payload that is not `Comparable` is an error at that variant |
| `T?`, `T!E`, `Map`, `Set` | none: `a < b` is `cannot compare int? and int?`, `xs.sort()` is `type int? does not satisfy Comparable` |

- So `(1, 2) < (1, 3)` is `true`, and a tuple works as the key of `sort_by_key`.
- `Comparable` has the parent `Eq` and brings it, so `struct V(Comparable)` has `==` too. `==` does not use `compare`: without an `eq`
  it still compares the fields.
- A struct or enum that writes `eq` and lists `Comparable` must write `compare` too. That the two agree is your job; the checker
  cannot see it.
- With a `NaN` the operators are `false`, while `sort`, `min`, `max` and `compare` use one [total
  order](../spec/03-semantics-and-conversions.md#floats).

### Equality: `Eq`

A struct or enum has `==` and `!=` when it lists `Eq`, or `Hashable` or `Comparable`, which bring it. They compare two values
field by field, or with the `eq(self, other: Self) -> bool` that the type writes.

```chezzi
import Eq from std.cmp

struct Ver(Eq) {
    maj: int
    pre: str
    fn eq(self, other: Ver) -> bool {
        return self.maj == other.maj
    }
}

print(Ver(1, "alpha") == Ver(1, "beta"))         # true
print(Ver(1, "alpha") != Ver(1, "beta"))         # false
```

- For a `struct P` that lists none of them, `P(1) == P(1)` is a compile error: ``cannot compare P and P for equality — P does
  not list Eq; add it: `struct P(Eq)` ``. The same holds for `in`, `contains`, `[p] == [q]` and a field of a type that lists `Eq`.
- **`x == None` needs no `Eq`:** it only asks if a value is there. This holds for a `T?` with an unbounded `T` too.
- With the hook, `a.eq(b)` is `a == b`.
- Two values of different struct or enum types (behind an `Any`) are unequal, and no `eq` runs.
- One `eq` of an enum answers for all variants, also for `Shape.Circle == Shape.Square`.
- Your `eq` also decides `in`, `contains`, `index_of`, `dedup`, `unique`, set operations, a `Map` or `Set` key (with a
  `hash`), and the `==` of a container, a struct or an enum that holds the value.

**Only the exact parameter and return types make the hook.** An `eq` with no operand, an operand of another type, a type
parameter of its own, or a return other than `bool` is an ordinary method. With `Eq` in the list it is an error: `'A' lists Eq
but does not satisfy it (method 'eq' has the wrong signature)`. Next to a listed `Hashable` or `Comparable` it is legal, and
`==` compares the fields. A bound always uses the equality of the protocol:

```chezzi
import Eq, Hashable from std.cmp

struct Key(Hashable) {
    n: int
    fn hash(self) -> int { return self.n }
    fn eq[U](self, o: U) -> bool {            # an ordinary method
        return true
    }
}

fn eqm[T: Eq](a: T, b: T) -> bool {
    return a.eq(b)
}

print(Key(1).eq(Key(2)))                     # true:  the ordinary method
print(Key(1) == Key(2))                      # false: the fields
print(eqm(Key(1), Key(2)))                   # false: the equality of the protocol
```

#### What has `Eq`

`[T: Eq]` accepts every type that `==` works on: the scalars, `bytes`, tuples, `List`, `Map`, `Set`, `T?`, `T!E`,
each struct and enum that lists it, functions, protocol values, and the handles `Channel`, `Shared`, `RwShared`, `Atomic` and `ptr`.

- A handle is equal only to itself. It stays the same one after a `spawn`, a send or a store.
- A function is equal to itself: `P.mk == P.mk`, `T.get == T.get`, `math.sqrt == math.sqrt`, `json.decode[int] ==
  json.decode[int]`, in every module and task. Two calls that each make a nested `fn` give two functions, and two closures
  are never equal, also with equal captures.
- A native, builtin or `extern` function is an ordinary value: `g := math.sqrt; spawn g(9.0)`, `ex.submit(time.now_ms)`.
- A protocol value uses the `eq` of the value inside. A value whose type does not list `Eq` is compared by its fields there: `x: Any = P(1)`
  has `x == x`. A protocol value satisfies `Stringable` too, but no other protocol that it does not
  build on: `type Sz does not satisfy Hashable`.
- An `eq` with a `where` that the instantiation fails takes `Eq` away, also when it is reached through an element or a field
  ([conditional methods](06-generics.md#conditional-methods-and-conformance)).

**A generic body that compares its type parameter needs the bound `Eq`.** Otherwise:

```text
cannot compare T and T for equality — T is not bounded by Eq (add an `Eq` bound to T: `[T: Eq]`, or `where T: Eq` on a fn)
```

- This includes `in`, `contains`, `index_of`, `dedup` and `unique` on a `List[T]`, and `a == 1`. A `T` that is never compared
  needs no bound.
- A `Map` key or `Set` element of type `T` needs `[T: Hashable]`, also in a type that you only write down.
- `Comparable` and `Hashable` include `Eq`. An extra `+ Eq` is legal.
- A type that contains itself with ever larger arguments, such as `struct G[T] { next: G[List[T]]? }`, has no `Eq`, and
  neither has a type nested deeper than 10 000: `G[int] grows without bound or nests too deeply …`.

#### Limits of a user `eq`

- **`hash` and `eq` must agree.** A `Map` or `Set` compares only keys with the same hash. `eq` may read fewer fields than the
  struct has, but `hash` may read only fields that `eq` reads. Chezzi does not check this.
- **`eq` must be reflexive** (`x == x`). A container looks at identity first, so `[x] == [x]` is `true` even when `eq`
  always answers `false`, but `x == x` is `false`. A `Map` or `Set` keeps a [copy of the
  key](08-protocol-hooks.md#hashing-hashable), so with such an `eq` it never finds `x` again.
- **`eq` must not change the container that is being searched.** The search starts again after a change, and never ends if
  `eq` changes it each time.
- **`Atomic[T].cas` never calls a user `eq`;** it compares fields. So a payload that contains a type with its own `eq` is an
  error: use `Shared[T]`. A generic payload needs a bound from `std.concurrency`:
  `fn mk[T: StructuralEq](v: T) -> Atomic[T]`. See [concurrency](../concurrency/01-model.md).
- **`Any` can give `eq` an operand of another instantiation.** With `a: Any = Box(1)` and `b: Any = Box("x")`, `a == b` runs
  the `eq` of `Box`, and its body faults on `int` and `str`. `recover` catches the fault.
- **`match` never calls `eq`.** A literal pattern is an `int`, `float`, `str` or `bool` (`-0.0` matches `0.0`). A struct or
  enum pattern matches by variant and binds fields.

#### Comparing two types that can never be equal

`==` between such types is a compile error: `1 == "a"` is `cannot compare int and str for equality`. `Box[int] == Box[str]`,
two different structs and `Channel[int] == Channel[str]` are errors too. (Python answers `False`.) For an answer at run
time, make one side an `Any`: `u: Any = a`, then `u == b`.

Legal, also inside containers, tuples, carriers, generic structs and handles:

| Pair | Example |
|---|---|
| `int` and `float`, with exact comparison (`<` too), also above 2^53 | `1 == 1.0`, `[1.0] == [1]` |
| `bytes` and `bytearray` with the same content | `b"a" == ba` |
| a protocol value and a type that satisfies it | `sh == Sq(1)`, `List[Error]` and `List[MyErr]` |
| two protocol values, of any protocols | `Shape` and `Error`, `Container[T]` and `Container[int]` |
| a type parameter and anything, if it has the bound `Eq` | `a == 1`, `xs == [1]` for a `List[T]` |
| two handles that can be the same one; needs no bound | `Channel[T]` and `Channel[int]` |

A type that does not satisfy the protocol is still an error: `Shape` and `str`, `List[Shape]` and `List[str]`. A bound to one
scalar fixes the type: with `where T: str`, `a == 1` is an error.

### Arithmetic operators

| Operator | Protocol | Method |
|---|---|---|
| `+ - * / %` | `Add`, `Sub`, `Mul`, `Div`, `Mod` | `add`, `sub`, `mul`, `div`, `mod`, each `(self, other: Self) -> Self` |
| unary `-` | `Neg` | `neg(self) -> Self` |

`int` and `float` satisfy all six.

```chezzi
import Add, Neg from std.ops

struct Vec2(Add, Neg) {
    x: int
    y: int
    fn add(self, other: Vec2) -> Vec2: Vec2(self.x + other.x, self.y + other.y)
    fn neg(self) -> Vec2: Vec2(-self.x, -self.y)
}

print(Vec2(1, 2) + Vec2(3, 4))       # Vec2(x=4, y=6)
print(-Vec2(1, 2))                   # Vec2(x=-1, y=-2)
```

### Protocol embedding (super-protocols)

A protocol names the protocols that it builds on, its **parents**, in its header. A type satisfies it when it satisfies every
parent, and their parents, and has every method of its own.

```chezzi
protocol Named {
    fn name(self) -> str
}

protocol Person(Named) {             # Named is the parent
    fn age(self) -> int
}

struct User(Person, Named) {         # lists both
    n: str
    fn name(self) -> str { return self.n }
    fn age(self) -> int { return 30 }
}

fn only_named(n: Named) -> str { return n.name() }
fn show(p: Person) -> str {
    return p.name() + " " + only_named(p)    # a method of the parent; a Person is a Named
}
print(show(User("Ann")))             # Ann Ann
```

- **Listing a protocol does not list its parents.** `struct User(Person)` is `'User' lists Person, which needs Named: list
  (Named)`. One exception: a type that lists `Hashable` or `Comparable` need not list `Eq`.
- **A bundle** has parents and no method: `protocol Arithmetic(Add, Sub, Mul, Div)`. It cannot be listed (`Arithmetic is a
  bundle; list its parts: (Add, Sub, Mul, Div)`). A type that lists the parts meets `[T: Arithmetic]`.
- **`Num`** is the bundle `(Arithmetic, Mod, Neg, Comparable)`, and only `int` and `float` satisfy it. A `[T: Num]` body has
  `+ - * / %`, unary `-`, the comparisons and `==` on two `T`s. `x + 1` is `cannot apply + to T and int`.
- Everything of a parent works through a protocol value and a bound: its methods, `in` for `Contains`, `x[k]` and `x[a..b]`
  for `Index`, `IndexSet` and `Slice`, unary `-` for `Neg`.
- A type that fails a parent is reported under the protocol that you asked for: ``type N does not satisfy Ord2 (N does not
  list Comparable; add it: `struct N(Comparable)`)``.
- The parents are checked for each instantiation: an `S[Tag]` whose `next` needs `T: Comparable` does not fit a protocol
  with the parent `Iterator[int]`.
- A type argument of a parent names a real type or the protocol's own parameter: `protocol Bag[T](Contains[T])`,
  `(Contains[List[T]])`. Type arguments must match exactly: a `Container[str]` is never a `Container[int]`.

Errors in a declaration:

| Declaration | Error |
|---|---|
| a protocol name in the body | ``a protocol body holds only `fn` signatures; name the protocols it builds on in its header`` |
| an own method with the name of a parent's method | `method 'a' conflicts with embedded protocol requirement` |
| two parents that require one name with different signatures (the same signature is fine) | `conflicting signature for method 'a' from embedded protocols` |
| a protocol that is its own parent | `cyclic protocol embedding involving 'A'` |

**A method with its own type parameter cannot satisfy a requirement:** `method 'a' is generic and cannot witness a protocol
requirement`. Put the parameter on the protocol, `protocol Show[U] { fn show(self) -> U }`. A bound `[T: Show[U], U]` finds
`U` from the type.

<a id="object-safety"></a>
**Object safety: `Self` in a parameter.** Two values of one protocol can hold different types. So a method that takes a
`Self` does not work on protocol values. For `protocol V(Add)` and `a: V`, `b: V`:

- `a.add(b)` is `method 'add' is not callable through the protocol value V`, and `a + b` is `cannot apply + to V and V`. The
  same holds for every binary operator and `<`. `==` works.
- `sum2(a, b)` with `fn sum2[T: V](a: T, b: T)` is `cannot use the protocol value V as type parameter 'T'`.

Use a type parameter for one concrete type: `fn plus[T: V](a: T, b: T) -> T: a + b`. A protocol value can still go where its
protocol or a parent is expected, and a method that only **returns** `Self` works, such as unary `-`.

### Indexing, slicing and membership

| Syntax | Protocol | Method |
|---|---|---|
| `obj[k]` | `Index[K, V]` | `index(self, k: K) -> V` |
| `obj[k] = v` | `IndexSet[K, V]`, with the parent `Index[K, V]` | `set_index(self, k: K, v: V)` |
| `obj[a..b]` | `Slice[R]` | `slice(self, r: Range) -> R` |
| `x in obj` | `Contains[Item]` | `contains(self, item: Item) -> bool` |

```chezzi
import Contains, Index, IndexSet, Slice from std.ops

struct Ring(Index[int, int], IndexSet[int, int], Slice[List[int]], Contains[int]) {
    data: List[int]
    fn index(self, k: int) -> int: self.data[k % self.data.len()]
    fn set_index(self, k: int, v: int) {
        self.data[k % self.data.len()] = v
    }
    fn slice(self, r: Range) -> List[int]: self.data[r]
    fn contains(self, item: int) -> bool: item in self.data
}

r := Ring([10, 20, 30])
print(r[3])            # 10
r[1] = 99
r[1] += 1              # index, then set_index
print(r[0..2])         # [10, 100]
print(30 in r)         # true

fn first[C: Index[int, V], V](c: C) -> V {   # takes a List or a Ring, and finds V
    return c[0]
}
```

- **`IndexSet` needs `Index` with the same type arguments**, also when you never read: `Index[int, str], IndexSet[int, int]`
  is `'S' lists IndexSet, which needs Index[int, int]: list (Index[int, int])`. With `V` = `int?` you store `?3`.
- With `Index` alone the type is read-only: `cannot index-assign into S`.
- `List`, `Map` and `bytearray` satisfy `Index` and `IndexSet`; `str` and `bytes` satisfy `Index` but
  not `IndexSet`. `List`, `str`, `bytes` and `bytearray` satisfy `Slice`.
- Built-in `in`: an element of a `List` or `Set`, a key of a `Map`, a substring of a `str`, a byte or a subsequence of
  `bytes` and `bytearray`.
