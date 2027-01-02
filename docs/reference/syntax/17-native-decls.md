## 12c. `native fn` / `native ctor` — universe-builtin signatures in Chezzi (prelude/std-only)

A `native` declaration gives the signature of something that the engine implements. Only the files of the standard library may
use it; you meet it when you read `std/*.chz`. The builtins that need no import are declared in `std/prelude.chz`.

```chezzi fragment
native fn ord(c: str) -> int
native fn print(...args: Any, sep: str = " ", end: str = "\n")
native ctor int() -> int          # the zero value, no parameter
```

- **`native fn`** declares a function, and it is a value: `f := ord`. The prelude has `print`, `ord`, `chr` and `panic`.
- **`native ctor`** declares the call on a type name. A type is not a value, so `f := int` is a type error, as `f := List` is.
  The prelude has `int`, `float`, `bool`, `str`, `bytes` and `bytearray`. The constructors of `List`, `Map` and `Set` are built in.
- It has no body and ends at the end of the line. It is top-level only.
- Arguments bind as for any fn, by position or by name. A default must be a literal of the parameter's type (`0`, `"x"`, `true`,
  `-1`, `None` for a `T?`).
- No `->` means `()`. A parameter without a type accepts anything, and a declaration that has one and no `->` gets its type at
  the call. User code has no such "any" parameter.
- In your own file it is `native fn/ctor declarations are only allowed in standard-library modules`. `native struct`, `native
  enum` and `native type` give the same error with their own name.
- **`native type`** names a type without members: `native type ptr`, `native type int8 = int` (both in `std/ffi.chz`).

## 12d. `native struct` — native-type signatures in Chezzi (prelude/std-only)

A `native struct` declares the fields and methods of a type that the engine implements. In the prelude it describes a built-in
type (`List`, `Map`, `Set`, `Channel`, `str`, `int`, …). In a std module it declares a type of that module:

```chezzi fragment
native struct Match {              # std/regex.chz: regex.Match, or `import Match from std.regex`
    text: str
    start: int
    end: int
    groups: List[str]
}

native fn find(pat: str, s: str) -> Match?!   # regex.find(...)

native struct List[T](Iterable[T]) {          # std/prelude.chz, shortened
    native fn from_iter[S: Iterable[T]](xs: S) -> List[T]     # static: no self
    native fn push(self, v: T)
    native fn map[U](self, f: fn(T) -> U) -> List[U]
    native fn sort(self) where T: Comparable
    fn any(self, pred: fn(T) -> bool) -> bool { ... }         # an ordinary method
}
```

- **Methods.** A `native fn` with `self` first is an instance method. Without `self` it is static: `List.from_iter(xs)`. On a value
  that is ``'from_iter' is a static method of 'List'; call it as `List.from_iter(...)` ``. A static method is a value too:
  `f: fn(List[int]) -> List[int] = List.from_iter`.
- An ordinary `fn` with a body may stand beside native ones, in the struct and at the top level of a std module.
- Type parameters, `where` and the [protocol list](05-structs.md#the-protocol-list) work as on your own struct: `set` on a
  `Shared[int]` takes an `int`. The body of a closure argument gives `U`: `[1].map(fn(x): "{x}")` is a `List[str]`. This works
  for your own methods too. `List.sum` also needs a numeric element: `sum() requires a numeric list, found List[str]`.
- A struct without members has the body `{}`.
- Parse errors: a `test` method, a field with a default, `self` in a module-level `native fn`, and a `native struct` that is not
  at the top level.

## 12e. `native enum` — reserved builtin-enum variant shape in Chezzi (prelude/std-only)

A `native enum` declares the variants of a built-in enum. There are two, both in the prelude: the enum behind `T?` and the one
behind `T!E`.

```chezzi fragment
native enum Carrier[T] {    # the shape of such a declaration
    Present(T)
    Absent

    fn unwrap(self) -> T { ... }
}
```

- The variants come first, then methods: `native fn`, or `fn` with a body. Each method has `self` first, because a native enum has
  no static methods. The two enums have `unwrap` and `expect`.
- Type parameters and a protocol list are allowed, as on a `native struct`. It is top-level only.
- `?`, `match`, `?x`, `!e` and `None` are built into the language. `T!` means `T!Error`.

## 13. Standard library (v1)

`chezzi docs std` lists the pages of the library, and `chezzi docs std.<module>` prints one: every builtin, type method and
`std.*` module.

- Always there: `print`, `panic(msg)`, `Range`, the zero values `int()`, `float()`, `bool()`, `str()`, `bytes()` and
  `bytearray()`, the conversions `n.into[float]()`, `f.try_into[int]()`, `s.try_into[int]()`, `ord(s) -> int` (a fault if `s` is
  not one character), `chr(n) -> str`, `Set()`, `Set.from_iter(list)`, and the methods of the built-in types.
- Everything else is in a module: `import std.X`, then `X.func(...)`.
- A type of a module (`Match` of `std.regex`, `ClientResponse` of `std.request`, `Response` of `std.http`, `ProcResult` of
  `std.process`) needs an import only where you write its name, not to read the fields of a value. So your own
  `struct Response` is fine beside `import std.http`. After `import Response from std.http` it is `'Response' is already
  imported`.

---

## Full example

```chezzi
import sqrt from std.math

struct Point {
    x: int
    y: int

    fn dist(self) -> float {
        return sqrt((self.x*self.x + self.y*self.y).into[float]())
    }
}

fn safe_div(a: int, b: int) -> int! {
    if b == 0 {
        return !"divide by zero"
    }
    return ?(a / b)
}

fn main() {
    p := Point(3, 4)
    print("dist: {p.dist()}")

    total := 0
    for i in 0..10 {
        if i % 2 == 0 {
            total += i
        }
    }
    print("even sum: {total}")

    match safe_div(10, 2) {
        ?v:  print("div: {v}")
        !e: print("err: {e}")
    }
}

main()   # no automatic entry point: call it yourself
```
