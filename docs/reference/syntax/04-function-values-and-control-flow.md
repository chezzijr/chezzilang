### Function values

**Keyword arguments through a function VALUE (Swift-style labels).** A `fn(...)` type carries its
parameters' labels, so a binding that holds **one known function** accepts keyword arguments. Such a
binding is never written after it is made, and it is one of:

- an unannotated `g := some_fn` or `g := fn(...): ...` (a closure literal)
- a nested `fn`'s own name, or an alias of such a binding (`g := v` over a nested `fn v`, then `h := g`)
- a turbofish instantiation of a generic fn (`g := f[int]`, `g := lib.f[int]`)

A write to either name voids an alias.

```chezzi fragment
fn greet(name: str, greeting: str) {
    print(greeting, name)
}

g := greet
g(name="Bob", greeting="Hi")           # "Hi Bob" — by label, through a value
g(greeting="Hi", name="Bob")           # same — labels may be reordered
g("Bob", "Hi")                         # positional through the value still works

fn apply(f: fn(name: str)) {
    f(name="X")     # ERROR: keyword arguments through a function value need a binding that
                    # holds one known function (...); pass the arguments positionally
    f("X")          # fine — positional through any value
}
```

Any other callee takes no keyword arguments, and the call is a compile error that names the positional
workaround: a parameter, a list/map slot, a loop variable, a match binding, an annotated binding, a
returned value (`mk(a)(x=1)`), or a binding reassigned anywhere (even after the call, in a loop, or
from a nested fn; `h := f; h = f2` with identical labels too). Labels are surface-only (Swift SE-0111):
`fn(a: int, b: int)` and `fn(b: int, a: int)` are one type, so `fs := [f, ren]; fs[1](a=1, b=2)` could
bind by the wrong function's labels.

- `fn(str)` and `fn(name: str)` are the same type and assign both ways.
- A value call through a binding certain to hold one fn binds that fn's slots and fills every default
  it can, a hole before a supplied argument included: `h := f; h(1, c=9)` over `fn f(a, b=2, c=3)`
  passes `b=2` (CPython agrees).
- A default that names a type parameter is filled by the callee, so a value call may omit it only at
  the end: `h := f[int]; h(1, c=9)` over `fn f[T](a: T, b: List[T] = List[T](), c: int = 3)` is
  refused. Call the function by name for that shape.
- A certain binding takes named arguments only through its declaration's slots. A native value
  binds by its decl's parameter names, as the direct call does: `p := print; p(1, 2, sep="-")`,
  `p := ord; p(c="a")`, `f := math.sqrt; f(x=4.0)`. A call through a native value that leaves out a
  trailing default gets the decl's default (`g := io.buffered; g(w)` uses `size = 8192`): the callee
  fills it from a table the build reads from the decl.
- A keyword call through a fn-typed struct field or a tuple slot (`h.f(x=4)`, `t.0(x=4)`) is refused:
  member-call syntax resolves as a method first. Bind it first (`g := h.f` then `g(x=4)`).
- A binding typed from `fn a(x: int = 1)` may be called with no argument, so a function that requires
  one cannot be assigned into it (`h := a; h = b` over `fn b(x: int)` is a type error). A defaulted
  function flows into a plain `fn(int) -> int` slot.
- Named arguments through a value evaluate in parameter-declaration order, and work in `defer`/`spawn`
  position (`defer d(name="Zoe")`). The checker rewrites the call to a positional one.
- Diagnostics print an omittable parameter as `int = …`: `[a, b]` over those two functions reports
  `fn(int = …) -> int vs fn(int) -> int`.

