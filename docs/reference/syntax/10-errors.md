## 9. Errors — `T!E` / `T?` + `?`

An error is a **value** that a function returns. There are no exceptions.

```chezzi
fn safe_div(a: int, b: int) -> int! {        # int! is int!Error
    if b == 0 {
        return !"divide by zero"             # an error
    }
    return ?(a / b)                          # a success
}

fn calc() -> int! {
    x := safe_div(10, 2)?     # `?` gives the value, or returns the error from calc
    y := safe_div(x, 0)?      # an error: calc returns here
    return ?(x + y)
}
```

| Type | Means | Values |
|---|---|---|
| `T?` | a `T` or nothing | `?x`, `None` |
| `T!E`, `T!` | a `T` or an error `E`; `T!` is `T!Error` | `?x`, `!e` |
| `!E`, `!` | an error or no value; short for `()!E` | `!e`; a bare `return`, the end of the body and `?()` are success |
| `()?` | `()` or nothing | `?()`, `None` |
| `T??` | an optional `T?` | `??x`, `?None`, `None` |

The success value of a `!E` is `()`, and it prints as `()`.

**`!e` builds an error.** The type of `e` must satisfy `Error`: `!5` is `int does not satisfy Error`. The `!` applies to the
whole call or field after it: `!wrap(e)`. A `!e` works everywhere a type is expected.

**`?x` builds a present or success value.** The expected type decides which: `?5` is an `int?` or an `int!E`.

- With no expected type, `y := ?5` is an `int?`. In a function, a later use in the same scope can make it an `int!str`:
  `take(y)` for `fn take(r: int!str)`. At module level its own line decides.
