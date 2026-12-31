### Function values

A function is a value: bind it, pass it, return it, store it. Its type is `fn(int, str) -> bool`.

**Named arguments through a value.** They work only through a binding that certainly holds **one known function**. That is a
binding with no annotation that is never written again:

- `g := some_fn`, or `g := fn(...): ...`
- the name of a nested `fn`, or an alias of such a binding (`h := g`)
- a generic function with its types written: `g := f[int]`, `g := lib.f[int]`

```chezzi fragment
fn greet(name: str, greeting: str) { print(greeting, name) }

g := greet
g(greeting="Hi", name="Bob")     # "Hi Bob"
g("Bob", "Hi")                   # by position: works through every value

fn apply(f: fn(name: str)) {
    f(name="X")     # error: keyword arguments through a function value need a binding that holds one known function …
}
```

- Every other callee takes positional arguments only: a parameter, a list or map slot, a loop variable, a `match` binding,
  an annotated binding, a returned function (`mk(a)(x=1)`), a struct field (`h.f(x=4)`) and a tuple slot, also after
  `g := h.f`.
- A binding that is written anywhere, also later or in a nested function, takes none:
  `'h' is reassigned, so it may hold a function with different parameter names`.
- A name in a type is only a label: `fn(str)` and `fn(name: str)` are one type.
- Arguments run in the order of the parameters, and `defer` and `spawn` take names too.
- A builtin works the same: `p := print; p(1, 2, sep="-")`, `f := math.sqrt; f(x=4.0)`.

