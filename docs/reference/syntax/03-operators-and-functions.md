## 4. Operators & precedence

From tightest to loosest. Operators in one row have the same precedence and group from the left, unless the row says
otherwise.

| Level | Operators | Notes |
|-------|-----------|-------|
| 1 | `f(x)` `a.b` `a[i]` `a?.b` | call, field, index, optional chaining |
| 2 | `?` | error propagation, after the value (§9) |
| 3 | `-` (unary) | |
| 4 | `??` | the value of a `T?` or `T!E`, or a default; groups from the RIGHT |
| 5 | `*` `/` `%` | |
| 6 | `+` `-` | `+` also joins two lists; `-` also set difference |
| 7 | `<<` `>>` | shift, `int` only |
| 8 | `&` | bitwise and, set intersection |
| 9 | `^` | bitwise xor, set symmetric difference |
| 10 | `\|` | bitwise or, set union |
| 11 | `..` `..=` | a [range](04-function-values-and-control-flow.md#ranges); does not chain; each bound may be left out |
| 12 | `<` `<=` `>` `>=` `==` `!=` `in` | one level, and they chain (below) |
| 13 | `not` | looser than a comparison, tighter than `and` |
| 14 | `and` | |
| 15 | `or` | |

- `0..1 << 2` is `0..4`. `x in 0..3` and `0..3 == 0..3` need no parentheses.
- `m.get("a") ?? 0 + 1` is `(m.get("a") ?? 0) + 1`, because `??` is tighter than every binary operator.
- `not x in xs` is `not (x in xs)`. `1 + not y` is a parse error: write `1 + (not y)`.

**Comparisons chain, like Python.** `0 <= i < n` means `0 <= i and i < n`.

- Each operand runs once, and the chain stops at the first false link: in `1 < f() < 0 < g()`, `g` never runs.
- Parentheses stop a chain: `(a < b) == c` is two ordinary comparisons.
- Every link must compare two values that can be compared. `1 < 2 == true` means `1 < 2 and 2 == true`, which is
  `cannot compare int and bool for equality` (Python answers `False`).

**A method chain may go on to the next line**, with a dot at the start of a line that is indented deeper than the line where
the chain started, or with a dot at the end of a line:

```chezzi fragment
xs
    .map(fn(x: int) -> int: x * 2)
    .filter(fn(x: int) -> bool: x > 2)

xs.
    map(fn(x: int) -> int: x * 2)
```

- Only `.` and `?.` continue a line. A dot at the same or a smaller indent is a syntax error, and so is a dot on the line
  after a binary operation (`a + b`) or a line that starts with `+`.
- Inside brackets a line break is only a space: `f(1 + 2` and then `.to_float())` is `f(1 + 2.to_float())`.
- `1.to_float()` is a method call, not the number `1.`.

**Shifts and overflow.**

- `+ - * /` and `<<` fault when the result does not fit an `int`: `integer overflow in Shl` for `n := 1; n << 63`. `recover`
  catches it. `-1 << 63` fits. `>>` never overflows.
- A zero divisor and a shift amount outside `0..64` fault too.
- When the operands are constants, or only the divisor or the shift amount is one, the fault is a type error: `1 << 63`,
  `x / 0`, `x << 64`, `x >>= -1`.
- `a.checked_add(b)` and its family give `None` instead. See [numeric
  semantics](../spec/03-semantics-and-conversions.md#numeric-semantics).

**Collections.** The element types of both sides must match, and the result is a new value.

| Operator | Same as |
|---|---|
| `List + List` | `.concat`; `[] + [1]` is a `List[int]` |
| `Set \| Set`, `Set & Set`, `Set - Set` | `.union`, `.intersection`, `.difference`; the result keeps insertion order |
| `Set ^ Set` | no method form |

`*` does not repeat a list or a `str`: ``cannot apply * to List[int] and int — use `.repeat(n)` ``. Write `xs.repeat(n)` or
`s.repeat(n)`. A `float` in a bitwise operator is a type error.

**Compound assignment** `x OP= v` is always `x = x OP v`. It never changes the old value (in Python `+=` changes the list in
place):

```chezzi
xs := [1]
ys := xs
xs += [2]
print(ys)        # [1]: `+=` built a new list
```

- To change a collection in place, call a method: `xs.push(v)`, `xs.extend(ys)`.
- The operator hook of your own type can still change `self`; nothing checks that.
- A loop variable and a `const` binding reject every compound form. `int += float` is a type error, like `x = 1.5`.

**Membership `in`** gives a `bool`. The left side must have the type of the element, the key or `str`:

```chezzi
print(3 in [1, 2, 3], 20 in {10, 20})   # an element of a list or a set
print("a" in {"a": 1})                  # a KEY of a map, not a value
print("ell" in "hello")                 # a part of a str
```

## 5. Functions

```chezzi
fn add(a: int, b: int) -> int {     # parameter types are required
    return a + b
}

fn double(x: int): x * 2            # one expression after `:`; the type is the type of the expression

fn log(msg: str) {                  # a block with no `-> T` returns `()`
    print(msg)
}

twice := fn(x: int) -> int: x * 2   # a closure
print([1, 2].map(fn(x): x * 2))     # the type of `x` comes from the call
```

### Bodies and return types

A body is one expression after `:`, or a block `{ … }`. This holds for a function, a method and a closure.

| Body | Returns | With no `-> T` |
|---|---|---|
| `fn ten(): 10` | the expression | the type of the expression |
| `fn log(m: str) { print(m) }` | only what `return` gives | `()` |

```chezzi
fn pick(n: int) -> int: if n > 0: 1 else: 2                      # an `if` needs its `else` here
fn adder(n: int) -> fn(int) -> int: fn(x: int) -> int: x + n     # adder(1)(2) == 3

parse := fn(s: str) -> int {
    n := s.to_int() else e {
        panic("Not an int: {e}")
    }
    return n                        # leaves the closure, not the function around it
}

fn apply(f: fn(int) -> int, n: int) -> int: f(n)

print(apply(fn(x) -> int {          # a block closure in the middle of a call
    return x * 2 + 1
}, 4))                              # 9
print((fn() -> int { return 7 })()) # to call it on the spot, use parentheses
```

- An expression body may be an `if`, a `match`, a `recover` or a closure.
- `fn (` starts a closure and `fn name` a declaration.
- In a closure, `return`, `?`, `break` and `continue` belong to the closure.
- Only an expression body returns implicitly: `fn a() { 10 }` returns `()`.
- An expression body with a written type is checked like `return`: `fn a() -> (): 10` is
  `expected return type (), found int`.

**A return type is never inferred from `return`.** A block that returns a value writes its type:

- With no `-> T`, a block may `return ()` or `return log("x")`. Another value is an error:
  `'f' declares no return type, so it returns (); add '-> int' to 'f'`, or `add a '->' return type to 'f'` when the type
  is not fully known.
- An expression body needs a type for every call in it. A function declared below is fine. A recursive one must write its
  type: `cannot infer return type of 'fact': a call in its body has no known type yet (return types that depend on each
  other are not inferred); add a -> annotation`. A function that calls such a function reports the same.
- An expression whose type is open (`fn f(): []`) is `cannot infer return type of 'f'; add a -> annotation`.
- A body that forwards a call has the type of that call, with its carrier: `int!str` stays `int!str`.
- `fn boom(): panic("msg")` returns `()`. `fn b() -> int: panic("msg")` is valid too.
- A generator writes `-> Iterator[T]` ([§6](04-function-values-and-control-flow.md#generators-yield)).
- The return type of a method counts for a protocol too: a `compare` that returns `bool` does not satisfy `Comparable`.

**After a `:` stands exactly one expression.** It is the value where the construct has one. Elsewhere it runs and its value
is dropped.

| The expression is the value | `{ … }` in the same place |
|---|---|
| `fn f(): 5`, a method, a closure `fn(x: int): x + 1` | statements; a value needs `return` and a written `-> T` |
| `x := if c: 1 elif d: 2 else: 3` | not allowed: an `if` with blocks has no value |
| an arm of a `match` that gives a value: `1: "a"` | not allowed: the arm has no value |
| `@quote: expr` (§19) | a list of statements |
| `x := recover: f()`, of type `T!` | statements; the type is `!`, with no value |

| The value is dropped | Example |
|---|---|
| `if`, `elif`, `else` as statements | `if c: a() else: b()` |
| `for`, `while` | `for i in 0..2: print(i)` |
| an arm of a statement `match` | `1: print("a")` |
| a `wait` arm and its `else` | `v := c.recv(): print(v)` |
| `parallel`, `spawn`, `defer` | `defer: print(1)` |
| an `else` guard, which must still leave | `x := f() else: panic("no")` |

- These are statements and need a block: a let, an assignment, `return`, `yield`, `break`, `continue`, `assert`, `for`,
  `while`, `spawn f()` and `defer f()`. `if c: return 1` is
  ``a statement needs a block: write `{ … }`; a `:` takes one expression, the value``. Write `if c { return 1 }`.
- `struct`, `enum`, `protocol`, `extern` and the arms list of `match` and `wait` take only `{ … }`.
- One statement may mix the forms: `if a { f() } else: g()`.

**Every path must return** in a block with a declared type other than `()` and `!E`. If not, the error is
`function 'a' has return type int but can fall off the end without returning a value; …`. These end a path:

- an `if`/`else`, an exhaustive `match` or a `wait` whose every branch ends
- a `return`, also inside `parallel`
- `while true` with no `break` of its own (one in an `if`, `match` or `wait` arm or a `parallel` body counts)
- a call of a function that returns `never`

A `for` body may run zero times, so a `return` in it is not enough.

**`-> never` marks a function that never returns**, like `panic` and `os.exit`:

```chezzi
fn die(msg: str) -> never { panic(msg) }
fn pick(n: int) -> int {
    if n > 0 { return n }
    die("no")                  # no `return` needed after it
}
```

- Such a call fits every type: `x := if ok: 1 else: die("no")` is an `int`. It works as a method and as a `fn(str) -> never`
  value.
- A `-> never` function cannot `return` or reach its end.
- `never` is only a whole return type: `x: never`, `List[never]` and `never!E` are errors.
- A `fn() -> never` fits a `fn() -> int` slot, but a `List[fn() -> never]` is not a `List[fn() -> int]`.

**`()` is an ordinary value.** `[1, 2].map(fn(n) { print(n) })` gives `[(), ()]`. A call that always returns `()` [warns
where a value is needed](04-function-values-and-control-flow.md#a-call-that-always-returns-). `None` means only "absent" and
is no type. `nil` is an ordinary name.

### What the compiler infers

**The type of a closure parameter** comes from the first of these that knows it:

1. The type of the slot: a parameter (`[1, 2, 3].map(fn(x): x + 1)`), an assignment to a `fn` type, a struct field, a return
   type.
2. A `match` on the bare parameter: `fn(x): match x { E.A: …; E.B: … }`.
3. A member that exactly one type has: `fn(x): x.upper()` is a `str`, and so is a field or method that one struct declares.

Arithmetic, a comparison, an index and a member of many types (`x.len()`) do not decide it. If nothing does, the error is
`cannot infer type of parameter 'x'; add a type annotation`. Annotate also a closure at a generic slot that only the closure
could decide: `store(fn(a): a + 1)` for `fn store[T](x: T) -> T`.

**A type parameter that stands only in the return type** comes from the body of the function you pass:

```chezzi
fn mymap[U](xs: List[int], f: fn(int) -> U) -> List[U]: [f(x) for x in xs]
print(mymap([1, 2, 3], fn(x): "{x}"))       # a List[str]
```

If another argument or the slot decides `U` already, the closure must return that type.

With nothing to decide it, the call is an error:

```chezzi fragment
fn empty[T]() -> List[T] { return [] }

xs := empty()              # cannot infer type parameter T for 'empty'; add a result annotation or explicit type arguments
xs: List[int] = empty()    # ok
xs := empty[int]()         # ok
```

- An argument slot, a `return`, a `match` arm and a struct field decide it as an annotation does. A later line does not:
  `xs.push(1)` after `xs := empty()` is too late.
- When the parameter also stands in an argument (`x := tag([])` for `fn tag[T](x: List[T]) -> List[T]`), a later use in the
  same scope does decide it. With no such use, the binding is the error.

**A written type decides the type parameters that the arguments leave open.** A written type argument comes first, then the
arguments, then the slot. A conflict is a type error. The slot reaches:

- a closure in the call: `h: Heap[int] = Heap([], fn(x, y): x < y)`, also as a return value or an argument
- every branch of an `if` or a `match`, and both sides of an operator: `c: List[Any] = [1] + ["a"]`
- the elements of a literal: `a: List[Heap[int]] = [Heap([], fn(x, y): x < y)]`
- the value inside a carrier, through `?`, `??` and `else`: `n: int = parse("7")?`

It does not reach the receiver of a field (`mk().v`), a hole in a string (`"{pick()}"`) or a bound of a range.

**The argument of a protocol bound** comes from the type that lists the protocol:

```chezzi
protocol Produces[R] {
    fn produce(self) -> R
}

struct IntProducer(Produces[int]) {
    fn produce(self) -> int: 7
}

fn produce_as[R, T: Produces[R]](x: T) -> R: x.produce()

x := produce_as(IntProducer())   # R = int
```

- It works for each parameter of the protocol, for a generic method, for a value of the protocol type (`Produces[int]`) and
  for an embedded protocol (`protocol Q[S](Produces[S])`).
- The order is: written type arguments, arguments, this rule, the slot. If it disagrees with an argument, the call is an
  error.
- A builtin type satisfies only the std protocols that it lists, never yours.
- A generic method cannot satisfy a protocol method.
- In a method of `struct Box[T]`, the bound `[U: Conv[T]]` means the `T` of the receiver: `Box(v="s").pick(i)` needs
  `Conv[str]`.
- An abstract type satisfies `P[X]` only by its own bound `P[X]`, for the same `X`. In `fn go[X, Y: Conv[str]](y: Y, x: X)`,
  a call that needs `Conv[X]` is `type Y does not satisfy Conv[X]`.
- A parent protocol may use the parameter inside another type: `protocol Bag[T](Contains[List[T]])`.

**The type of a bare `!e`** comes from an annotation, from the slot, or from a carrier beside it in the same expression:

```chezzi fragment
fn f(c: bool) -> int!str { ... }      # types each `return !"bad"` in the body
take(!"bad")                          # typed by the parameter
y := if c: ?1 else: !"bad"            # int!str, from the other branch
print([!"bad", r], !"bad" == r)       # from `r`, an int!str
w := !"disk"                          # open: a later `return w` in the same scope may type it
```

Another `return` never types it. With nothing to type it, the error is ``a `!` value needs its type from an annotation: add
`-> T!E` to the function, or annotate the binding, e.g. `w: int!str = !e` ``.

### Default and named arguments

A function, a struct field or a method may give its last parameters a default. Callers may pass arguments by name:

```chezzi
fn greet(name: str, greeting: str = "Hello", punct: str = "!") -> str {
    return greeting + ", " + name + punct
}

greet("Ada")                       # "Hello, Ada!"
greet("Ada", "Hi")                 # "Hi, Ada!"
greet("Ada", punct="?")            # "Hello, Ada?": skips a default in the middle
greet(punct=".", name="Bo", greeting="Hey")        # by name, in any order

struct Server {
    host: str
    port: int = 8080
    tls: bool = false
}

Server("db", port=9000)            # tls is false
```

**Named arguments.**

- A required parameter may not follow one with a default. Positional arguments come before named ones. Each parameter is
  given at most once.
- Arguments and defaults run in the order of the **parameters**, not in the order you write them. `f(z=a(), x=b())` runs
  `b()`, the default of `y`, then `a()`.
- They work on functions, struct constructors, methods, static methods (`S.mk()`) and enum methods. A closure cannot declare
  a default, and a variant constructor takes none.
- They work on builtins, by the parameter names in `chezzi docs std`: `s.insert(v=3)`, `chr(n=65)`, `Set.from_iter(xs=[1])`.
  A wrong name is `unknown named argument 'x' (its parameters are: v)`, and a missing one `missing required argument 'a'`.
- `Set[int](..)`, `Channel[T](..)` and an `extern` function take none:
  `'Channel' takes no named arguments; pass its arguments positionally`.
- `print` is `print(...args: Any, sep: str = " ", end: str = "\n")`: `print("a", "b", sep="-", end="!")` writes `a-b!`.
- A receiver of a protocol type uses the parameters of the **protocol**, never a default of the type behind it. With
  `fn f(self, a: int, b: int)` in `P`, `x.f(1)` on an `x: P` is `'f' expects 2 argument(s), got 1`, even if the struct gives
  `b` a default. See "Protocol parameter names" in [§7b](07-protocols.md).
- For a call through a function value, see [function values](04-function-values-and-control-flow.md#function-values).

**A default never wraps an argument.** For `fn f(n: int, t: int? = None)` write `f(1)` or `f(1, ?5)`. `f(1, 5)` is
`argument 2 of 'f': expected int?, found int — write ?x (a plain value is never wrapped on its own)`.

**When and where a default runs.**

- It runs again on **every** call that leaves the argument out (Python runs it once). `f(xs: List[int] = [])` gives each
  call a new list. An argument that you pass never runs the default.
- It runs in the scope of the module that **declares** it. It sees that module's globals, functions and imports, also when
  the caller is in another module.
- It cannot read another parameter: `fn f(a: int, b: int = a)` is `unknown name 'a'`. In `fn f(k: int = k)` the default
  reads the global `k`.
- A default of a nested function cannot read a local of the outer function:
  `a nested fn's default cannot read the enclosing fn's locals: 'n' is local here, …`. Pass the value as an argument.
- A default of a field cannot read an earlier field that has a default, or a method: `default value cannot read 'a': 'a' is
  bound in the body of 'S' where the default is written …`. `Self` is unknown there.
- `?` cannot leave a default: ``a default expression cannot propagate with `?` …``. Use `??`, or produce a carrier:
  `fn f(x: int!str = ?(getr()?.len()))`.
- A default that needs itself is an error: `the default for 'x' of 'f' is cyclic: …`. A cycle through an ordinary function
  is found at run time: `maximum call depth (10000) exceeded (infinite recursion?)`.
- A default may call a variadic function.

**A default that mentions a type parameter** has two limits:

```chezzi fragment
fn mkl[T]() -> List[T] { return [] }
struct Holder[T] {
    n: int
    items: List[T] = mkl()
}

Holder[int](1)          # ok
Holder(1)               # error: the default for field 'items' can only be filled with explicit type arguments
```

- With a call as its default, such a field needs the written `Holder[int]`; an annotation on the binding is not enough. If
  the type parameter has a bound, the field stays required. A plain literal such as `[]` has neither limit.
- Such a parameter of a function or method can be left out only at the end of the call: `the default for 'b' is filled by
  the callee and can only be omitted from the END of a call, but 'c' is supplied after it — pass 'b' explicitly`. A
  later parameter with a literal default (`c: int = 9`) counts as supplied, also when the call leaves it out. `Self` in a
  struct with no type parameter has no such limit.

### Variadic parameters (`...name: T`)

`...xs: T` collects the extra positional arguments into a new `List[T]`:

```chezzi
fn labeled(prefix: str, ...xs: int, sep: str = ", ") -> str: "{prefix}{xs}{sep}"

labeled("nums: ", 1, 2, 3)             # xs is [1, 2, 3]
labeled("none: ")                      # xs is []
labeled("dash: ", 4, 5, sep="-")       # after `...xs`, a parameter is passed by name only
```

- A signature has at most one variadic. It needs an element type and takes no default.
- A parameter after it with no default is required: `missing required keyword argument 'sep'`.
- It is allowed on functions, methods and `native fn`, not on closures. For C varargs see [FFI](15-ffi.md).
- It is part of the type: `labeled` is a `fn(str, ...int, str = …) -> str`, which fits `fn(str, ...int) -> str` and not
  `fn(str, List[int]) -> str`.
- A call through any function value, `defer` and `spawn` collect the extra arguments in the same way:
  `fs := [sum_all]; fs[0](1, 2, 3)`.
- A by-name parameter is part of the type too. A slot takes a function with more of them only if they have defaults: `print`
  fits `fn(...Any)`, and `[g, k]` over `fn g(...xs: int, sep: str)` and `fn k(...xs: int)` is `list elements differ`.
- A call through a value that may hold any function (next chapter) leaves the by-name parameters out, and the function fills
  its defaults. If one is required, the call is an error.

### `Any` (the top type)

Every type satisfies `Any`, also `int` and `None`: `x: Any = 42`, `fn log(v: Any)`. You can pass and print an `Any`, but it
has no methods, and there is no cast back to the real type. An empty protocol of your own is only a marker that a type must
list (see [the empty body](04-function-values-and-control-flow.md#the-empty-body-)). A module that declares its own `Any`
hides this one.
