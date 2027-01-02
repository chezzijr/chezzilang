## 3. Variables & types

```chezzi fragment
x := 5                 # declare, the type is inferred (int)
name: str = "chezzi"   # declare with a type
x = 6                  # assign
x += 1                 # compound assignment
a, b = b, a            # several targets: swap
```

A parameter always needs a type annotation (§5). A binding may leave it out.

**Evaluation order.** In `place = value` the value runs first, then the parts of the place: `obj` and `i` in
`obj[i] = value`. A compound assignment reads the place first: `xs[k()] += g()` calls `k`, then `g`. Python has the same
order.

**Compound assignment.** `x OP= v` means `x = x OP v`, on a variable, a list element, a struct field and a map value.

- The operators are `+= -= *= /= %=` for numbers (`+=` also for `str` and lists) and `&= |= ^= <<= >>=` for `int` (`& | ^`
  and `-` also for two sets).
- It works for every type whose operator makes `x OP v` and the assignment legal, for example a struct with `add`. An `int`
  variable does not take `/= 2.0`, because the result is a `float`.
- The index runs once: `t[f()] += 1` calls `f` once.
- On your own type, `obj[k] = v` and `obj[k] += v` need `Index` and `IndexSet` with the same key and value types
  ([protocols](07-protocols.md#indexing-slicing-and-membership)).

**Several targets.** The right side runs whole, then the values are stored from left to right. A target is a variable, a list
element, a struct field or `_`. The right side is a value list or one tuple. A compound operator with several targets is an
error.

```chezzi fragment
data[0], data[1] = data[1], data[0]
p, q, r = r, p, q
a, b = compute()       # compute() returns (int, int)
```

### `const T` — immutable bindings

`const` in the type makes the name impossible to reassign. The value is any expression, and it runs once at run time.

```chezzi fragment
PI: const float = 3.14159
PI = 3.0                      # ✗ cannot reassign const binding 'PI'

xs: const List[int] = [1, 2]
xs.push(3)                    # ✓ const freezes the name, not the object
xs[0] = 9                     # ✓
xs += [4]                     # ✗ every compound form rebinds the name; use xs.extend([4])
```

- It is allowed on a local or a module global with one name and a written type. On a parameter, a `:=` or a destructuring it
  is a parse error.
- A const cannot be declared again in the same scope, also not with `:=` (in a function:
  `cannot re-declare const binding 'x'`). An inner scope may shadow it.
- It stays const for a module that imports it: `import PI from m; PI = x` and `m.PI = x` say
  `it is declared const in module 'm'`. The same holds for `math.PI`. An importer cannot assign any imported global, const or
  not.
- Another module can call a closure global (`g := fn(a: int, b: int) -> int: a - b`) only with positional arguments, because
  `m` may reassign `g`: `m.g(a=1, b=2)` is the error
  `keyword arguments through a function value need a binding that holds one known function`. Inside `m` it works, and a `fn`
  works from every module.

#### The blank identifier `_`

- `_ := e` and `_ = e` run `e` and drop the value, any number of times and with any types. This also silences the warning
  about a dropped `T!E`.
- `_` skips a slot in a `for`, a comprehension, a `match` pattern and an unpacking: `a, _ = (1, 2)`, `_, b[0] = t`.
- Reading it is an error: `cannot use '_' as a value`. Only a parameter named `_` is an ordinary name.

#### Unused locals warn

A `:=` or typed binding in a function or a block, a nested `fn`, or a `for` variable that nothing reads gives a **warning**.
The exit code does not change.

```chezzi
fn total(xs: List[int]) -> int {
    total := 0
    for x in xs {
        total := total + x    # a typo for `=`: a new binding in each step
    }
    return total              # 0
}
```

```
unused variable 'total': it is never read; prefix it with '_' if that is intended
function 'f' is never used; prefix it with '_' if that is intended
```

- A plain `x = e` is not a read. `x += e` is one.
- A use in a closure, a `defer`, a `spawn`, a nested `fn` or a string (`"{x}"`, `"{s:<{w}}"`) is a read. A nested `fn` that
  only calls itself is still unused.
- These never warn: a parameter, a `match` or `wait` binding, a comprehension variable, and a module global. An unused import
  has [its own warning](14-imports.md#unused-imports-warn).

#### Declaring one name twice at module level

A module declares each name once, in any order: a `fn`, an `extern` fn, a `:=` or typed binding, an import, a `struct`,
`enum`, `type` or `protocol`. A second one is an error: `variable 'x' is already defined`, `type 'P' is already defined`,
`'PI' is already imported`. So a type and a function never share a name; write a constructor with logic as a static
`S.new(...)` (§7a).

```chezzi fragment
x := 1
x := 2          # ✗ variable 'x' is already defined
x = 2           # ✓ assignment
ord := 3        # ✓ a builtin name is free to use

fn f() {
    y := 1
    y := "9"    # ✓ in a function or a block this is a new binding
}
```

- In a function or a block, a new `y` may have another type, and a closure made before it keeps the old one. The body of a
  top-level `if`, `for` or `while` is such a block.
- A name in an inner scope (a parameter, a local, a nested `fn`) shadows any outer name, an imported or a builtin one too.
- One target or parameter list binds a name once. `a, a := (1, 2)` and `for a, a in xs` are
  `identifier 'a' is bound more than once in this pattern`; for `fn g(a: int, a: int)` it ends with `in this parameter list`.
  `_` may repeat.

#### A binder is not readable in its own value

The value of a binding cannot read the new name, also not inside a closure. Use a `fn` for recursion.

```chezzi fragment
fact := fn(n: int) -> int: if n == 0: 1 else: n * fact(n - 1)   # ✗ unknown name 'fact'

fn fact(n: int) -> int: if n == 0: 1 else: n * fact(n - 1)      # ✓ at top level or nested
f := fact                                                       # ✓ a fn is a value
```

In a function the name then means the outer one: `x := x + 1` reads the outer `x`, and a local
`print := fn(s: str): print(s)` calls the builtin. At module level the same `print := …` is an error
(`unknown name 'print'`).

#### What a module-level binding means

A function body sees every module-level binding, also one that is declared below it. A top-level statement sees only what
stands above it: `print(x)` above `x := 5` is `unknown name 'x'`, and `X = 7` above `X := 5` is
`cannot assign to undeclared variable 'X'`.

```chezzi
fn f() -> int {
    return x        # ✓ x is declared below
}
print(f())          # ✗ runtime error: 'x' is read before its initialization at line 5
x := 5
print(f())          # would print 5
```

- A read before the declaration has run is a runtime error. If a function assigns the global first, the read gives that
  value, and the declaration later sets it again.
- **A global's type must be known on its own line.** `xs := []` and `z := None` are errors at module level; write
  `xs: List[int] = []` and `z: int? = None`. A use in a function does not help, and a function above that reads `xs` reports
  `'xs' is declared below this function and its type is not known here`. A local may get its type from a later use
  ([Inference](12-strings.md#inference)).
- `x := f()` where `f` has no return type and returns `x` is an `initialization cycle` error. Annotate `x` or give `f` a
  return type; the read is then the runtime error above.
- `return` at module level is `'return' outside a function`.
- **An import must stand above every use of its name**, also a use in a function body, as in Go:
  ``'PI' is used before its `import` on line 2``. A name in a macro's output counts as used where the macro is called. A type
  name used above its import is fine.

### Closure capture — uniformly by reference

A closure, and a `spawn`, `parallel` or `defer` block, shares the variables it uses. It sees later writes, and its own writes
are visible outside. Locals and globals behave the same.

```chezzi
x := 10
f := fn() -> int: x
x = 20
print(f())          # 20
```

- A `for` variable is a new one in each step, unlike Python: closures made in `for i in [0, 1, 2]` give `0`, `1` and `2`. A
  variable from outside the loop stays shared.
- A task shares the variable too: `x := 0; parallel { spawn { x = x + 1 } }; print(x)` prints `1`. Two tasks that write one
  variable at the same time race. Use `Shared[T]`, `RwShared[T]`, `Atomic` or `Channel[T]` for that
  ([concurrency](../concurrency/01-model.md)).
- `fn(): n = n + 1` is a parse error, because an assignment is a statement. Write `fn() { n = n + 1 }`, a nested `fn`, or a
  `defer` or `spawn` block. A method call is an expression, so `fn(): xs.push(2)` works.
- To keep the present value, copy it: `snap := x`, and capture `snap`.

Demo: [`closure_capture_scopes.chz`](../../../examples/basics/closure_capture_scopes.chz).

### Nested function declarations

A `fn` inside a function or any block is a local function. It captures as a closure does, it may call itself, and it shadows
an outer function or builtin of the same name.

```chezzi
fn main() {
    n := 0
    fn fact(k: int) -> int: if k <= 1: 1 else: k * fact(k - 1)
    fn bump() {
        n = n + 1
    }
    bump()
    print(fact(5), n)      # 120 1
}

main()
```

- It is in scope only after its declaration, so two nested functions cannot call each other. Declare such a pair at the top
  level.
- It cannot be generic: `nested generic functions are not supported`.
- `fn` declarations nest at most **100** deep, and the outer one counts:
  `fn 'f100' is nested 101 deep; fn declarations nest at most 100 deep (declare it at an outer level)`.
- `struct`, `enum`, `protocol`, `type`, `import`, `extern` and `native` are top-level only:
  `struct must be a top-level declaration`.

**A change to a temporary copy warns.** A slice is a new list, so a change to it is lost. The program still runs.

```chezzi
grid := [[1], [2], [3]]
grid[0..2].push([9])       # warning: 'push' changes a temporary copy; the result is dropped: …
grid[0..2][0].push(9)      # fine: the element is shared with grid
print(grid)                # [[1, 9], [2], [3]]
```

- The full text ends with `bind the value to a name first, or call 'push' on the source`. A store (`grid[0..1][0] = [4]`)
  says `this write changes a temporary copy; the result is dropped: bind the value to a name first, or write to the source`.
- It covers a method that changes its receiver (`push`, `extend`, `sort`, `insert`, `remove`, `update`, …) and an index or
  field store, on: a slice, `.copy()` or another builtin method that returns a new container, an operator result (`xs + ys`),
  a comprehension, a literal, and a struct or variant constructor.
- It does not cover a method of your own struct, a type with its own `slice` or `set_index`, and `List[int]().push(1)`.
- An index is a place, not a copy: `grid[0].push(9)` and, with a `Map[Range, V]`, `m[0..3].push(9)` change the source.

### Built-in types

| Type | Example | Notes |
|------|---------|-------|
| `int` | `42` | 64-bit signed |
| `float` | `3.14` | 64-bit |
| `bool` | `true` | |
| `str` | `"hi"` | UTF-8 |
| `bytes` | `b"\x01AB"` | immutable bytes, [§2](01-lexical-and-literals.md#2-literals) |
| `bytearray` | `bytearray.from_iter([1, 2])` | mutable bytes, §2 |
| `List[T]` | `[1, 2]` | growable |
| `Map[K, V]` | `{"a": 1}` | keeps insertion order; `K` is any `Hashable` type |
| `Set[T]` | `{1, 2, 3}` | no duplicates, keeps insertion order; `T` is any `Hashable` type; empty is `Set()` |
| `(A, B)` | `(1, "a")` | tuple: fixed length, immutable |
| `T?` | `?x` / `None` | a value or nothing, §9 |
| `T!E` | `?x` / `!e` | a value or an error, §9; `T!` is `T!Error` |
| `!E` | `!e`, or a plain `return` | short for `()!E`: a call that can fail and gives no value; `!` is `()!` |
| `()` | `()` | the result of a function with no result; §5 |
| `fn(int) -> str` | `fn(n: int) -> str: "{n}"` | function |

- `()` is an ordinary type with one value: `x: () = ()`, `List[()]`, `Channel[()](1)`. It equals itself, it is `Hashable`, it
  prints `()`, and in JSON it is `null`.
- `fn(int)` and `fn(int) -> ()` are the same type. Before `?` or `!` it needs parentheses: `(fn(int))?`.
- `None` is a value, not a type. `x: None` is `` `None` is a value; the type is `()` ``, `-> None` is
  `` leave out `-> None`: a fn with no `->` returns `()` ``, and `-> None!str` is `` leave out `None`: write `!str` ``.
- An error message prints a type in the short form: `int?`, `str!IoErr`, `int!`, `!E`.
- After a type, `!=` is the type's `!` and then `=`: `y: int!= ?6`, a parameter `a: int!=?5`. `y: int!== 6` is a parse error.

**`??` or two `?`.** The spacing decides, as in Swift:

| written | means |
|---|---|
| `a ?? b`, `a??b`, `f()??-1` | the default operator: the same spacing on both sides, or an operand directly after `??` |
| `f()??`, `f()?? - 1` | `?` twice, then `- 1` |
| `a??!=b` | `(a?)? != b` |
| `int??`, `v: int??=None`, `List[int??]` | the type "optional `int?`" |
| `??x`, `?? x`, `? ??x`, `"{??x}"` | no value before it: wrap twice (`? ??x`: three times) |
| `x? ?? 1` | `x?`, then the default operator |
| `f()?..5`, `f()??.y` | `?` then `..`; `?` then `?.` |
| `a ??b` | lex error `'??' after a value takes the same spacing on both sides` |

An operand starts with a letter, a digit, a quote, `(`, `[`, `{`, or a `-` or `!` that is not part of `->`, `-=` or `!=`.

**No implicit wrap.** A plain `T` never becomes a `T?` or a `T!E` by itself. Write `?x` for a value, `!e` for an error and
`None` for nothing.

```chezzi fragment
fn f() -> int? {
    return 5      # ✗ expected return type int?, found int — write ?x (a plain value is never wrapped on its own)
}

fn g(n: int, t: int? = None) {}
g(1)
g(1, ?5)          # also g(1, t=?5)
g(1, 5)           # ✗ argument 2 of 'g': expected int?, found int — write ?x …
```

- This holds everywhere a type is expected: a binding, an assignment, an argument (a default changes nothing), a field, an
  element, a `return`, a `yield`, a closure body, a default value, also in generic code and through a function value.
- At `T??` the three values are `??5`, `?None` and `None`. A plain `5` gets the hint `??x`, and `?5` is an error too.
- An expression needs parentheses: `x: int? = ?(1 + 2)`. A closure is wrapped the same way:
  `cb: (fn(int) -> int)? = ?fn(a): a + 1`.
- A type argument does not wrap: `Box[int?](5)` and `c: Box[int?] = Box(5)` are errors; write `Box(?5)`.
  `fn f[T](x: T) -> T?: x` needs `?x`. `pick(5)` for `fn pick[T](x: T? = None)` is an error, and `pick(?5)` gives `T = int`.
  For `[]` name the type: `pick[List[int]](?[])`.
- An `int` does not become a `float?` either: `fn f() -> float?: 1` needs `?1.0`.
- A bare `return`, or the end of the body, still succeeds in a `!E` function.

**Join: siblings must have one type.** The branches of an `if` or `match` value, the sides of `??`, and the elements of a
list, set or map literal must agree. Nothing is wrapped to make them agree.

```chezzi fragment
w: int? = None
[w, 3]                        # ✗ list elements differ: int? vs int — write ?x for the plain int …
[None, 7]                     # ✗
[None, ?7]                    # ✓ List[int?]
x := if c: ?5 else: None      # ✓ int?
y := if c: a() else: !"e"     # ✓ int!str, when a() is an int!str
[[None], [7]]                 # ✗ None joins only a value next to it, not one inside another literal
```

- Two `T!E` values must have the same error type. A join never changes it.
- The right side of `??` has the type inside the left side: with `x: Error?`, `x ?? E1("a")` is an `Error`. A mismatch is
  `'??' sides have incompatible types: int and str`.
- A `None` or a bare `!e` with nothing beside it needs a type: `z: int? = None`. A local `z := None` may get it from a later
  `z = ?5` in the same scope; else it is an error at the binding.
- A set element is never a `T?` or a `T!E`, because they are not `Hashable`.

**No `int`→`float` widening at any slot.** An `int`, also a literal, is an error wherever a `float` is expected: a binding,
an assignment, an argument, a constructor, a `return`, a `yield`, a default, an element or a map value, a value for a
`Channel`, `Shared` or `Atomic`, a type parameter (`mx(1, 2.5)` with one `T`), a branch of an `if` or `match`, and a type
alias of `float`.

```chezzi fragment
x: float = 1              # ✗ cannot assign int to variable of type float — write 1.0 (or x.into[float]())
l: List[float] = [1.5]
l.push(3)                 # ✗ argument 1 of 'push': expected float, found int — write 1.0 (or x.into[float]())
[1, 2.5]                  # ✗ list elements differ: int vs float — write 1.0 (or x.into[float]())
```

- Write `1.0`, or `i.into[float]()` for a variable. A `float` where an `int` is expected is an error too.
- Arithmetic and comparison mix the two: `2 * 1.5` is `3.0`, `f += 1` and `i < f` work, and `1 == 2.3` is `false`.
- An `Any` slot keeps the `int`: `xs: List[Any] = [1, -2.5]` holds `1`.
- A protocol slot is another matter: `b: Box[Named] = Box(A())` works when `A` satisfies `Named`.
