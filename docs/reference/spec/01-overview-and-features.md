# Chezzi — Language Design Spec

Chezzi is a fast, statically typed scripting language that feels like Python and is built by hand in Rust. This chapter is an
overview of the language. Each section links to the chapter with the full rules. Build status:
[`PROGRESS.md`](../../../PROGRESS.md).

## Goals (ranked)

1. **Self-contained**: the lexer, parser, type checker, VM and GC are built by hand on Rust `std` only.
2. **Usable tool**: a fast bytecode VM, and real modules so that a program can have many files.
3. **LLM-friendly**: static types, explicit signatures, machine-readable compiler errors, a small regular grammar.

## Locked decisions

| Decision | Choice |
|----------|--------|
| Implementation host | Rust |
| Execution model | one bytecode stack VM, with a JIT that is on by default |
| Type system | static. Parameter types are written. A block body writes its return type, an inline expression body takes the type of its expression. Locals are inferred |
| Surface syntax | `{ … }` holds statements, `:` takes one expression, the rest feels like Python |
| Errors | values: `T!E`, `T?` and `?`. No hidden control flow |
| Code organization | structs, methods and nominal `protocol`s (a type lists what it conforms to), as in Rust. No classes, no inheritance |
| Memory | mark-sweep garbage collector; scalars are not heap objects |
| Name / extension / command | Chezzi / `.chz` / `chezzi run foo.chz` |

## Language v1 — feature set

**Core:** `int`, `float`, `bool`, `str`, `bytes`, `List[T]`, `Map[K, V]`, `Set[T]`, tuples, `fn`, `struct`, `enum`,
`if`/`else`, `for`/`while`, closures (`fn(x): x * 2`), and the carriers `T?` and `T!E` with `?`.

