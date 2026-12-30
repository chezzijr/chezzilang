## 19b. Macros that rewrite a function

A macro whose first parameter is a `std.meta.Member` stands above a `fn` or a method, like a Python decorator. It gets
that function and returns it with another body:

```chezzi
import std.io
import std.meta
import std.time

@macro
fn timed(f: std.meta.Member) -> std.meta.Member {
    name := std.meta.Expr(f.span, std.meta.ExprKind.Str(f.name))
    return f.with_body(@quote {
        start := time.monotonic()
        defer {
            print($(name), time.monotonic() - start)
        }
        $(f.code)
    })
}

@macro
fn retry(f: std.meta.Member, times: std.meta.Expr) -> std.meta.Member {
    return f.with_body(@quote {
        for _ in 1..$(times) {
            r := $(f.run)
            match r {
                ?_ { return r }
                !_ {}
            }
        }
        return $(f.run)
    })
}

@timed
@retry(3)
fn load(path: str) -> str! {
    text := io.read_file(path)?
    return ?text.trim()
}
```

| Use | Meaning |
|---|---|
| `$(f.code)` | the statements of the function, in place: a `return` in them leaves the new function. Also in `f.body`, an `Expr?` |
| `$(f.run)` | a call of the old body, `(fn(path: str) -> str! { body })(path)`, and its value: a `return` or `?` leaves only that call |
| `f.with_body(e)` | the same function with the body `e`: a `@quote { … }` block, or one expression, which the function returns |
| `f.name`, `f.params`, `f.ret`, `f.type_params`, `f.where_bounds`, `f.doc`, `f.attrs` | describe the function; `params` have their defaults, `attrs` are the labels |

- Each `$(f.run)` starts with the arguments of the call, also when the body assigns a parameter.
- A generator, and a method that assigns `self`, have no `run`. Use `$(f.code)`.
- A block with several statements returns with `return`, as in a written function.
- `f.code.to_source()` is the text of the body. A macro cannot take the body apart: it is one `ExprKind.Other`.
- The type of `self` in `f.params` is the type that has the method.
- The arguments of `@retry(3)` come after the first parameter, as syntax. A wrong number is a compile error, which does
  not count the function: `` macro `@retry` expects 1 argument(s), got 0 ``.
- The signature may not change: name, parameters, defaults, return type, type parameters, bounds. A change is a compile
  error at the `@name` line. The doc comment stays too.
- Of several macros the one nearest the `fn` runs first, and the next gets its result. Above, one time is printed for all
  tries.
- [The rules for names in a quotation](16-macros.md#quoting-and-splicing) hold: the function never sees a local of the macro
  (`start`). Hover, go-to-definition and errors in the function use its source positions.
- A `: expr` body needs a written return type (`-> int`, or `-> ()`), because a macro cannot see an inferred one.
- A macro, and a function that holds a `@quote`, cannot be rewritten. Above a `struct`, an `enum`, a field, a variant or a
  protocol member such a macro is an error.

### Bindings and helper functions next to the function

Such a macro may return a `List[std.meta.Decl]` instead. The list holds the function once, as `Decl.Fn(f.with_body(…))`, and
what goes next to it: a binding `Decl.Let(name, type, value)`, or a helper function `Decl.Fn(member)`.

```chezzi
import std.meta

@macro
fn cached(f: std.meta.Member) -> List[std.meta.Decl] {
    cache := std.meta.gensym("cache")
    args := [std.meta.ident(p.name) for p in f.params]
    keys := ", ".join(["int"] + [p.ty.text for p in f.params])
    ty := std.meta.TypeExpr("Map[({keys},), {f.ret.text}]", f.span)
    return [
        std.meta.Decl.Let(cache, ty, @quote: {}),
        std.meta.Decl.Fn(f.with_body(@quote {
            key := (0, $(args...))      # the 0 is for a `fn` with no parameters
            if key in $cache {
                return $cache[key]
            }
            value := $(f.run)
            $cache[key] = value
            return value
        })),
    ]
}

@cached
fn fib(n: int) -> int {
    if n < 2 {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}

print(fib(50))              # 12586269025, after 51 runs of the body
```

Where a declaration goes:

- The bindings and helpers go just above the function, in the order of the list. With several macros, what each one added
  stays.
- For a method, a helper becomes a method of the same type (`self.helper()`, or `T.helper()` without `self`). A binding
  goes just above the type: one for all values of the type.
- A binding cannot name a type parameter of the function or the type, or `Self`.
- A binding is set when the program gets to that place. Code above the function that calls it faults, `'cache' is read
  before its initialization`, so call it below.

Names:

- `std.meta.gensym("cache")` gives a name that no other code has, the same in all declarations of one result. Two uses of
  `@cached` have two bindings. For a helper function, the `Member`'s name is `gensym("impl").to_source()`.
- The whole module sees a plain name (`std.meta.ident("cache")`, or that of a quoted `fn`). A name that is taken is a compile
  error at the `@name` line.

This `cached`:

- finds a result by the arguments, `self` too: `Calc(2)` and `Calc(5)` have results of their own. So each parameter needs a
  `Hashable` type, and a type with a cached method lists it: `struct Calc(Hashable)`. Another type, or a variadic
  parameter (a `List`), is a compile error.
- shares its `Map` between the tasks that call the function, which is a data race. For tasks, keep the `Map` in a `Shared`
  ([`Shared[T]`](../concurrency/03-shared-and-timers.md)).