**A variadic is part of the fn type (Go's rule).** `fn(...T) -> R` is the type of a Chezzi variadic
(`fn(int, ...str) -> R` with a fixed param first), and `fn(T, ...) -> R` the type of a C variadic
(`extern`). The variadic part sits last. `fn(int, ...str) -> R` and `fn(int, List[str]) -> R` are
different types, and a call through any value of a variadic type packs its surplus positionals as a
direct call does. `print` is a `fn(...Any, str = …, str = …)` (its defaulted `sep` and `end` let it fit a `fn(...Any)` slot), so a `fn(Any)` slot does not accept it.
Go rejects the same shape: `cannot use fmt.Println (value of type func(a ...any) (n int, err error))
as func(any) value in argument to ap`.

**An arity error names the callee as written:** `'h'` for a binding, `'k'` for a parameter,
`'closure'` for a callee with no name (`fs[0](1)`, `mk()(1)`). The message is the direct call's
message: `'h' expects 2 argument(s), got 1`.

**Parameter types are invariant.** `h: fn(Any) -> Dog = idd` over `fn idd(d: Dog) -> Dog` is a type
error, and so is `h: fn(int) -> str = wide` over `fn wide(a: Any) -> str` (Go and Rust agree). The
return type is covariant.

**A GENERIC fn as a value.** A generic function becomes a value once its type parameters are pinned,
by a turbofish or by a known concrete `fn(...) -> ...` type (an annotation, a HOF parameter, a return
position, an assignment target). The value has the substituted concrete type.

```chezzi fragment
fn ident[T](x: T) -> T {
    return x
}

g := ident[int]                      # turbofish pins T=int  ⇒ g : fn(int) -> int
print(g(5) + 1)                      # 6
p := pair[str, int]                  # one type argument per parameter ⇒ p : fn(str, int) -> (str, int)

h: fn(int) -> int = ident            # annotation pins T=int
print(h(5) + 1)                      # 6

fn applyit(f: fn(int) -> int, x: int) -> int {
    return f(x)
}
print(applyit(ident, 5) + 1)         # 6 — HOF parameter pins T against the param type

print([1, 2, 3].map(ident))          # [1, 2, 3] — a builtin HOF slot fn(int) -> U also pins T=int

fn getf() -> fn(int) -> int {
    return ident                     # return position pins T against the declared return type
}
```

The pin is strict:
- an unsatisfiable target (`g: fn(str) -> int = ident`) is a type error
- a bound violation (`addone[str]` where `str` is not `Add`) is rejected
- a turbofish arity mismatch (`pair[int]` for `pair[A, B]`) is an error
- the value keeps its concrete type (`g := ident[int]` then `s: str = g(5)` is rejected)

A builtin container HOF slot pins like a user HOF: `[1,2,3].map(conv)` for `conv[T](x: T) -> str` is
`List[str]`, and `[1,2,3].fold(0, add)` for `add[T: Add]` pins `T=int` and enforces the bound. At
runtime the value is the underlying function (generics are erased), so an indirect call costs nothing extra.

**Path values (Rust's rule).** A type path is a value when it names something callable: a static
method, or an instance method through its type (the receiver is the first argument, keyword `self`),
at any type-argument arity, bare, imported or module-qualified. An alias head pins its own type
arguments; one that fixes them takes no more (`type BI = Bx[int]`: `BI[str].make`, `x: BI[str]` →
*already fixes its type arguments*). A call through a path applies its value (`P.get(p)`,
`(Bx[int].get)(b)`). A caller's type parameter pins a generic fn value like a concrete type: inside
`fn o[U]`, `h: fn(U) -> U = ident`, `ap(Bx.get, b)`, `?ident` at `(fn(U) -> U)?` and a default
`f: fn(U) -> U = ident` all check.

```chezzi fragment
m := Bx[int].make                    # fn(int) -> Bx[int]
g := Bx[int].get   # g(b): the receiver is the first argument
type B = Bx[int]
m2 := B.make   # an alias head pins its args
```

Refused paths, each with its own message:
- a bound method `b.get`: `a bound method is not a value`
- a type `Bx[int]`: `'Bx' is a type, not a value — constructors are not values`
- a protocol method `Show.show`: `a protocol method is not a value`
- a native type's method (`str.upper`, `Channel[int].close`): `a native method is not a value`

**A type name is never a value.** A struct, an enum, a protocol, an alias of any type, a payload
variant and a builtin type name (`int`, `str`, `List`, `Shared`, `int32`, `Self`) are types. Rust and
CPython accept a constructor as a value; Chezzi does not. Call the constructor, or wrap it in a closure:

```chezzi fragment
struct P {
    x: int
}
enum E {
    V(int)
    A
}
[1, 2].map(P)                  # error: 'P' is a type, not a value
[1, 2].map(E.V)                # error: 'E.V' is a type, not a value
[1, 2].map(str)                # error: 'str' is a type, not a value
[1, 2].map(fn(e): E.V(e))      # ok: [V(1), V(2)]
```

For a name with a constructor the message is `'E.V' is a type, not a value — constructors are not
values: call it (`E.V(…)`) or wrap it in a closure (`fn(e): E.V(e)`)`. These stay values: a
payload-less variant (`E.A`), a top-level fn, a method through its type (`P.mk`), a lambda, a nested fn.

**A bare generic fn value must be pinned on its own statement or by a later use in the same scope.**
`g := ident` with no turbofish and no expected type takes an open type variable. A later `g(5)` in
the same fn body pins `T = int`; if no use determines the parameters before the scope ends, the
binding is rejected there with `'ident' is generic and T is not determined here, so it cannot become
a function value`. At module level it must be pinned on the statement itself. Inside one statement
it solves through an argument (`apply(ident, 5)`), a typed binding (`f: fn(int) -> int = ident`), or
a join with a sibling: `if`/`elif`/`match` branches, `??`, a list/map literal, `==`, `in`, list `+`,
an inline `recover: expr`. `(o ?? g)(5)` with `o: (fn(int) -> int)?` pins `T = int`, and so does
`if c: inc else: g`.

```chezzi fragment
fn main() {
    g := ident    # open until a use in this body pins it
    print(g(5))   # 5
    h := ident    # rejected when main's scope ends (at this line): 'ident' is generic and T is not determined here
                  # instantiate it (`ident[<T>]`), or give this position a concrete function
                  # type (`fn(<T>) -> <T>`), writing a real type in place of each `<…>`
}
```

- The same error holds in a `[...]`/`{...}` literal, in a `return` from a fn with an inferred return
  type, and in an argument position that determines nothing (`print(take(ident))` on
  `fn take[U](f: U) -> int`). A generic constructor stored in a local (`b := Bx(ident)`) keeps its
  open variable until the scope ends and reports there if no later use binds it.
- Two unpinned generics joined (`if c: g else: h`, `g == h`) stay rejected.
- A generic with two or more type parameters takes them all in one turbofish (`pair[str, int]`); the
  diagnostic offers `pair[<A>, <B>]`. Rank-N polymorphism is future work (Go and Rust refuse it too).

**Argument position asks the same question.** A bare generic fn passed to a HOF (a user one, a builtin
container HOF: `map`, `filter`, `fold`, `sort_by`, `sort_by_key`, `min_by`, `max_by`, `take_while`,
`drop_while`, `count`, `position`, `Shared.update`, `RwShared.write`; or a
`std.concurrency.collection` method: `ConcurrentList.for_each`, `ConcurrentMap.fold_entries`) gets the
same error when the slot cannot determine its type parameters.

- `[1,2,3].filter(pred)` for `pred[T](n: int) -> bool` and `[1,2,3].map(mk)` for
  `mk[T](n: int) -> List[T]` are errors (Go: `cannot infer T`).
- The check runs at the end of the call: `[1,2,3].fold(0, pick)` for `pick[T](a: T, b: T) -> T` is
  pinned by the accumulator. A user generic method may order the slots either way
  (`b.app(ident, 5)`, `b.app2(5, ident)`).
- An empty receiver suppresses only the report: `[].map(ident)` and `[].map(mk)` check and print `[]`.
  The pin still runs: `[].fold(0, add)` prints `0` (as Go's `Fold([]int{}, 0, add)`). A method's own
  type parameter left open is still reported: `Bx(0).two(ident, ident)` on
  `fn two[U](self, f: fn(U) -> U, g: fn(U) -> U) -> List[U]` is an error.

**The HOF may be generic itself.** The callee's type parameters are pinned first (by other arguments,
a turbofish or the annotation), then the passed fn unifies against the concrete slot. For
`fn applyg[U](f: fn(U) -> U, n: U) -> U`, `applyg(ident, 5)`, `applyr(5, ident)`,
`applyg[int](ident, 5)` and `xs: List[int] = mklist(ident)` all run, and
`fn twop[A, B](f: fn(A) -> B, a: A) -> B` infers `B` from the passed fn (`twop(text, 5)` is `str`).
Refused: `nopin(ident)` on `fn nopin[U](f: fn(U) -> U) -> int` (nothing determines `U`),
`twop(mk, 5)` (`B` only through `mk`'s open `T`), and `applyg(mk, 5)` (shapes do not match).

A parameter or field **default value** does not pass its concrete type to the read
(`fn run(f: fn(int) -> int = id)` is refused); write `= id[int]`. For an imported generic fn write
`= lib.idt[int]`, or `= idt[int]` after `import idt from lib`.

**Imported generic fns follow the same rule.** A from-imported (`import max from std.cmp`) or qualified
(`cmp.max`) generic fn pins from the expected type: `g: fn(int, int) -> int = cmp.max` and
`[1, 5, 3].fold(0, cmp.max)` work, and `f := cmp.max` alone is `'cmp.max' is generic and T is not
determined here` (Go: `cannot use generic function cmp.Max without instantiation`). Inside
`fn pick[T](a: T, b: T)`, `f := cmp.max; f(a, b)` is that error too.

**`?` inside a closure.** A closure body may use `?` (§9) only when the closure has an explicit
`-> …!`/`-> …?` return type. The `?` propagates to the closure's return, not the enclosing function.
Otherwise it is a type error.

```chezzi fragment
fn parse(s: str) -> int!: ...
rs := ["2"].map(fn(s: str) -> int!: ?(parse(s)? * 2))   # ? lands in the closure's own return type
```

## 6. Control flow

```chezzi fragment
if x > 0 {
    print("pos")
} elif x == 0 {           # 'elif' (Python-style single keyword), chainable
    print("zero")
} else {
    print("neg")
}

for i in 0..10 {        # range: 0..10 is 0 through 9 (end-exclusive, ascending only)
    print(i)
}
for i in 0..=10 {}      # inclusive: 0 through 10

r := 0..3              # a value: bind it, pass it, return it, store it, send it across a spawn
print(r)               # 0..3       — display is the source form (`0..=3`, `..3`, `3..`; a stepped range prints `Range(0, 10, 3)`)
print(3 in r, r.len()) # false 3    — `Contains[int]`; `len` needs a start and an end
print(List.from_iter(r), Set.from_iter(r)) # [0, 1, 2] {0, 1, 2}  — `Iterable[int]` (NOT an `Iterator`: iterate it twice)
print(r == 0..3)       # true      — Eq and Hashable on the four fields; a `Range` is a map key
for i in (10..0).by(-1) {   # 10, 9, 8, … , 1
    print(i)
}

for item in items {     # iterate a list
    print(item)
}

for kv in counts {      # iterate a map → (key, value) pairs (insertion order)
    print(kv)
}

for k in counts.keys() {  # the keys are `counts.keys()`
    print(k)
}

for k, v in counts {    # two names unpack each (key, value) pair like any tuple element
    print("{k}={v}")
}

for a, b in pairs {     # destructure a tuple element (see "One unpacking grammar" in §2)
    print("{a}:{b}")
}

while cond {
    cond = step()
}

# `break` exits the innermost loop; `continue` skips to the next iteration.
```

### Ranges

A range is a value of type `Range` (the struct of `std/prelude.chz`, in scope in every module).

| Form | Meaning |
|---|---|
| `a..b` `a..=b` `..b` `a..` `..` | the literal forms; `..` binds below `\|` and above `==`/`in` |
| `.by(step)` | sets the step, keeping the bounds and the inclusive flag: `(0..10).by(2)`. A negative step counts down (`(3..0).by(-1)` yields 3, 2, 1); a step of 0 faults at construction |

- Readable fields: `start: int? = None`, `end: int? = None`, `step: int = 1`,
  `inclusive: bool = false`.
- The raw constructor `Range(a, b, step = 1, inclusive = false)` still builds a range, and is the
  escape hatch when a value is not a literal. A bound is `int?`: `Range(?a)` is `a..` and `Range()`
  is `..` (a plain `a` at the `int?` slot is rejected, like everywhere else).
- `for i in 5..` runs until a `break` (at the top of `int` it faults with `integer overflow in Add`).
  `3 in 5..` and `xs[5..]` work. `List.from_iter(5..)` runs until memory ends.
- A range with no start (`..5`, `..`) cannot be iterated: `a range with no start cannot be iterated`,
  a run-time fault of `Range.iter` for a literal and a value alike. `(..5).len()` faults the same way
  (`len() needs a range with a start and an end`).
- `a()..b()` runs `a()` first, in every position.
- `for i in a..b` over a literal range is a counter loop (no allocation). Iterating a range value
  (`for i in r`) costs about 3.3x as much ([`benchmarks.md`](../../contributing/benchmarks.md)).

### Changing a collection while you iterate over it

`for`, a comprehension, `.iter()`, `T.from_iter(xs)` and the list callbacks (`map`, `filter`, `fold`, …)
read the collection as they go. None of them copies it.

| collection | what the walk gives |
|---|---|
| `List`, `bytearray` | the items it holds now, up to the length it had at the start; it stops early when the list gets shorter |
| `Map`, `Set` | each entry it had at the start, once, in insertion order; an entry removed before its step is skipped, a new entry is not visited, and a value is the one of the moment |

```chezzi
xs := [1, 2, 3]
for x in xs {               # 1, 2, 30: a new item is not visited, a changed one is seen
    xs.push(99)
    xs[2] = 30
}

m := {1: "a", 2: "b", 3: "c"}
for k, v in m {             # 1, 3
    _ := m.remove(2)
    m[9] = "z"
}
```

- Go's `for range` reads a slice by the same rule (length fixed, elements live). Python also visits the items a loop
  appends, and raises `RuntimeError: dictionary changed size during iteration` for a `dict`.
- To remove an entry in its own step is safe. A key that is removed and added again is a new entry.
- `min`, `max`, `min_by` and `max_by` work on a copy.
- A callback of `sort`, `sort_by` or `sort_by_key` must not change the list: `list modified during 'sort_by'` is the fault.

### Iterators, `Iterable[T]` and `Iterator[T]`

A user struct that lists `Iterator[T]` and has `next(self) -> T?` is iterable: `for` calls `next()` each
step until it returns `None` (an infinite iterator plus `break` terminates).

```chezzi
import Iterator from std.iter

struct Counter(Iterator[int]) {
    n: int
    limit: int
    fn next(self) -> int? {
        if self.n >= self.limit {
            return None
        }
        v := self.n
        self.n = self.n + 1
        return ?v
    }
}

for x in Counter(0, 5) {    # x binds the element type (int); a next() yielding a tuple destructures (for a, b in …)
    print(x)
}
```

`Iterable[T]` is a protocol bound: a generic fn can take any iterable (list/set/map/str/bytes, a
`.iter()` cursor, a generator, a user struct with `next`/`iter`) and recover its element type `T`. It
also works as a plain parameter type:

```chezzi
import Iterable from std.iter

fn first_or[S: Iterable[T], T](xs: S, default: T) -> T {
    for x in xs {           # x is typed `T`
        return x
    }
    return default
}
first_or([10, 20], 0)      # 10   (T = int, recovered from the list element)
first_or("hi", "?")        # "h"  (T = str)
fn total(xs: Iterable[int]) -> int {
    n := 0
    for v in xs {           # v is typed `int`
        n += v
    }
    return n
}
total([1, 2, 3])           # 6   (a set, a map's keys, a cursor or a generator work the same)
```

Lazy sequences are adapter structs over this protocol (Rust-style; see
[`examples/basics/iter_adapters.chz`](../../../examples/basics/iter_adapters.chz) for `Take`/`Mapped`).

Every collection has `.iter()`, which returns a cursor of type `Iterator[T]` with `.next() -> T?` (a
value per step, then `None` on every later call). It lets a plain collection enter an adapter pipeline:

```chezzi fragment
pipe := Mapped(Take([10, 20, 30, 40].iter(), 2), fn(x): x * 2)   # a list → Take → Mapped
for v in pipe {             # 20, 40
    print(v)
}
it := {1: "a", 2: "b"}.iter()   # map iterates (key, value) pairs; str → 1-char str; bytes/bytearray → int 0..=255
print(it.next())           # (1, 'a')
```

`Iterable` only promises `iter()`; `Iterator` also has `next`. Every `Iterator` is `Iterable`: its
`iter()` returns the value itself (Python's `__iter__`), for a cursor, a generator and a type that lists
`Iterator[T]`. Such a type fits an `Iterator[T]` slot: `src: Iterator[int] = Counter(0, 5)`. A user
struct with only `iter(self) -> Iterator[E]` is for-iterable too (one `.iter()` call drives it).

```chezzi
import Iterable from std.iter

fn total[S: Iterable[int]](src: S) -> int {
    sum := 0
    for x in src.iter() {
        sum = sum + x
    }
    return sum
}
total([1, 2, 3])           # 6   (a list)  — also accepts a generator or a `next`-struct
List.from_iter([5, 6, 7].iter())     # [5, 6, 7]   (a cursor IS an Iterator[T], so List()/Set() drain it)
```

- `.iter()` reads nothing: a cursor holds the collection and a place in it, and reads each item at its `next()`,
  by the rule of [the section above](#changing-a-collection-while-you-iterate-over-it). `ch.iter()` receives one
  value per `next()`.
- A finished cursor stays finished, also when the collection grows after it.
- Each `.iter()` is a fresh cursor, but an exhausted cursor yields nothing on a second pass (there is
  no compile-time multi-pass check).
- `for`, `List.from_iter(it)` or `Set.from_iter(it)` on a named cursor consumes it in place, so a partial `for … break`
  leaves the rest for a later `next()`/`List()`.
- A task gets a cursor by handle, like a `list` (M3.4): a `next()` in the task advances the parent's cursor. `Iterable` and `Iterator` are members of `std.iter`.

### Generators (`yield`)

A fn that uses `yield` is a generator: a call returns a suspended iterator. It runs lazily, suspends
at each `yield` and resumes on the next `.next()`. The `-> Iterator[T]` annotation is required, and
every `yield` must be assignable to `T`.

```chezzi
import Iterator from std.iter

fn count_up(n: int) -> Iterator[int] {
    i := 0
    while i < n {
        yield i            # produce a value, suspend until the next .next()
        i = i + 1
    }
}
for x in count_up(3) {      # drives the generator: prints 0, 1, 2
    print(x)
}
g := count_up(2)
match g.next() {            # 0
    ?v: print(v)
    None: print(-1)
}
```

- A generator can be a struct method (`fn m(self)`). A generator value is an `Iterator[T]`: drive it by
  `for`, pass it to an `[S: Iterator[T], T]` bound, or call `.next()` (`v` per yield, then `None`).
- A bare `return` stops a generator early. `defer`/`spawn`/`parallel`/`wait` are not allowed inside one
  (`'defer' is not allowed inside a generator body: a suspended generator does not manage frame defers`).
- A generator body runs on its caller's frame stack (since 2026-11-07): a channel wait inside it
  parks the task that drives it, as any call does, and a `main` that waits there with no sender
  reports `deadlock`. Its frame counts toward the call depth, so an unbounded recursive generator
  faults `maximum call depth (10000) exceeded (infinite recursion?)` (it overflowed the host stack
  and aborted the process before).
- An un-inferable element (`yield []` alone, or an int-then-float mix; no int->float coercion at a
  `yield`) is rejected.
- A task gets a generator by handle (M3.4), a module-global one too (M3.1): every task drives the
  one generator. A `next()` while another task runs it faults `generator already running` (CPython
  raises `ValueError: generator already executing`).
- Examples: [`examples/basics/generators.chz`](../../../examples/basics/generators.chz),
  [`tests/golden/syntax/generators_inferred.chz`](../../../tests/golden/syntax/generators_inferred.chz),
  [`tests/golden/syntax/generators_basic.chz`](../../../tests/golden/syntax/generators_basic.chz).

### The empty body: `{}`

`{}` is an empty body, for every construct that takes statements. A `wait` and an `enum` need at least
one member, and a `match` needs the arms its value has. A function with an empty body returns
`()`, like a lone `return`:

```chezzi fragment
fn todo() {}            # returns `()` (same as `return`)
for x in xs {}          # a deliberately empty loop body
noop := fn() {}         # the no-op closure
```

An arm of a `match` that is used as a value needs a value, so `{}` is an error there.

An empty `protocol` or `struct` declares no members:

```chezzi
protocol Top {}         # zero methods: a marker
struct Unit {}          # zero fields: `Unit()` takes no args
```

- Conformance is nominal, so a user empty protocol is a MARKER: a type satisfies `Top` only when its
  declaration lists it (`struct S(Top)`). The reserved `Any` (§5) is the one accept-all top type:
  `fn f(x: Any)` accepts an `int`, a `str`, a struct; `xs: List[Any] = [1, "a", true]` checks.
- An empty struct: `Unit()` constructs it, prints as `Unit()`, and two `Unit()` are equal. It is no
  key on its own: a `Set` element or `Map` key needs `hash` and `eq`. It still heap-allocates.
- An empty enum is not supported: an enum body with no variant (`{}`, methods only, `test` blocks only) is rejected at the enum name.
- There is no `pass` statement: `pass` is an ordinary name.

### A call that always returns `()`

It warns where a value is needed, because the value says nothing:

```chezzi
fn log(s: str) { print(s) }

x := log("a")          # warning: 'log' always returns (); call it in a statement of its own, or, if the `()` is meant, bind it with its type: `x: () = ..`
print([2, 1].sort())   # the same warning for 'sort'; `sorted()` gives the list
y: () = log("a")       # no warning: the type says it is meant
_ := log("a")          # no warning
log("a")               # no warning: a statement
```

- The warning reads the declared return type of the called fn, method or fn value. A generic result that
  happens to be `()` gives none (`id(())`), nor does the body of a closure (`xs.map(fn(n): log(n))`).
- A slot whose own type is known gives only its error: `x: int = log("a")` is `cannot assign () to variable of type int`.
- `1 + print("hi")` is an error, as for any operand of the wrong type: `cannot apply + to int and ()`.

## 6b. Indexing & slicing

```chezzi
xs := [10, 20, 30, 40]
print(xs[1])           # 20    — index
xs[1] = 99             # mutate in place
print(xs[-1])          # 40    — negative index counts from the end
xs[-1] = 0             # negative index works as an assignment target too
sub := xs[1..3]        # slice: a Range value → [99, 30]
print("hello"[0..2])   # he    — strings slice too (→ a new str)
print(xs[1..99])       # [99, 30, 0]   — slice bounds are clamped (no panic)
print(xs[2..])         # [30, 0]       — open end (defaults to len)
print(xs[..2])         # [10, 99]      — open start (defaults to 0)
print(xs[..])          # full copy
print(xs[0..=2])       # [10, 99, 30]  — inclusive end
print(xs[(0..4).by(2)])     # [10, 30]  — .by adds a step
print(xs.reversed())   # [0, 30, 99, 10]  — a NEW list
print(xs[-2..])        # [30, 0]       — negative bounds count from the end
```

Slicing takes a `Range` value: `xs[a..b]`, `xs[a..]`, `xs[..b]`, `xs[..]`, or any `Range` (`xs[r]`,
`xs[(a..b).by(step)]`). One function resolves it against a length, for `List`, `str`, `bytes`,
`bytearray` and `ConcurrentList`:

1. A missing start is `0` and a missing end is `len` (for a negative step: `len - 1` and "before
   index 0", as CPython).
2. A negative bound `b` becomes `b + len`.
3. An inclusive end adds one after step 2 (for a negative step it subtracts one).
4. Both bounds clamp to the sequence.
5. A start at or past the end gives an empty result.

With `xs = [10, 20, 30]`: `xs[-2..]` is `[20, 30]`, `xs[0..=-1]` is `[10, 20, 30]`, `xs[2..1]` and
`xs[-1..0]` are `[]`, `xs[1..99]` is `[20, 30]`.

- A plain index is strict: `xs[-4]` faults, and `xs[-100]` on a short list is
  `index -100 out of bounds (len N)`. A slice bound `xs[-100..]` clamps (Python's asymmetry).
  Negative indexes work as assignment targets. `xs.get(-4)` gives `None` where `xs[-4]` faults, and
  `xs.set(i, v)` gives `false` where `xs[i] = v` faults.
- A `step` of `0` cannot be built (`Range() step cannot be zero`).
- A subscript by a `Range` is a slice, or a key lookup on a `Map[Range, V]`. A type that declares both
  a range `slice` and an `index` whose key accepts a `Range` is the declaration error
  `a type takes a range as a slice or as a key, not both`. A `Map` has no `slice`, so `m[0..3]` is a
  key lookup.
- `xs[a..b] = v` is the check error `cannot assign to a slice`.
- `List[T]` slices to `List[T]`, `str` to `str`. Indexing and slicing are protocols, so custom types
  opt in (`Index`/`IndexSet`/`Slice` in §7b). A user `Slice` impl is `slice(self, r: Range) -> R` (the
  parameter is named `r`); `return self.items[r]` gives the standard result.
- `reversed()` returns a NEW value on `List`, `str`, `bytes` and `bytearray`; `reverse()` changes in
  place and exists on `List` and `bytearray` only.

## 6c. Comprehensions

```chezzi fragment
[x * 2 for x in xs]              # list: map each element
[x for x in xs if x > 0]         # list: with an `if` guard
[i for i in 0..10]               # over a range (any iterable works)
{x % 3 for x in xs}              # set: duplicates collapse
{k: v * 10 for k, v in scores}   # map: `for k, v` binds a map's entries
[x + y for x in xs for y in ys]  # nested: cartesian product (ys inner-most, like nested for-loops)
[y for xs in xss for y in xs]    # nested: a later clause references an earlier clause's variable
[x for x in xs if x > 0 for y in ys]   # a guard may follow ANY clause (filters that clause)
```

- One or more `for` clauses, each binding a name or a tuple target (`for k, v in m`,
  `for a, (b, c) in xs`), each followed by optional `if` guards.
- Clauses nest like `for` loops (first outermost), so a later clause may use an earlier binding, and a
  guard after a clause filters at that level (Python semantics).
- Loop variables are scoped to the comprehension. The iterable is anything `for` accepts. Set elements
  and map keys must be `Hashable`.
- The element takes the declared element type, as in a literal: `xs: List[P[int]] = [S(i) for i in 0..3]`.
  A plain value is never wrapped: write `[?i for i in 0..3]` for a `List[int?]`.
