## 7b. Generics & protocols

This chapter covers generics and type aliases. [Protocols](07-protocols.md) and [operator hooks](08-protocol-hooks.md) follow.

**A generic function** has type parameters in `[…]` after its name. A **bound** names a protocol that the type must satisfy:

```chezzi
import Comparable from std.cmp

fn first[T](a: T, b: T) -> T {        # no bound: any type
    return a
}

fn max[T: Comparable](a: T, b: T) -> T {
    if a < b {
        return b
    }
    return a
}

print(max(3, 7))                     # 7
print(max("apple", "banana"))        # banana
```

- **Type arguments** come from the call, or you write all of them: `id[int](42)`, `Pair[int, str](1, "one")`. For a generic
  enum they go on the type, not on the variant: `Box[int].Full(9)`.
- **Import a std protocol before you name it in a bound** (`Any` and `Error` are global). The [table of
  modules](07-protocols.md#protocols) says from where. An operator needs no import: `a < b` works on a type that lists
  `Comparable`, also in a program that does not name it.
- **Several bounds** take a `+`: `fn fma[T: Add + Mul](a: T, b: T, c: T)`.
- **A `where` clause** after the return type says the same as a bound in the brackets. Commas separate the entries:

```chezzi fragment
fn max[T](a: T, b: T) -> T where T: Comparable { ... }     # the same as `fn max[T: Comparable]`
fn combine[A, B](a: A, b: B) where A: Add + Mul, B: Comparable { ... }
```

- Each entry needs a bound: `where T:` and `where T, U: Eq` are ``a `where` entry needs a bound (`where T: Proto`)``. It names
  a type parameter of the function, or of the enclosing type (next section). Another name is
  `unknown type parameter 'Q' in where-clause`.
- **Types are erased at run time.** A `Pair[int, str]` is an ordinary struct value there.

### Where `T` comes from

The rules are the same in every position: an argument, an annotated variable, a `return`, an argument of `print`.

1. **The arguments of the call come first.** When two of them disagree, it is an error, also if the result goes to an `Any`.
   For `fn pick[T](a: T, b: T) -> T`, `y: Any = pick(5, 1.5)` is `argument to 'pick' has type float, expected int`.
2. **The expected type fills only a `T` that the arguments leave open**, and only with a concrete type:
   `ys: List[int] = tag([])`, and `oc(empty())` for `fn oc(v: Counter)`. A protocol never fills `T`, and `Any` and `Any?` are
   protocols too. So `print(ident)` is `'ident' is generic and T is not determined here`, and `oa(empty())` for
   `fn oa(v: Any)` is `cannot infer type parameter T for 'empty'`. A concrete type that contains a protocol does fill it:
   `g: Bag[Named] = Bag([A()])` gives `T := Named`.
3. **A closure parameter takes `T` from the other arguments:** `print(apply(1, fn(a): a + 1))` prints `2`.
4. **A parameter of a protocol type takes `T` from the protocol list of the argument**, as a bound does:

```chezzi
protocol P[T] {
    fn get(self) -> T
}
struct S(P[int]) {
    x: int
    fn get(self) -> int { return self.x }
}
fn f[T](p: P[T]) -> T { return p.get() }
fn g[X: P[T], T](p: X) -> T { return p.get() }

print(f(S(1)) + g(S(2)))      # 3: T is int in both
```

- Rule 4 also holds for a field `p: P[T]`, an enum payload, a `List[P[T]]`, a pack `...p: P[T]`, the result of a closure
  `fn() -> P[T]`, and a literal at any depth (`Bx(Bx(S(1)))` for `Bx[Bx[P[T]]]`). Two arguments or elements may have
  different types when both list `P[int]`.
- A type that lists `P[int]` and `P[str]` gives no `T`: `type Two does not satisfy P in one way (Two lists P[int], P[str])`.
  Another argument may fix it (`f(Two(), 1)` for `f[T](p: P[T], x: T)`). If not, annotate the value (`p: P[int] = Two()`) or
  write the type arguments (`f[int](Two())`).

### Conditional methods and conformance

A `where` on a method may name a type parameter of the enclosing struct or enum. You can then call the method only when the type
argument satisfies the bound. `List[T].sort` and `sum` work in the same way.

```chezzi fragment
import Comparable from std.cmp

struct Box[T] {
    val: T
    fn max2(self, other: T) -> T where T: Comparable {
        if self.val < other {        # the body may use the bound
            return other
        }
        return self.val
    }
}

print(Box(5).max2(9))                # 9
Box(Tag(1)).max2(Tag(2))             # error: type Tag does not satisfy Comparable
```

The bound holds for a static method too: `fn of(x: T) -> Box[T] where T: Comparable` rejects `Box.of(q)` when the type of `q`
is not `Comparable`.

**A type satisfies a protocol only where the bound of the method holds.** When `struct Box[T](Comparable)` has a
`compare(self, other: Self) -> int where T: Comparable`, `Box[int]` is `Comparable` and `Box[Tag]` is not. This holds for
operators, bounds and parameters of a protocol type. For `Comparable`, `Eq` and `Hashable` it needs no `where`: `Box[X]`
satisfies them only when `X` does.

**An operator never uses another way when the bound fails.** It is an error that names the bound:

```chezzi fragment
struct Box[T](Iterator[int], Iterable[str]) {
    v: T
    fn next(self) -> int? { return None }
    fn iter(self) -> Iterator[str] where T: Comparable { return ["a"].iter() }
}

for q in Box(Tag(1)) {}      # error: cannot iterate over Box[Tag] (method 'iter' requires Tag: Comparable)
                             # the loop does not use `next`
```

- This holds for `for`, comprehensions, `from_iter`, `x[k]`, `x[k] = v`, `x[a..b]`, `in`, the arithmetic
  operators, unary `-`, and `Map` keys and `Set` elements (a `hash` with a bound).
- **`print` is the exception.** It takes every value, so it runs a `str` whose bound fails. If the body then uses the bound
  (`<` on two `Tag`s), that is a fault at run time.

**A method is a hook for every type argument or for none.** A signature that fits only one type argument makes an ordinary
method, without a warning, and the operator gives its ordinary error:

| In `struct Box[T]` | Use | Error |
|---|---|---|
| `fn hash(self) -> T` | `Set[Box[int]]` | `Set element type must implement Hashable (…), found Box[int]` |
| `fn compare(self, other: Box[int]) -> int` | `Box(1) < Box(2)` | `cannot compare Box[int] and Box[int]` |

If the type lists the protocol, the error is at the list. Write a signature that fits every `T` (`other: Self`, `-> int`) and
put the limit in a `where`.

**`==` follows the bound of `eq`.** With `fn eq(self, other: Self) -> bool where T: Comparable`, `Box(1) == Box(2)` works, and
two `Box[Tag]` are ``cannot compare Box[Tag] and Box[Tag] for equality — Box[Tag]'s `eq` requires Tag: Comparable``. The same
reason ends the error at every other place that needs `==`:

- `!=`, and `==` on a list, tuple, map, struct, `T?` or `T!E` that contains a `Box[Tag]`
- `x in xs`, `contains`, `index_of`, `dedup`, `unique`, a `Map` key and a `Set` element
- a slot of a protocol type (a variable, a field, an element, the value in a `T?` or `T!E`, a `return`): `a: Tagged = Box(Tag(1))`
  is `cannot assign Box[Tag] to variable of type Tagged — …`

In a generic function, repeat the bound: `fn wrap[T: Comparable](x: Box[T]) -> Tagged` compiles.

### Generic structs

Fields and methods may use the type parameters. The type arguments come from the constructor call or from an annotation:

```chezzi
struct Pair[A, B] {
    first: A
    second: B
    fn left(self) -> A {
        return self.first
    }
    fn map_left[U](self, f: fn(A) -> U) -> U {   # its own type parameter, from the call
        return f(self.first)
    }
}

p := Pair(42, "hi")              # Pair[int, str]
print(p.left())                  # 42
q: Pair[str, int] = Pair("k", 9)
print(p.map_left(fn(x: int) -> str: "n{x}"))    # n42
```

- A type parameter of a method may not have the name of one of the struct.
- **An annotation can make a type argument wider** when every constructor argument fits: `b: Box[Named] = Box(A())` is a
  `Box[Named]`. A value that exists already keeps its type: with `zs: List[A]`, `b: Bag[Named] = Bag(zs)` is
  `cannot assign Bag[A] to variable of type Bag[Named]`.

### Type aliases

`type Name = <type>` gives a type a second name. The two are the same type. It may name a scalar, a collection, a struct, an
enum or another alias.

```chezzi
type UserId = int
type Scores = Map[str, int]
uid: UserId = 7        # an int
```

**An alias of a struct or an enum works everywhere the type does**: in a constructor, a static call, a pattern.

```chezzi
enum E {
    A(int)
    B
}
struct P {
    x: int
    fn zero() -> P {
        return P(0)
    }
}
type F = E
type Q = P

match F.A(5) {
    F.A(n): print(n)
    F.B: print("b")
}
print(Q(1), Q.zero())
```

- **An imported alias works in the same way**: after `import F from m` (also with `as`), as `m.F.A(1)` and in the pattern
  `m.F.A(n)`, and through a local alias `type R = m.P`. All of them name the original type, so `Q(1) == R(1)` is legal.
- **An alias with type arguments keeps them.** For `type IB = Box[int]`, `IB.of("x")` is a type error, and `IB[str]("a")` is
  `type alias 'IB' already fixes its type arguments; write the aliased type to pass your own`.
- **An alias of a scalar or a collection calls the constructor of that type:** for `type M = int`, `M()` is `int()`; for
  `type L = List[int]`, `L()` is `List[int]()`.
- An alias hides a built-in type of its name (after `type Bytes = Set[int]`, `Bytes()` makes a set), but not a built-in
  function: after `type print = int`, `print(1)` still prints.
- **An alias of a protocol** may be a bound: `type N = Named`, then `fn show[T: N]`, also after `import N from m`. With type
  arguments it may not (`type IntBag = Bag[int]`): write `T: Bag[int]`. It has no constructor.
- An alias that names itself is `recursive type alias 'A'`.

**For a distinct type, use a struct with one field.** There is no `newtype` keyword. The type has an operator when it lists
the protocol and writes the method:

```chezzi
import Add from std.ops

struct Meters(Add) {
    v: float
    fn add(self, other: Meters) -> Meters {
        return Meters(self.v + other.v)
    }
}

print((Meters(1.0) + Meters(2.5)).v)     # 3.5
```
