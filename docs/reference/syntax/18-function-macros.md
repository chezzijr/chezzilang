## 19b. Macros that rewrite a function

`@name` above a `fn` or a method, as a Python decorator, runs a macro whose first parameter is a
`std.meta.Member`. The macro gets that function and returns it with another body:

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

- `$(f.code)` puts the statements of the function in place. A `return` in them leaves the new function.
  They are the same as in `f.body`, the `Expr?` of every `Member`.
- `$(f.run)` calls the old body and is the value it returns: `(fn(path: str) -> str! { body })(path)`. A
  `return` or a `?` in the body leaves only that call, and each call starts with the arguments, also when the
  body assigns a parameter. A generator, and a method that assigns `self`, have no `run`.
- `f.with_body(e)` is the same function with the body `e`: a `@quote { … }` block, or one expression,
  which the function returns. A block of more statements returns with `return`, as in a written function.
- `f.name`, `f.params` (with their defaults), `f.ret`, `f.type_params`, `f.where_bounds`, `f.doc` and
  `f.attrs` (the labels) describe the function. The body has a text, `f.code.to_source()`, but no
  parts: its statements are one `ExprKind.Other`. The type of `self` in `f.params` is the type that has the method.
- The arguments of `@retry(3)` follow the first parameter, as syntax. A wrong number of them is a compile
  error at the `@name` line, which does not count the function.
- The signature may not change: the name, the parameters, their defaults, the return type, the type
  parameters and the bounds. A change is a compile error at the `@name` line. The doc comment stays too.
- Of several macros the one nearest the `fn` runs first, and the next one gets its result. Above, one
  time is printed for all tries.
- The names follow the rules for a quotation: the function's code never sees a local of the
  macro (`start`), and hover, go-to-definition and error positions in it are those of the source.
- A `: expr` body needs a return type (`-> int`, or `-> ()`), because a macro cannot see an inferred one.
  A function that holds a `@quote`, and a macro, cannot be rewritten. On a `struct`, an `enum`, a field, a
  variant or a protocol member such a macro is an error.

### Bindings and helper functions next to the function

Such a macro may return a `List[std.meta.Decl]` instead of the `Member`. The list holds the function
once, as `Decl.Fn(f.with_body(…))`, and what the module gets next to it: a binding is
`Decl.Let(name, type, value)`, a helper function is `Decl.Fn(member)`.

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

- This `cached` finds a result by the arguments, and for a method `self` is one of them: `Calc(2)` and
  `Calc(5)` have results of their own. So each parameter needs a `Hashable` type, and a type with a cached
  method lists it: `struct Calc(Hashable)`. Any other type, and a variadic parameter (a `List`), is a
  compile error.
- The bindings and helper functions go just above the function, in the order of the list. For a method, a helper
  function becomes a method of the same type (`self.helper()`, or `T.helper()` without `self`), and a
  binding goes just above the type. With several macros, what each one added stays.
- `std.meta.gensym("cache")` gives a name that no other code has: two uses of `@cached` have two
  bindings. The name is the same one in all declarations of one result. For a helper function, write
  `gensym("impl").to_source()` as the `Member`'s name.
- A plain name (`std.meta.ident("cache")`, or that of a quoted `fn`) is one the whole module sees. A
  name that is taken is a compile error at the `@name` line.
- A binding is a normal one of the module: it is set when the program gets to that place. Code above the
  function that calls it faults at the `@name` line, "'cache' is read before its initialization", so call it
  below. A binding above a type is
  one for all values of the type, and cannot name a type parameter of the function or the type, or `Self`.
- Tasks that call a `@cached` function share its `Map`, which is a data race as in Go. A cache for tasks
  keeps the `Map` in a `Shared` ([`Shared[T]`](../concurrency/03-shared-and-timers.md)).