**Defaults through a value.** The call fills them like a direct call, also one in the middle: `h := f; h(1, c=9)` over
`fn f(a, b=2, c=3)`. A default that mentions a type parameter can be left out only [at the
end](03-operators-and-functions.md#default-and-named-arguments).

A type shows such a parameter as `int = …`. A function with a default fits a `fn(int) -> int` slot, but a function that
requires the argument does not fit a `fn(int = …) -> int` binding.

**When one function type fits another.** The function may take more than the slot gives, and return less than the slot
promises:

```chezzi fragment
fn idd(d: Dog) -> Dog: d
fn wide(a: Any) -> str: "{a}"
h: fn(Dog) -> Any = idd      # ok: a Dog is an Any
f: fn(int) -> str = wide     # ok: wide takes any value, also an int
g: fn(Any) -> Dog = idd      # error: g could get a value that is no Dog
["a"].map(crypto.sha256)     # ok: sha256 takes text or bytes
```

The type inside a container stays the same in both directions, because a function can write into it: `fn(List[Any])` does
not fit `fn(List[int])`, and `List[fn(Any)]` is no `List[fn(int)]`. A variadic parameter is a list too: `fn(...Any)` does
not fit `fn(...int)`.

`fn(...T) -> R` is the type of a Chezzi [variadic](03-operators-and-functions.md#variadic-parameters-name-t), and
`fn(T, ...) -> R` of a C variadic. The variadic part is last. `print` does not fit a `fn(Any)` slot.

A wrong number of arguments names the callee: `'h' expects 2 argument(s), got 1`, or `'closure'` when it has no name
(`fs[0](1)`).

**A generic function as a value** needs its type parameters fixed, by written types or by the type of the slot:

```chezzi
fn ident[T](x: T) -> T: x
fn pair[A, B](a: A, b: B) -> (A, B): (a, b)
fn applyit(f: fn(int) -> int, x: int) -> int: f(x)
fn getf() -> fn(int) -> int: ident     # the return type fixes T

g := ident[int]                        # fn(int) -> int
p := pair[str, int]                    # write all of them, or none
h: fn(int) -> int = ident              # the annotation fixes T
print(applyit(ident, 5))               # the parameter type fixes T
print([1, 2, 3].map(ident))            # the element type fixes T
```

- A slot that cannot match, a broken bound (`addone[str]` where `str` is not `Add`) and a wrong number of type arguments are
  errors.
- A default fixes T too: `fn run(f: fn(int) -> int = ident)`. An imported function works the same:
  `[1, 5, 3].fold(0, cmp.max)`.
- Inside `fn o[U]`, a slot of type `fn(U) -> U` fixes T to `U`.
- If the called function is generic itself, its other arguments, its written types or the slot fix its parameters first, in
  any order of arguments: `applyg(ident, 5)` and `applyr(5, ident)` over `f: fn(U) -> U`. The passed function can also fix
  the return type: `twop(text, 5)` over `fn twop[A, B](f: fn(A) -> B, a: A) -> B`.
- The call through the value costs the same as through any function value.

If nothing fixes it, the error is ``'ident' is generic and T is not determined here, so it cannot become a function value —
instantiate it (`ident[<T>]`), or give this position a concrete function type …``. Where the type may come from:

| Place | Fixed by |
|---|---|
| `g := ident` at module level | nothing: an error on that line |
| `g := ident` in a function, also inside a value (`b := Bx(ident)`) | a later use in the same scope (`g(5)`); without one, an error when the scope ends |
| beside another function in one expression: branches of an `if` or `match`, `??`, a literal, `==`, `in`, list `+`, `recover:` | the other one, if its type is known: `if c: inc else: g` |
| an argument of a call | the whole call: `[1, 2, 3].fold(0, pick)` |

- Two open generics together stay an error (`ident == ident`), and so does an argument that decides nothing:
  `print(take(ident))` for `fn take[U](f: U) -> int`, or `[1, 2].map(mk)` for `fn mk[T](n: int) -> List[T]`.
- An empty list reports nothing: `[].map(ident)` gives `[]`, and `[].fold(0, add)` gives `0`. An open type parameter of your
  own method is still an error.
- A slot cannot ask for a function that stays generic.

**A method as a value.** Name it through its type. A static method is an ordinary function. For an instance method, the
receiver is the first argument, with the name `self`:

```chezzi fragment
m := Bx[int].make      # fn(int) -> Bx[int], a static method
g := Bx[int].get       # call it as g(b)
type B = Bx[int]
m2 := B.make           # an alias; a type argument on it is `already fixes its type arguments`
```

The type may be imported or written with its module, and its type arguments may be left out where the slot fixes them.

| Not a value | Error |
|---|---|
| `b.get` | `a bound method is not a value` |
| `Show.show`, of a protocol | `a protocol method is not a value` |
| `str.upper`, `Channel[int].close` | `a native method is not a value` |
| a type name: a struct, an enum, an alias, `int`, `List`, `Self`, a variant with a payload (`E.V`) | `'E.V' is a type, not a value — constructors are not values: …` |

A constructor is not a value (in Python it is). Wrap it: `[1, 2].map(fn(e): E.V(e))`. A variant with no payload (`E.A`) is a
value.

**`?` inside a closure** goes to the closure, not to the function around it, so the closure must write a `-> T!` or `-> T?`
type:

```chezzi fragment
fn parse(s: str) -> int!: ...
rs := ["2"].map(fn(s: str) -> int!: ?(parse(s)? * 2))
```

## 6. Control flow

```chezzi fragment
if x > 0 {
    print("pos")
} elif x == 0 {
    print("zero")
} else {
    print("neg")
}

for i in 0..10 {}         # 0 to 9
for i in 0..=10 {}        # 0 to 10
for i in (10..0).by(-1) {}   # 10, 9, … 1
for item in items {}      # a list
for k, v in counts {}     # a map gives (key, value) pairs, in insertion order
for kv in counts {}       # the pair as one tuple
for k in counts.keys() {} # only the keys
for a, b in pairs {}      # any tuple element unpacks (§2)

while cond {
    cond = step()
}
```

`break` leaves the innermost loop. `continue` goes to its next step.

### Ranges

A range is a value of type `Range`, in scope in every module. You can bind it, pass it, store it, send it to a task and
iterate it more than once.

```chezzi
r := 0..3
print(r, 3 in r, r.len())      # 0..3 false 3
print(List.from_iter(r))       # [0, 1, 2]
print(r == 0..3, {r: "a"})     # it has == and a hash, so it can be a map key
print((0..10).by(3))           # Range(0, 10, 3): how a range with a step prints
```

| Form | Meaning |
|---|---|
| `a..b` `a..=b` `..b` `a..` `..` | without or with the end; a missing bound is open |
| `(a..b).by(step)` | keeps the bounds; a negative step counts down: `(3..0).by(-1)` gives 3, 2, 1 |
| `Range(?a, ?b, step=1, inclusive=false)` | the constructor; each bound is an `int?`, so `Range(?a)` is `a..` |

- The fields are `start: int?`, `end: int?`, `step: int` and `inclusive: bool`.
- `.by(0)` faults: `Range() step cannot be zero`.
- `for i in 5..` runs until a `break`, or faults with `integer overflow in Add` at the largest `int`. `List.from_iter(5..)`
  runs until the memory is full. `3 in 5..` and `xs[5..]` work.
- A range with no start cannot be iterated: `a range with no start cannot be iterated`, at run time. `len()` needs both
  bounds: `len() needs a range with a start and an end`.
- `a()..b()` runs `a()` first.
- Write the range in the `for`: `for i in 0..n` is about 15 to 35 times faster than `for i in r` over a range value.

### Changing a collection while you iterate over it

`for`, a comprehension, `.iter()`, `T.from_iter(xs)` and the list callbacks (`map`, `filter`, `fold`, …) read the collection
as they go. None of them copies it.

| Collection | What the walk gives |
|---|---|
| `List`, `bytearray` | the items it holds now, up to the length it had at the start; it stops early when the list gets shorter |
| `Map`, `Set` | each entry it had at the start, once; an entry removed before its step is skipped, a new entry is not visited, and a value is the one of the moment |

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

- Python differs: it also visits items that a loop appends, and raises an error when a `dict` changes size.
- You may remove an entry in its own step. A key that is removed and added again is a new entry.
- `min`, `max`, `min_by` and `max_by` work on a copy.
- A callback of `sort`, `sort_by` or `sort_by_key` must not change the list: `list modified during 'sort_by'` is the fault.

### Iterators, `Iterable[T]` and `Iterator[T]`

`for` takes a collection, a range, a channel, a generator, and every type that lists one of the two protocols of `std.iter`:

| Protocol | Method | Meaning |
|---|---|---|
| `Iterator[T]` | `next(self) -> T?` | a cursor: one value for each call, then `None` |
| `Iterable[T]` | `iter(self) -> Iterator[T]` | can give a cursor; every `Iterator` is one, and gives itself |

```chezzi
import Iterable, Iterator from std.iter

struct Counter(Iterator[int]) {
    n: int
    limit: int
    fn next(self) -> int? {
        if self.n >= self.limit { return None }
        self.n += 1
        return ?(self.n - 1)
    }
}

fn total(xs: Iterable[int]) -> int {
    n := 0
    for v in xs { n += v }
    return n
}
print(total(Counter(0, 5)), total([1, 2, 3]))      # 10 6

fn first_or[S: Iterable[T], T](xs: S, default: T) -> T {
    for x in xs { return x }                       # T comes from the element type
    return default
}
print(first_or("hi", "?"))                         # h
```

The bounds and what they accept are in [§7b](08-protocol-hooks.md#iteration-iterablet-and-iteratort). For lazy steps such as
`Take` and `Mapped`, write a struct over an `Iterator`: see
[`iter_adapters.chz`](../../../examples/basics/iter_adapters.chz).

**`.iter()` gives a cursor over any collection.** A map gives `(key, value)` pairs, a `str` gives strings of one character,
`bytes` and `bytearray` give an `int` of 0 to 255, and a channel receives one value for each `next()`.

```chezzi
it := {1: "a", 2: "b"}.iter()
print(it.next())                       # (1, 'a')
print(List.from_iter(it))              # [(2, 'b')]: the rest
print(it.next())                       # None
```

- `(0..5).iter()` gives a cursor over the values of a range. They are fixed at the start: a later change of the range,
  also in a `for` over it, does not change them.
- A cursor holds the collection and a place in it. It reads each item at its `next()`, by the rule of [the section
  above](#changing-a-collection-while-you-iterate-over-it).
- A finished cursor stays finished, also when the collection grows. Call `.iter()` again for a new pass; the compiler does
  not check a second pass over a used cursor.
- `for` and `from_iter` move the cursor itself, so after a `break` the rest is still there.
- A task that gets a cursor shares it: its `next()` moves the cursor of the parent too.

### Generators (`yield`)

A function with a `yield` is a generator. A call returns an `Iterator[T]` that has not started. Each `next()` runs the body
to the next `yield`.

```chezzi
import Iterator from std.iter

fn count_up(n: int) -> Iterator[int] {     # the return type is required
    i := 0
    while i < n {
        yield i
        i = i + 1
    }
}
for x in count_up(3) { print(x) }          # 0, 1, 2
```

- Every `yield` must have the type `T`. An `int` does not become a `float`, and a type is never guessed from the `yield`s.
- A method can be a generator. A bare `return` ends it early.
- `defer`, `spawn`, `parallel` and `wait` are errors inside one: `'defer' is not allowed inside a generator body: …`.
- A wait inside the body, for example on a channel, makes the task that called `next()` wait.
- The body counts toward the call depth: endless recursion is `maximum call depth (10000) exceeded (infinite recursion?)`.
- Tasks share a generator. A `next()` while another task, or the generator itself, runs it faults:
  `generator already running`.
- More: [`generators.chz`](../../../examples/basics/generators.chz).

### The empty body: `{}`

`{}` is an empty body, for every construct that takes statements. There is no `pass` (it is an ordinary name).

```chezzi
fn todo() {}            # returns `()`
for _ in 0..3 {}
noop := fn() {}
protocol Top {}         # a marker
struct Unit {}          # no fields: `Unit()`
```

- A `wait` and an `enum` need at least one member: `empty enums are not supported; an enum needs at least one variant`.
  Methods or tests alone are not enough.
- An arm of a `match` that is used as a value needs a value, so `{}` is an error there.
- An empty protocol is a **marker**: a type satisfies `Top` only when it lists it (`struct S(Top)`). Only
  [`Any`](03-operators-and-functions.md#any-the-top-type) accepts everything.
- Two `Unit()` are equal, and one prints as `Unit()`. As a map key or set element it needs `Hashable`, like any struct. Each
  `Unit()` takes memory.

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

- The warning reads the declared return type of the called function, method or function value. A generic result that happens
  to be `()` does not warn (`id(())`), nor does the body of a closure (`xs.map(fn(n): log(n))`).
- When the slot has another type, you get only the error: `x: int = log("a")` is `cannot assign () to variable of type int`,
  and `1 + print("hi")` is `cannot apply + to int and ()`.

## 6b. Indexing & slicing

```chezzi
xs := [10, 20, 30, 40]
print(xs[1], xs[-1])        # 20 40: a negative index counts from the end
xs[-1] = 0                  # also as a target
print(xs[1..3])             # [20, 30]
print(xs[2..], xs[..2])     # [30, 0] [10, 20]
print(xs[..])               # a full copy
print(xs[0..=2])            # [10, 20, 30]: with the end
print(xs[(0..4).by(2)])     # [10, 30]
print(xs[-2..], xs[1..99])  # [30, 0] [20, 30, 0]: a bound past the end is cut
print("hello"[0..2])        # he
```

**An index is strict, a slice is not.** `xs[-100]` on a list of 3 faults with `index -100 out of bounds (len 3)`, and
`xs[-100..]` is the whole list. `xs.get(i)` gives `None` and `xs.set(i, v)` gives `false` where `xs[i]` faults.

**A slice takes any `Range` value**, also `xs[r]`, and gives a new value of the same type. The rule is the same for `List`,
`str`, `bytes`, `bytearray` and `ConcurrentList`:

1. A missing start is `0` and a missing end is the length. With a negative step, they are the last item and "before the
   first item".
2. A negative bound `b` becomes `b + len`.
3. `..=` then includes the end, so `xs[0..=-1]` is the whole list.
4. Both bounds are cut to the sequence.
5. A start at or past the end gives an empty result: `xs[2..1]` and `xs[-1..0]` are `[]`.

- `xs[a..b] = v` is `cannot assign to a slice`.
- A `Map` has no slice: `m[0..3]` looks up the key `0..3` in a `Map[Range, V]`.
- `reversed()` gives a new value on `List`, `str`, `bytes` and `bytearray`. `reverse()` changes in place, on `List` and
  `bytearray` only.
- Your own type gets `[]` from `Index`, `IndexSet` and `Slice` ([§7b](07-protocols.md#indexing-slicing-and-membership)). The
  slice method is `slice(self, r: Range) -> R`, and `return self.items[r]` gives the rule above. A type with a `slice` and
  an `index` that takes a `Range` is an error: `a type takes a range as a slice or as a key, not both`.

## 6c. Comprehensions

```chezzi fragment
[x * 2 for x in xs]              # a list
[x for x in xs if x > 0]         # with a guard
{x % 3 for x in xs}              # a set
{k: v * 10 for k, v in scores}   # a map
[x + y for x in xs for y in ys]  # every pair: the clauses nest like `for` loops, the first is the outer one
[y for row in rows if row.len() > 0 for y in row]   # a guard after any clause; a later clause uses an earlier name
```

- Each clause takes what `for` takes: any iterable, and a tuple target (`for k, v in m`, `for a, (b, c) in xs`).
- The loop names exist only inside the comprehension.
- Set elements and map keys must be `Hashable`.
- The element takes the declared type, as in a literal: `xs: List[P[int]] = [S(i) for i in 0..3]`. A plain value is never
  wrapped: write `[?i for i in 0..3]` for a `List[int?]`.
