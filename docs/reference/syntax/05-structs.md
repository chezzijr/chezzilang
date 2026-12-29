## 7. Structs

```chezzi
import std.math

struct Point {
    x: int
    y: int

    fn dist(self) -> float {           # a method: the first parameter is `self`
        return math.sqrt((self.x*self.x + self.y*self.y).to_float())
    }
}

p := Point(3, 4)        # the constructor takes the fields in order
print(p.x)              # 3
print(p.dist())         # 5.0
```

- `struct`, `enum`, `protocol` and `type` are legal only at the top level: `struct must be a top-level declaration` (Python
  allows a `class` inside a function).
- There is no inheritance. Put one struct in a field of another.
- **A field may have the type `Self`**, the enclosing struct with its own type parameters: in `struct Node[T]`, a field
  `next: Self?` is a `Node[T]?`. Outside the declaration, `Self` is `unknown type 'Self'` ([more](07-protocols.md#protocols)).
- **Attributes** go on the lines above the declaration, as for a `fn`: `@rename_all("camelCase")` sets the wire names for
  `std.codec`. The type, each field and each variant have their own. An attribute is a macro, so import its name, or it is an
  `unknown macro`. See [attributes](16-macros.md#attributes).

### The protocol list

The list after the name and type parameters says which protocols the type satisfies: `struct Sq(Shape)`,
`struct Box[T](Comparable, m.Tagged)`, `struct Rat(From[int], From[str])`. An `enum` takes one too. **A type satisfies a
protocol only when it lists it** (in Go, matching methods are enough). A trailing comma is allowed.

The type must write the own methods of each listed protocol, with the same signature. (A struct may leave out those of
`Comparable` and `Hashable`: it gets them from its fields.)

```chezzi fragment
import Stringable from std.string

struct P(Stringable) {
    x: int
    fn str(self, pad: int) -> str {   # error at `Stringable`: 'P' lists Stringable but does not satisfy
        return "p"                    # it (method 'str' has the wrong signature): Stringable needs
    }                                 # `fn str(self) -> str`
}
```

| Wrong entry | Error at the entry |
|---|---|
| `struct S(Pt)`, `struct S(int)`: a type | `'Pt' is a type, not a protocol: 'S' can list only protocols` |
| an unknown name | `unknown protocol 'Foo' in the protocol list of 'S'` |
| `From` for `From[int]` | ``'S' lists From with no type arguments, but From takes 1 (`From[..]`)`` |
| a parent is missing, for `protocol Greeter(Named)` | `'G' lists Greeter, which needs Named: list (Named)` |
| a bundle | `'W' lists Arithmetic, but Arithmetic is a bundle; list its parts: (Add, Sub, Mul, Div)` |
| `struct S()` | ``a protocol list needs at least one protocol; drop the `()` to list none`` |

- Listing `Greeter` does not list its parent `Named`. A type that lists the parts of a bundle satisfies the bundle.
- A method may have a `where` bound of its own. `struct Box[T](Comparable)` with
  `fn compare(self, other: Box[T]) -> int where T: Comparable` is legal, and `Box[X]` is `Comparable` only when `X` is
  ([conditional methods](06-generics.md#conditional-methods-and-conformance)).
- **`Eq` and `Stringable` are free:** without a list, every struct and enum has `==` by fields and a default display. An
  `eq(self, other: Self) -> bool` or a `str(self) -> str` that you write replaces it, listed or not. If you list one, write it.

### A struct is a reference

`q := p` gives the same object a second name (in Go it is a copy). A write through one name is visible through the other, and
a function can change a struct that you pass to it. The same holds for a struct in a `List` or as a `Map` value.

```chezzi fragment
q := p
q.x = 99
print(p.x)              # 99
```

- Only a `Map` key and a `Set` element are stored as a copy ([hashing](08-protocol-hooks.md#hashing-hashable)).
- A task gets the struct itself ([what crosses a task
  boundary](../concurrency/05-blocking-tasks.md#7-what-crosses-a-task-boundary)).

**A struct has a `copy()` only when you write one**, because you decide if it is shallow or deep. Without it, every use is
`type P has no method 'copy'`, also for a struct of the standard library. `List`, `Map` and `Set` have a shallow `copy()`.

```chezzi
struct P {
    x: int
    tag: str = "none"

    fn copy(self) -> P {
        return P(self.x, self.tag)
    }
}

p := P(1, "hi")
q := p.copy()
q.x = 99
print(p, q)               # P(x=1, tag='hi') P(x=99, tag='hi')
```

### Methods that a type has without writing them

A type also has the methods of the std protocols that it satisfies: `(5).str()` is `"5"`, `P(1).eq(P(1))` is `true`.

- These are `str`, `eq`, `hash`, `compare`, the operator methods (`add`, `neg`, `index`, `set_index`, `slice`, `contains`, …),
  `iter`, `as_path` (`PathLike`) and `as_bytes` (`BytesLike`).
- Every struct and enum has `str` and `eq`. `hash()` and `compare()` exist only on a type that lists `Hashable` or
  `Comparable`. A struct that lists one and writes no method gets it from its fields.
- A built-in type has the methods in [this table](../spec/03-semantics-and-conversions.md#built-in-types-have-the-protocol-methods),
  and never satisfies a protocol of yours.
- With a data field `str: int`, `p.str` reads the field and `p.str()` still calls the method. A field that holds a function
  wins: `p.str()` calls that function.
- Such a method is not a value: `P.str` is `'str' is an intrinsic method of 'P' -- an intrinsic method is not a value`. Write
  `fn(x): x.str()`.

### A method as a value

`p.dist` without a call is an error: `type Point has no field 'dist' ('dist' is a method — a bound method is not a value: …)`.
Write one of these:

- `d := Point.dist`: a function that takes the receiver first, `d(p)` or `d(self=p)`. A static method works too: `Point.origin`.
- `f := fn(): p.dist()`.

A field that holds a function is a value: with `f: fn(int) -> int`, both `s.f(3)` and `g := s.f` work. See [path
values](04-function-values-and-control-flow.md#function-values).

### 7a. Static (associated) methods — the "no self ⇒ static" rule

| First parameter | Kind | Call |
|---|---|---|
| `self` | instance method | `value.method(args)`, or through the type: `P.get(p)`, `Bx[int].put[str](b, "s")`, `E.tag(e)` |
| another name, or none | static method | `Type.method(args)` |

- The wrong form is an error: `p.mk()` is ``'mk' is a static method of 'P'; call it as `P.mk(...)` ``, and `P.get()` is
  `'get' expects 1 argument(s), got 0`.
- A method of a built-in type has no call through the type: `str.upper()` is an error that says `call it on a value`.

**`Type(...)` only sets the fields.** Put a constructor with logic in a static method. It can have a name, and it can return a
`T!E` or a `T?`:

```chezzi
struct Email {
    addr: str

    fn parse(s: str) -> Email!str {   # static: the first parameter is not `self`
        if "@" in s {
            return ?Email(s)
        }
        return !"missing @"
    }
}

match Email.parse("a@b") {
    ?e: print(e.addr)
    !m: print(m)
}
```

- Name the usual one `new`: `Path.new("/a/b")`. A module function with the name of the type is an error, because a module binds
  each name once: `fn Path` after `struct Path` is `type 'Path' is already defined`. A nested function of that name hides the
  struct only in its own scope.
- **An enum has static methods too**, for example `from_str(s) -> Color?`. One may not have the name of a variant:
  `'Red' is already a variant of enum 'C'`.
- **A type declares each method name once:** `method 'show' is already defined`. The exception is a method that a listed
  protocol with type arguments [keys](08-protocol-hooks.md#a-parameterized-protocol-keys-overloads): with
  `struct Rat(From[int], From[str])`, a `from` for each source type. `Rat.from(3)` picks by the argument, `Rat.from[str]("1/3")`
  by name. `try_from`, `into` and `try_into` work in the same way: see
  [conversions](../spec/03-semantics-and-conversions.md#from-and-tryfrom-a-conversion-on-the-target).

**Type arguments go where the parameter is declared**, on the type or on the member:

```chezzi
struct Box[T] {
    val: T
    fn none() -> Box[T]? {
        return None
    }
    fn make[U](x: U) -> Box[U] {      # the member declares its own [U]
        return Box(x)
    }
}

n := Box[int].none()                  # T = int
a := Box[int].make(5)                 # U comes from the argument: Box[int]
b := Box[int].make[str]("hi")         # both: Box[str]
c := Box.make[str]("hi")
```

- Several parameters take commas: `Pair[K, V].empty()`, and on an instance method `pair.first[int, str](1, "x")`.
- A type of another module works too: `shapes.Tree[int].Leaf(9)`, `shapes.Box[int].make[str]("hi")`, `shapes.Pair[int, str].X`.
- A method may not reuse the name of a type parameter of its type: `fn make[T]` in `Box[T]` is
  `method type parameter 'T' shadows the struct's type parameter 'T'`.
- `[X]` on a member with no type parameters is an error: `xs.len[int]()` is `method 'len' takes no type argument(s)`. The
  exception is a method that a protocol keys, where `[X]` names the key: `Rat.from[int](3)`, `r.into[float]()`.

#### Static protocol requirements — calling `T.method(...)` through a bound

A protocol may require a static method. A generic function can then call it on its type parameter, and so make a `T` that
nobody gave it:

```chezzi
protocol Default {
    fn default() -> Self          # no `self`: a static requirement
}

struct Counter(Default) {
    n: int
    fn default() -> Counter {
        return Counter(7)
    }
}

fn reset[T: Default](old: T) -> T {
    return T.default()            # runs the method of the real type
}

print(reset(Counter(1)).n)        # 7
```

- A static method satisfies only a static requirement, and an instance method only an instance requirement.
- It works for a struct and an enum, in one module or across modules, for a type parameter of a function or of a member
  (`h.make(x)`, `Holder.build(x)`), and in a closure, a nested `fn`, a `defer`, a `spawn` and a `parallel`.
- `T` comes from an argument, from type arguments (`empty[Counter]()`) or from an annotation (`c: Counter = empty()`). One
  generic may pass its own `T` to another, also with recursion.
- `From[S]` and `TryFrom[S]` work too, also with `int` and `float` (`int.from(x: bool)`, `int.try_from(x: str)`):

```chezzi
import From from std.convert

fn make[T: From[int]](seed: T, n: int) -> T {
    return T.from(n)
}
```

**What does not work** (the error names what to write):

| Case | Why | Write instead |
|---|---|---|
| `T` belongs to the enclosing type: `T.default()` in a method of `struct Bx[T: Default]` | a `Bx` value does not know its `T` at run time | declare the parameter on the member: `fn fresh[T: Default](self, …)` |
| the function as a value: `g := reset`, `reset[Counter]` without a call, an argument of `map` | a function value does not know its `T` | call it (`reset[Counter](Counter(1))` works), or take a function: `fn make[T](mk: fn() -> T) -> T` |
| `T` is not known at the call: `nodet()` | there is no type to ask | `nodet[Counter]()`, or annotate the result |
| a built-in type and a protocol of yours: `reset(1)` | `int … cannot host a static method — only a struct or an enum can` | a struct or an enum |
| the entry point of a manifest (`entrypoint = "src.main:main"`) with such a type parameter, or with any parameter: `fn main(a: int)` | it is called with no arguments | an entry point with no parameters, which reads its input itself |

`chezzi check` and `chezzi run` with no file report the last case. `chezzi run <file>` runs the file as a script and does not
use the entry point.

**Which functions have these limits.** Not every function with such a bound: only one that needs to know its real `T`. The
others may be a value, and their callers need not fix `T`. For a function with `T: Default` and `x: T`:

| In its body | Needs `T`? |
|---|---|
| `T.default()` | yes |
| a call of a function that needs its `T`, with a local or a generic constructor as argument, or with no argument | yes |
| the same call where every argument has a real type: `reset(Counter(1))` | no |
| `h.build(x)`, `h.build(xs[0])`: the argument names a parameter whose type contains `T`, and some `build` in the program needs its `T` | yes |
| `h.build[T](v)`, `empty[T]()` | always. If `T` is in no parameter and not in the result, the callers write `outer[SomeType](…)` |
| any other call: `lib.plain(1)`, `p.build(1)`, `xs.push(x)` | no |

A member call that gets its `T` only through a local is an error: `v := x`, then `h.build(v)`. Write `h.build[T](v)`.

**A type parameter hides a declaration of the same name in its whole body**, in every position: `x: Item`, `Item.tag()`,
`Item[int].tag()`, `Item(99)`, `Item.Red`, and a function `foo()` under `fn f[foo]`. So with a `struct Item` in the module,
`fn f[Item: Tagged](x: Item) -> int: Item.tag()` calls the method of the type of the argument.

- A type parameter has no constructor and takes no type arguments.
- Through it you reach the methods of its bounds. An instance method works as a value or a call (`g := T.get`, `T.get(v)`,
  `ap(T.get, v)`), also in a method of `struct Bx[T: Getter]`. A static method works only as a call (`T.mk()`).
- A local variable of the same name hides the type parameter. To reach the outer declaration, rename the type parameter.

### `recv.name[X](args)`: type arguments or an index

`[X]` before a call gives type arguments, unless the part before it is data. The receiver may be any expression:

```chezzi fragment
W(1).cast[str]("a")          # type arguments: also after mk(), h.w and xs[0]
W(1).cast[Map[str, int]](m)
idt[int](3)
fs[k](10)                    # fs is data: index, then call
h.fs[k](10)                  # a field, and no method has this name
lib.fs[k](10)                # a variable of a module
```

- A field that holds a function is data, so `h.f[int](3)` is `cannot index into fn(int) -> int`.
- A number is always an index (`arr[0].handlers[0](20)`), and so is a bracket with no call after data (`obj.items[0]`,
  `m.data[k]`).
- Without a call the rule is the same: a generic function or a type takes type arguments, in every spelling of a type, and a
  value takes an index:

```chezzi fragment
g := idt[(int, str)]
h := idt[fn(int) -> int]
d := json.decode[Map[str, int]]
print((math.abs[int])(-6))      # 6
```

- An index is one expression: `xs[fn(int) -> int]` is `a subscript takes an expression, found the type 'fn(int) -> int'`, and
  `xs[int, str]` is `a subscript takes one index, found 2`.