- Beside another carrier it takes that type: `r == ?2` with an `int!` in `r`.
- `w := !"disk"` with no later type is an error, and so is a `None` with nothing to type it. See [the type of a bare
  `!e`](03-operators-and-functions.md#what-the-compiler-infers) and
  [joins](02-variables-and-types.md#built-in-types).

**A plain value never wraps.** Write the `?` at every slot: a binding, an assignment (`s.f = ?5`, `xs[i] = ?5`,
`x, y = ?5, ?0`), an argument, a field, an element, also of a comprehension, a `return`, a `yield`, a closure body and a
default. The error names the fix: `write ?x (a plain value is never wrapped on its own)`.

| Code | Write |
|---|---|
| `f(1, 5)` for `fn f(n: int, t: int? = None)` | `f(1, ?5)` or `f(1)` |
| `fn f(t: int? = 5)` | `= ?5` |
| `x: int? = if c: 5 else: None`, also as an argument | `if c: ?5 else: None` |
| `x: int? = 1 + 2` | `?(1 + 2)` |
| `x: int?? = ?5` | `??5`, `?None` or `None` |
| `fn f() -> float?: 1` | `?1.0` |
| `fn f[T](x: T) -> T?: x` | `?x` |
| `[None, 7]` | `[None, ?7]`, a `List[int?]` |

A default changes nothing for an argument: `f(1, 5)` is an error for a function, a method, a struct field, a generic function
and a call through a function value.

In a function with no `->`, `return 5` is an error too. A set element or a map key cannot be a `T?` or a `T!E`, because they
are not `Hashable`. In a message `None` appears as itself (`cannot assign None to variable of type int`), and an unknown
element type as `?` (`List[?]`).

### The `Error` protocol

`Error` is built in and needs no import. `str` lists it, so `!"…"` always works. For an error with data, list `Error` in a
struct and write `error()`:

```chezzi
struct DbErr(Error) {
    code: int
    fn error(self) -> str {
        return "db error {self.code}"
    }
}

fn query() -> int!DbErr {
    return !DbErr(503)
}

match query() {
    ?row: print(row)
    !e: print(e.error(), e.code)      # db error 503 503
}
```

| Method of `Error` | |
|---|---|
| `error(self) -> str` | the message; you write it |
| `origin(self) -> Location?` | where the value became an error; every type that lists `Error` has it |

**The origin.** `Location` has the fields `line: int`, `col: int` and `file: str`.

```chezzi fragment
match e.origin() {
    ?o:   print("{o.file}:{o.line}:{o.col}")
    None: print("no origin")
}
```

- For a value it is the place of the first `!x`. A `?`, a later `!e` of the same error and a `recover` keep it. A struct or
  an enum value that is made once and returned as an error from two places names the first.
- Each `!x` of a `str` that is not an error yet makes a new error: with `MSG := "bad"`, each `return !MSG` has its own place,
  and `MSG` itself has none.
- For a caught fault it is the place that an uncaught fault prints. A fault inside a standard library function, such as an
  overflow in `AtomicInt.add`, has the place of your call.
- It is `None` for a value that never became an error, and for an `!x` or a `panic` inside the standard library, also the one
  of `x.unwrap()`. Your own `!e` of such an error sets it.
- `panic(e.error())` keeps the origin of `e` when `e` is a `str` or a caught fault. For a struct error the `panic` line is the
  origin, because `error()` builds a new `str`.
- Your type may have fields named `line`, `col`, `file` and also `origin`: `d.origin` reads the field and `d.origin()` calls
  the default. A field that holds a function wins: `d.origin()` calls it.
- Your own `fn origin(self) -> Location?` replaces the default, also through an `Error` value; `Error.origin(d)` still gives
  the recorded place. An `origin` with another signature answers only `d.origin()`.

### `?` returns the failure

`f()?` gives the value. On `None` or an error it returns that from the function around it.

- The function must return the same kind: a `T!E` for an error, a `T?` for a `None`. The error type must fit too:
  `'?' propagates error str, but the enclosing function's error type is D`.
- `?` in a function with no such return type is an error, also in `fn main()`:
  ``'?' used in a function that returns (), not a `T?` or `T!E` value``.
- At module level `?` takes both kinds. A failure ends the program with `unhandled error: <message>` and exit code 1.
- An entry function named in the manifest (`module:function`) may be `-> T!`. If it returns `!e` or `None`, `chezzi run`
  prints the same line and exits with code 1.
- Nothing else ends the program: a dropped or a bound failure does not.

### `?.` and `??`

```chezzi fragment
name := user?.name ?? "anon"     # on a T?: None if user is None, then the default
n    := fetch()?.len()           # on a T!E: `?`, then .len()
```

**On a `T?`**, `x?.field` and `x?.method(args)` give `None` for `None`. Else they use the value inside and wrap the result
again, so the result is a `T?`.

- A field that is a `T?` itself gives a `T??`. To go on, flatten it: `(u?.p ?? None)?.n`.
- A method with no result gives a `()?`. As a statement `c?.bump()` does not warn. The closure `fn(c): c?.bump()` returns that
  `()?`, so it does not fit a `fn(T)` slot; write `fn(c) { c?.bump() }`.

**On a `T!E`**, `x?.field` is `x?` and then `.field`: every rule of `?` applies, also in a `recover`, a `spawn` and a
`defer`. With `a: X?` and `a.b: Y!E`, `a?.b?.c` is an error, because `a?.b` is a `(Y!E)?`.

**On both**, a call takes type arguments (`r?.into[str]()`), and `h?.fs[k](10)` on a field indexes and then calls, as after
`.`. On another type it is ``'?.' applies to a `T?` or `T!E` value, found int``.

**`a ?? b`** gives the value inside `a`, or `b` when `a` is `None` or an error. The error is dropped, without a warning.

- `b` has the type inside `a`: with `x: Pair[Error, int]?`, `x ?? Pair(E1("b"), 3)` is a `Pair[Error, int]`.
- It groups to the right: `a ?? b ?? c` is `a ?? (b ?? c)`.
- On another type it is ``'??' applies to a `T?` or `T!E` value, found int``. `f()?.len() ?? 0` on a `T!E` is this error,
  because `f()?.len()` is an `int` already.
- The spacing decides between `??` and two `?` ([table](02-variables-and-types.md#built-in-types)).

### A dropped value warns

A `T?` or `T!E` that a statement does not use is lost, and the program goes on. `chezzi check` warns; the exit code does not
change:

```chezzi
fn g() -> int! { return !"E" }
g()              # warning
_ := g()         # no warning
```

```
the `int!` value returned by 'g' is discarded — bind it (`r := g()`), or discard it explicitly (`_ := g()`)
```

A call with arguments and a method call show `r := …`.

| Warns | Does not warn |
|---|---|
| a statement in any block, also in a `spawn`, `defer` or `recover` block, and at module level | the call forms `defer g()` and `spawn g()`: the result is lost |
| a branch of a one-line `if … else` statement | a `()?` |
| `o()?.len()` on a `T?` | the body of `fn f() -> int!: g()`, a branch of a value, `g()?`, `x ?? d` |
| `xs.set(i, v)` on a `List` or a `bytearray`: `false` means that nothing was stored | a carrier in a type parameter: `x` as a statement in `fn drop_it[T](x: T)` |

To see the error of a deferred or spawned call, put the call in a function that handles it.

### `recover` — the panic-recovery boundary

A **fault** (a *panic*) is an index out of bounds, a division by zero, an integer overflow, a missing map key, a call of
`panic`, and so on. It ends the program, unless a `recover` around it, at any depth, turns it into an error:

```chezzi fragment
total := 0
r := recover {
    rows := parse(file)?          # an error lands in r too
    total = rows[0] / rows[1]     # a fault: out of bounds, or division by zero
}
match r {
    ?_: print(total)
    !e: print("recovered: {e.error()}")
}
```

Use it at a boundary, such as a request, a plugin or a test. For a failure that you expect, use `T!E`.

**The block** has the type `!`. It has no tail value: assign to an outer variable inside it, as above. Using it as an `int!` is
``expected int!, found ! — this value has type `!`: a `recover` block has no tail value; assign inside it (`v := 0`, then `v = <value>` in the block)``.

**The one-line form** `recover: expr` is a `T!` with the value of `expr`, and may stand anywhere: `print(recover: a / b)`,
`f(key=recover: g())`, `[recover: 1]`.

- It takes all of the expression: `recover: a + b` covers `a + b`. End it with parentheses: `(recover: a) + b`.
- An assignment, an `assert` or a `return` needs the block form.
- `recover: panic("x")` fits every type, so with no other type write it: `r: int! = recover: panic("x")`.

**In both forms**

- `?` on a `T!E` stops at the `recover`, also in a function that returns no `T!E`. `?` on a `T?` is an error; use `match`.
- `return`, `break` and `continue` cannot leave the block:
  `'break' is not allowed inside a recover block: a recover block produces a value and cannot leave to the loop` (`return`:
  `… cannot leave the function`). A loop inside it is free to use `break`. A `yield` is allowed.
- The `defer`s of the block run before the result is there.
- A caught fault leaves nothing behind: a later uncaught fault prints only its own trace.

**`panic(msg: str)`** raises a fault. The nearest `recover` gives `!e` with `e.error() == msg`. With none, the program ends
with that message and a non-zero exit code. The `defer`s run on the way, and a new panic in one of them replaces the old one.
`panic` is [`-> never`](03-operators-and-functions.md#5-functions), so it fits every place: `x := if ok: v else: panic("no")`.

### `defer` — block-scoped cleanup

`defer <call>` runs the call when the **block** around it ends, in every case: the end of the block, `break`, `continue`,
`return`, a `?` or a fault. In Go it waits for the end of the function.

```chezzi fragment
for path in paths {
    f := open(path)
    defer f.close()           # at the end of each step
    use(f)
}
```

- The last `defer` runs first. When several blocks end, the inner block's `defer`s run first.
- The receiver and the arguments are evaluated at the `defer` statement.
- Every block counts: a function, a loop, a branch, a `match` arm, a `recover`, and the module itself, whose `defer`s run when
  the program ends, also by an unhandled error. `std.os.exit` runs none.
- For a `parallel` block that is left early, see [the
  order](../concurrency/01-model.md#early-exit-from-a-parallel-cancels-silently).
- It is a statement: `if c: defer f()` is a parse error, write `if c { defer f() }`.

**The block form** runs several statements, from top to bottom, as one `defer`. It reads the variables when it runs:

```chezzi
x := 1
defer print("call", x)          # runs second: call 1
defer { print("block", x) }     # runs first: block 2
x = 2
```

It runs in the same task and can assign to outer variables. Nothing can leave it, also not from an inner `if`, `for`, `match`
or `wait` arm:

| In the block | Error |
|---|---|
| `?`, `?.` on a `T!E` | ``'?' is not allowed inside a defer block: a deferred block has no caller to propagate to; handle the error in the block with `match` or `??` `` |
| `return` | `'return' is not allowed inside a defer block: a deferred block has no caller to return to` |
| `break`, `continue` | `'break' is not allowed inside a defer block: a deferred block runs at scope exit, outside the loop` |

A `?` in a `recover` in the block, a `return` or `?` in a nested `fn` or closure, and a `break` of a loop in the block are
fine.

**What `defer` (and `spawn`) can call.** The rules are the same for both. Every other target is an error.

| Target | |
|---|---|
| a function, a closure, a name that holds one (`f := ord`), a method | yes |
| a function of a module, also a generic one: `defer math.abs(-3)`, `spawn lib.reset(c)`, `defer time.timer(10)` | yes |
| a static method: `Holder.build(3)`, `Gen[int].build(3)`, `T.default()`, `lib.Holder.build(3)` | yes |
| `print`, `ord`, `chr`, `panic`, with every argument they take: `defer print(a, b, sep="-")` | yes |
| a constructor: `int`, `List`, `Channel`, `concurrency.Shared(0)`, your struct, `E.A(3)`, also through a module or an alias | no |
| something that is no call: `defer x`, `defer 1 + 2`, `defer xs.push` | no |

- A constructor is `defer requires a function or method call (built-ins and constructors must be wrapped in a function)`.
- A target that is no call is the parse error
  ``defer requires a function or method call (`defer f(x)`) or a block (`defer { … }`)``.
- A module is no value: `m := math` is `module 'math' is not a value — …`.
- Your own `ord`, `chr`, `print` or `panic` shadows the builtin. At module level a line above `ord := …` still means the
  builtin; a function body means yours in every order.

### Handling a `T?` / `T!E` value: `?`, `??`, `?.`, `else`, `match`

| Form | Does | Leaves the function? |
|---|---|---|
| `x := f()?` | gives the value, or returns the `None` or the error | on failure |
| `x := f() ?? d` | gives the value, or `d`; the error is dropped | never |
| `f()?.name` | uses the value; `None` stays `None`, an error is returned | on an error |
| `x := f() else e { … }` | gives the value, or runs the block, which must leave | on failure |
| `match f() { ?v: …; !e: … }` | handles every case, and may give a value | no |

#### `else`: handle and leave

```chezzi fragment
fn load(path: str) -> Config!str {
    text := read(path) else e {
        log("cannot read {path}: {e}")
        return !e
    }
    port := text.try_into[int]() else {        # without the error; the only form for a T?
        return !"not a number"
    }
    lo, hi := bounds(path) else e {     # bounds() -> (int, int)!str
        return !e
    }
    save(path) else e {                 # a call as a statement
        return !e
    }
    return ?Config(port, lo, hi)
}
```

The block must leave: `return`, `break`, `continue`, a call of a `-> never` function (`panic(..)`, `os.exit(n)`), or an `if` or
`match` where every branch leaves. It never gives a value; use `??` or `match` for that.

- A block that can reach its end is `else block must leave (return, break, continue, panic)`.
- `else _` is the same as `else`. On a `T?`, `else e` is
  `` `else e` needs an error to bind, and int? has none; write `else` ``.
- On another type it is `` `else` needs a `T?` or `T!E` value, found int ``. On an `int?!E` it handles the error, and the name
  gets the `int?`.
- It belongs to a `:=` or typed binding, or to a bare call. After an assignment (`x = f() else …`, `a, b = …`, `x += …`) or a
  `return` it is the parse error
  ``an `else` guard belongs on a `:=` binding or a bare call, not on an assignment or `return` ``. A value list
  (`a, b := 1, 2`) takes none.
- It works in every block. The statement that leaves follows the rules of that block: in a `spawn` or `defer` block a `return`
  is an error, and a `panic` or a `continue` of a loop inside the block is fine. At module level use `panic`, `os.exit`, or
  `break` and `continue` in a loop.
- After `if c:` an `else` belongs to the `if`. To guard the call, write `if c { save(p) else e { return } }`.

### Force methods: `x.unwrap()` and `x.expect(msg)`

When a failure can only be a bug, take the value by force. There is no `x!` operator.

```chezzi
x: int? = ?5
n := x.unwrap()                       # 5
m := "42".try_into[int]().expect("day 1")    # 42
"x".try_into[int]().expect("day 1")          # panics: day 1: cannot parse 'x' as int
```

| Method | On `None` | On an error |
|---|---|---|
| `x.unwrap() -> T` | `panic("unwrap: None")` | `panic("unwrap: <error>")` |
| `x.expect(msg: str) -> T` | `panic("<msg>")` | `panic("<msg>: <error>")` |

- A `recover` catches the panic.
- `x.unwrap()` is the method of the carrier, and `x?.unwrap()` a method of the value inside.
- `else` does not fit in a one-line closure; use `expect` there: `lines.map(fn(s): s.try_into[int]().expect("day 1"))`.
- To check a condition, not a carrier, use [`assert`](11-testing-and-entry.md).

**How a carrier prints**, in `print`, a string, a container, an `assert` message or a fault:

| Value | Prints |
|---|---|
| `?5`, `??5` | `5` |
| `None` | `None` |
| `?None` | `?None` |
| `!"boom"` | `!boom`; in a list `!'boom'` |
| the success of a `!E` | `()` |

The text does not show the type: `5` can be an `int`, an `int?` or an `int??`. Use `match` to tell them apart.