**Also in the language:** generics and nominal protocols (operators, embedding, static requirements), generic enums, methods
on structs and enums, static methods, iterators and `yield` generators, comprehensions, `match` with guards and ranges,
slicing, `defer` and `recover`, [concurrency](../concurrency/01-model.md), [macros](../syntax/16-macros.md), [C
FFI](03-semantics-and-conversions.md#native-ffi) and an in-language [test framework](../syntax/11-testing-and-entry.md)
(`assert`, `test "name" { }`, `chezzi test`).

**Not in the language, by design:** classes and inheritance; variadic generics (`Foo[T...]`); spread syntax (`[*a, *b]`,
`{**m}`, `f(*args)`: use the operators and methods of lists and maps); big integers.

**Not there yet:** a package registry, and a native (ahead-of-time) compiler.

### Carriers: `T?` and `T!E`

Full rules: [errors](../syntax/10-errors.md) and [types](../syntax/02-variables-and-types.md#built-in-types).

- They are ordinary enums from the prelude, so `match` checks them for missing cases as it checks your own enum. You write
  the types `T?` and `T!E`, the values `?x`, `!e` and `None`, and the patterns `?v`, `!e` and `None`.
- `T!` is `T!Error`. `!E` is `()!E`: such a fn succeeds with a bare `return` or by reaching its end. Error messages print
  these short forms (`int?`, `str!IoErr`, `int!`, `!E`).
- `e` in `!e` must satisfy `Error`.
- A fn with no result returns `()`, an ordinary value of the type `()`. `None` means only "absent" and is no type.
- **Nothing wraps on its own.** A plain `T` at a typed slot (binding, assignment, argument, field, element, `return`,
  `yield`, default) is an error; write `?x`. This holds also for an argument to a parameter with a default. A value that is a
  carrier already is not wrapped again, there is no `int` to `float` step, and a slot with an open type parameter does not
  wrap.

### Enums, structs and `match`

Full rules: [enums and match](../syntax/09-enums-and-match.md), [structs](../syntax/05-structs.md).

- `match` works on enums, `int`, `float`, `str`, `bool`, tuples and structs, and must cover every case. A `float` literal
  compares by `==`. An `int`, `float` or `str` match needs a `_`; `true | false` covers a `bool`.
- A variant is written `Enum.Variant` as a value, a constructor and a pattern, so two enums may share a variant name. A bare
  variant name is an error unless the file [imports it](../syntax/14-imports.md#variant-import):
  `import Red, Green from Color`. `?x`, `!e` and `None` stay bare.
- A struct pattern takes the fields in declaration order: `Point(x, y)`. One arm that only binds covers the struct.
- Patterns nest (`?None` matches an inner `None`). In `p1 | p2` each side binds the same names. An or-pattern of all variants
  needs no `_`.
- `S(..)` only sets the fields. A constructor with logic is a static method, `S.new(..)`. A module `fn` with the struct's
  name is an error.
- `type UserId = int` is a transparent alias. A tuple `(1, "a")` has a fixed length and cannot change.

### Strings and literals

Full rules: [strings](../syntax/12-strings.md), [literals](../syntax/01-lexical-and-literals.md#2-literals).

- `"hi {name}, sum {a + b}"` interpolates. A Python-style format spec follows a `:`:
  `{expr:[[fill]align][sign][z][#][0][width][grouping][.precision][type]}`, for example `{f:.2f}`, `{n:04d}`, `{255:x}`. The
  types are `d f F x X b o e E g G %`.
- Width and precision are at most 4096. An unknown type, or a type that does not fit the value, is a compile error.
- An expression with its own `:` needs parentheses in a hole: `{(if b: 1 else: 2):>5}`.
- A plain float prints as in CPython (`NaN` is the one difference).
- Literals: `42`, `0xFF`, `0b1010`, `0o17`, `1_000`; `3.14`, `1e3` (an exponent makes a float); `"…"`, `'…'`, `"""…"""`,
  `'''…'''` with the escapes `\n \t \r \\ \" \' \0 \u{HEX}`; raw `r"…"` (no escapes, no interpolation).
- Inside `[]`, `()` and a map or set literal a line break is white space, and one trailing comma is allowed: `[1, 2,]`. A
  lone comma is an error. `(x)` is `x`; `(x,)` is a tuple of one.

### Operators and assignment

Full rules: [operators](../syntax/03-operators-and-functions.md#4-operators--precedence),
[assignment](../syntax/02-variables-and-types.md#3-variables--types).

- `x in xs` tests an element of a list or set, a key of a map, a part of a string, or calls the `contains` of a type that
  lists `Contains[Item]`.
- `x OP= v` is exactly `x = x OP v`, for `+ - * / % & | ^ << >>`. The bit operators take `int`; `& | ^` also take two sets.
- **An operator returns a new value and never changes an operand.** After `ys := xs; xs += [2]`, `ys` has its old items
  (CPython's `list +=` changes them). To change a collection in place, call a method: `xs.push(v)`, `xs.extend(ys)`. A `+`
  hook of your own type can change `self`, but should not.
- `a, b = b, a` swaps. Every assignment runs its right side first, as Python does, also `obj[i] = v` and `obj.f = v`.

### Functions

Full rules: [functions](../syntax/03-operators-and-functions.md#5-functions), [function
values](../syntax/04-function-values-and-control-flow.md#function-values).

- **Variadic:** `fn f(...xs: T)` collects the extra positional arguments in a `List[T]`. One per signature, with an element
  type and no default. Every parameter after it is keyword-only, and required if it has no default. A variadic is part of the
  fn type, so a call through a value packs its arguments too.
- **`Any`** is the type that every value satisfies (`print(...args: Any)`). It has no methods, and there is no cast from
  `Any` back to a type. Your own empty protocol is a marker that a type must list.
- **Named arguments through a value** (`g := greet; g(name="Bob")`) work only when the binding holds one known function: a
  `:=` of a fn or closure, or a nested `fn`, never reassigned. That call also fills the defaults. Labels are not part of the
  type: `fn(str)` and `fn(name: str)` are the same.
- **`panic(msg)`** raises a fault: `defer`s run, a `recover` catches it as `!e`, and with no `recover` it ends the program.
- **`recover`** catches any run-time fault below it and gives a `T!Error`.
- **`-> never`** is the return type of a fn that never returns (`panic`, `os.exit`, your own `die`). A call of it leaves its
  block and fits every type.
- **Capture is by reference**, for a closure, a `defer` and a `spawn`: reads and writes go to the same variable. A captured
  loop variable is a new one in each step. See [closure
  capture](../syntax/02-variables-and-types.md#closure-capture--uniformly-by-reference).

### Concurrency

Tasks share one heap, as goroutines do: a task gets the parent's values by handle, its writes are seen after the join, and
two tasks that write one value with no join, `Channel` or box between them race. A race is a bug of the program.

- `spawn` directly in a `parallel` block is joined at the end of the block. Any other `spawn` is a daemon: nothing waits for
  it, and it ends when `main` ends.
- `Channel[T]()` has no limit, `Channel[T](0)` hands over directly, `Channel[T](n)` holds n values. `Shared[T]` is a box with
  a guard. `std.concurrency.executor` is a pool.
- `--threads=N` or `CHEZZI_THREADS` sets the number of CPU workers; `0` is all cores.
- One `print` is one write, so lines never mix. The order of lines from different tasks can differ from run to run.
- A cancel ends a task at a loop step or a wait, never inside a `defer`. See [cancellation](../concurrency/04-cancel.md).

Start at [`concurrency.md`](../concurrency/01-model.md).

### Generators and iterators

Full rules: [generators](../syntax/04-function-values-and-control-flow.md#generators-yield), [iteration
protocols](../syntax/08-protocol-hooks.md#iteration-iterablet-and-iteratort).

- A `fn` with `yield` is a generator. A call returns an `Iterator[T]`, and the annotation is required:
  ``a generator function (one that uses `yield`) must declare a return type of `Iterator[T]` ``. Every `yield` must fit `T`;
  `yield 1` in an `Iterator[float]` is an error.
- A generator is one object for all tasks that hold it. A `next()` while it runs already, from its own body or from another
  task, is the fault `generator already running`, which `recover` catches.
- A generator whose body faulted is closed: a later `next()` gives `None`.
- `Iterable[T]` promises `iter() -> Iterator[T]`; `Iterator[T]` also has `next() -> T?`. Every iterator is iterable: its
  `iter()` returns itself. All built-in collections have `iter()`: a map gives `(key, value)` pairs, a `str` gives
  characters, `bytes` and `bytearray` give `int`s.
- `Iterable[T]` is a bound and also a parameter type. It is invariant: a `List[int]` value is no `Iterable[Any]`, but a new
  literal takes the type of its slot (`x: Iterable[Any] = [1, "a"]`).
- Each `iter()` starts again, but a cursor at its end gives nothing on a second pass. The compiler does not check this.
- For a lazy sequence, write a struct that wraps an `Iterator[T]`, or use `std.iter`.

### Syntax sketch

```chezzi
import std.math

fn add(a: int, b: int) -> int {        # a block body writes its return type
    return a + b
}

name := "chezzi"
print("hi {name}")                     # interpolation

struct Point {
    x: int
    y: int
    fn dist(self) -> float {           # method
        return math.sqrt((self.x*self.x + self.y*self.y).into[float]())
    }
}

enum Shape {
    Circle(int)
    Square(int)
}

fn area(s: Shape) -> float {
    match s {                          # must cover every variant
        Shape.Circle(r) { return 3.14 * r * r }
        Shape.Square(n) { return (n * n).into[float]() }
    }
}

fn safe_div(a: int, b: int) -> int! {
    if b == 0 {
        return !"divide by zero"
    }
    return ?(a / b)
}

fn main() -> int! {                    # a fn that uses `?` returns `T!E` or `T?`
    r := safe_div(10, 2)?              # `?` returns the error from main
    nums := [x * 10 for x in [1, 2, 3, 4] if x % 2 == 0]   # [20, 40]
    print(nums)
    return ?r
}

_ := main()?                           # nothing calls `main` for you; an error here ends the program with code 1
```

**`{}` is the empty body.** There is no `pass` statement (`pass` is an ordinary name). A fn with an empty body returns `()`.
An empty `protocol` is a marker. An empty `struct` is legal: `Name()` makes one, it prints as `Name()`, two are equal, and it
is no map key without `hash` and `eq`. An `enum` needs at least one variant. See [the empty
body](../syntax/04-function-values-and-control-flow.md#the-empty-body-).

**Entry model.** A program runs from top to bottom, and `main` is an ordinary function. Full rules: [program
entry](../syntax/11-testing-and-entry.md#9b-program-entry--there-is-no-automatic-main).

- `chezzi run <file>` runs only the top level of the file.
- `chezzi run` with no file runs the `[project] entrypoint` of `chezzi.toml`: a dotted module path, and with `:function` it
  then calls that function (`"src.main:main"`). A name that the module does not bind is an error before any code runs. A name
  that is no function is a run-time error.
- `?` is legal at the top level and in a fn that returns `T!E` or `T?`, so not in a fn that returns `()`, `main` included.
- Two things end the program with `unhandled error: …` and code 1: a top-level `?` on an `!e` or `None`, and an entry
  function that returns one. The position is where the entry function is declared, or `line 1, col 1` when the entry is a
  closure or a native fn.
- A `T!E` or `T?` that a statement does not use is dropped, and `chezzi check` [warns](../syntax/10-errors.md). Bind it
  (`r := …`) or discard it (`_ := …`).
