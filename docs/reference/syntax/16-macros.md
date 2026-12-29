## 19. Macros — `@macro`, `@generated_by`, `@quote`

A function marked `@macro` runs while the program compiles. It gets code as data and returns code, which takes the
place of the call. `@` starts an attribute, a macro call or a quotation. `$` marks a hole in a quotation.

```chezzi
import std.meta

@macro
fn twice(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: $(e) + $(e)
}

print(@twice(21))          # the program contains `21 + 21`; prints 42
```

- An argument is captured, not evaluated: the macro gets a `std.meta.Expr` for the code the user wrote.
  `e.to_source()` is its text, so a macro like Rust's `assert_eq!` can report it.
- The body of a macro is an ordinary Chezzi function. Runtime code cannot call it or hold it as a value: `` `twice` is a
  compile-time macro; call it with `@twice(...)` ``. Hover on its declaration says so too.
- Each call has a budget of 10 million VM steps and fresh state: a module binding that one call changes is not changed
  for the next.

### What the sandbox is

The result of a macro must depend only on its input. So a macro may not `print`, and may not use a module that reaches
outside the program: `std.io`, `std.fs`, `std.net`, `std.request`, `std.process`, `std.os`, `std.time`, `std.datetime`,
`std.rand`, `std.uuid`, `std.crypto`, `std.ffi`, `std.log`, `std.signal`. The error names the module and the reason. The
rule is per module: `crypto.sha256` is refused too. Other modules (`std.json`, `std.string`, `std.math`,
`std.encoding`, …) are fine.

This is not a security boundary. A macro runs with the privileges of the compiler, so review a macro from a dependency
as you review its code.

### Attributes

An attribute is `@name` or `@name(args)` on a line of its own above a declaration. (`@twice(1 + 2)` inside a line is a
macro call.) Each attribute runs the macro `name`:

| The macro | Effect |
|---|---|
| its first parameter is a `std.meta.Member` | gets the `fn` below it and gives it a new body ([Macros that rewrite a function](18-function-macros.md)) |
| any other | a label: returns `std.meta.Attr` or `List[std.meta.Attr]`, which replaces the written attribute |

A derive reads the labels in `Struct.attrs`, `Enum.attrs`, `Field.attrs` or `Variant.attrs`. A module imports the
macros it uses:

```chezzi
import Schema, Decoder, Encoder, rename, rename_all from std.codec

@rename_all("camelCase")
struct Profile(Schema) {
    @rename("id")
    user_name: str
}
```

- Without the import, or with a misspelled name, it is ``unknown macro `@rename` ``.
- The macro checks its own arguments: `@rename(42)` is an error at the annotation.
- The name is one identifier, with no module prefix.
- Legal places: a `struct`, an `enum`, a module-level `fn` (a macro too), a field, a method, a variant, a protocol member.
  Above an `import`, a `type`, a `protocol` or a `test` it is an error.
- `@macro`, `@generated_by(m)` and `@quote` belong to the compiler and are not macros. A macro may not return an `Attr`
  named `macro` or `generated_by`.
- One protocol member has at most one `@generated_by`.

### Quoting and splicing

`@quote` gives the code below it as a value instead of running it:

| Syntax | Meaning |
|---|---|
| `@quote: expr` | one expression (or a block with one expression statement) |
| `@quote { … }` of statements | a `std.meta.ExprKind.Block` of `std.meta.Stmt` values |
| `@quote { … }` of `fn` declarations | a `std.meta.Member` for one `fn`, a `List[Member]` for more |
| `$(e)` | put the syntax value `e` here |
| `$(xs...)` | put every element of a list here: in a list, tuple, set, map or the arguments of a call |
| `$name` | short for `$(name)` |

A quotation and a macro argument hold every expression and statement that a function body can hold. An import or a type
declaration is not one of them. A hole fits wherever an expression fits, also in a string:

```chezzi fragment
@quote: [x * 2 for x in $(e)]
@quote: "v={$(e)}"
@quote {
    fn total(self) -> int {
        t := 0
        for x in $(e) {
            t += x
        }
        return t
    }
}
```

- Outside a quotation: ``a `$` hole is only allowed inside an `@quote` body``.
- A hole that is a whole statement may hold a `Block`: its statements take the place of the hole.
- An error in quoted code points at the call. An error in the code of a hole points at that code.

**A local of a quotation belongs to that quotation.** All other code, the holes too, cannot see it:

```chezzi
import std.meta

@macro
fn scaled(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: (fn(t: int) -> int: t * 100 + $(e))(2)
}

t := 7
print(@scaled(t))   # 207: the caller's `t`, not the parameter
```

- The locals are the names that it binds: a `let`, a `for`, a comprehension, a `match` or `wait` arm, a closure
  parameter, a nested `fn` and its parameters, the error of an `else` guard. A name used before the quotation binds it is
  not a local.
- The name, the parameters and the type parameters of a quoted member `fn` stay as written.
- To share a local between two quotations, name it with `gensym("tmp")` and splice that.
- `to_source()` and error messages show the name as written. The payload of `ExprKind.Ident` and `Stmt.Let` has a hidden
  suffix.
- A bare name in a `match` arm (`Red:`) is a variant when the macro's module or the caller imports that variant
  (`import Red from Color`), and a binder otherwise. A constant of the macro's module is an error there, as in plain code.

**Any other name means what it means in the macro's module**, when that module declares or imports it at its top level:

```chezzi fragment
# lib.chz
import std.meta

fn _twice(n: int) -> int {
    return n * 2
}

@macro
fn double(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: _twice($(e))
}

# main.chz
import double from lib

fn show(_twice: int) -> int {
    return @double(_twice)     # lib's `_twice`, called with the parameter
}
```

- So the caller imports only the macro. This holds for functions, bindings, types, variants, modules and the types in
  the signature of a quoted member, `_` names included. A `_` field or method of a struct stays private to its module.
- A binding is read when the code runs, so a later assignment in the macro's module is seen. Code in another module
  cannot assign it.
- A name that the macro's module does not have is the caller's (`K` in `@quote: K + 1`, or `print`).
- `std.meta.ident("x")`, a macro argument and the default of a field always mean the caller's names.
- A binder that a macro builds from a string (`std.meta.Pat`, `Stmt.Let`) keeps that name, and shadows the caller's name in
  the holes in its scope. `gensym` gives a name with a `$` that no source can write, and that is different in each
  expansion. Several tasks of one macro may call it.

### Macro calls nest

A macro call can stand in an argument of another one, and in a quotation:

```chezzi
import std.meta

@macro
fn next(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: $(e) + 1
}

@macro
fn next_two(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: @next(@next($(e)))
}

print(@next(@next(4)))      # 6
print(@next_two(4))         # 6
```

- The outer call runs first and gets the inner call as syntax (`e.to_source()` is `"@next(4)"`). The calls in its result
  run after it.
- A macro name in a quotation follows the rule for names above.
- Calls in a generated member and in the arguments of a returned `Attr` run too, before a derive sees the attribute.
- A macro may return a call of itself. More than 128 levels, or more than 10,000 calls from one written call, is a compile
  error at the written call.
- Code that a macro runs (its body, its defaults, a helper) may not call a macro. Put the call in the quotation that it
  returns.

### Generating protocol members: `@generated_by(m)`

A protocol can mark a member as generated. Each type that lists the protocol then gets that member from the macro `m`:

```chezzi
import std.meta
import Item from std.meta

@macro
fn describe(sig: std.meta.Member, item: Item) -> std.meta.Expr {
    text := match item {
        Item.Struct(s): s.to_source()      # "struct Point"
        Item.Enum(e): e.to_source()
    }
    return std.meta.Expr(sig.span, std.meta.ExprKind.Str(text))
}

protocol Described {
    @generated_by(describe)
    fn describe(self) -> str
}

struct Point(Described) {
    x: int
    y: int
}

print(Point(1, 2).describe())    # struct Point
```

The macro gets the signature of the member and the declaration of the type, `Item.Struct(s)` or `Item.Enum(e)`. It
returns one of:

| Returned | Meaning |
|---|---|
| `Expr` | the body of the member; an `ExprKind.Block` is a body of statements |
| `Member` | the member with its own signature (parameters, return type, type parameters, bounds) |
| `List[Member]` | the member and helper methods; two with one name are a compile error |

The checker sees the result as a written method, so a wrong signature is the usual error, `'S' lists P but does not
satisfy it (method 'f' has the wrong signature)`.

**Which body a type gets**

- A method that the user wrote always wins.
- When two listed protocols mark the same member name, the first one in the type's list gives the body.
- A type lists the parents of a protocol too, so a generated member of a parent comes from that listing.
- `struct S(P[int])` gets the member of `P[T]` with `T` as `int`. `struct B[T: Schema](P[T])` keeps the bound.
- The marking may be in any module, `std` too. A type can list its protocol as `Schema`, as `S` after `import Schema as S
  from codec`, or as `codec.Schema`. A local protocol of the same name is a different one.
- A local `type` alias of a protocol (`type S = Schema`, `struct U(S)`) generates nothing, so the checker reports the
  missing member.

**The macro in a marking**

- Its name means what it means in the module of the marking.
- For a type in another module it must be public: a name with `_` is an error.
- A marking that no type lists does nothing, but its form is still checked: `@generated_by` with no name is a compile error.

### `std.codec`

`Schema` in `std.codec` generates `read` and `write`, so a type goes to and from any document format:

```chezzi
import std.json
import Schema, Decoder, Encoder from std.codec

struct User(Schema) {
    id: int
    name: str
}

struct Team(Schema) {
    users: List[User]
    lead: User?
    title: str = "untitled"
}

fn load(text: str) -> Team! {
    return json.decode[Team](text)    # runs the generated `Team.read`
}

json.encode(Team([User(1, "ann")], None))
# {"users":[{"id":1,"name":"ann"}],"lead":null,"title":"untitled"}
```

- Import `Decoder` and `Encoder` too: the signatures of the members name them.
- `value.to_json()` is the text that `json.encode(value)` gives. `Team.read(json_decoder(tree))` reads a tree from
  `json.parse`.
- `json.decode[T]` and `json.encode` use these members wherever the type stands: `T` itself, a field of a plain struct, an
  element of a list or tuple, a map value, a `T?`. A protocol of your own named `Schema` has no such effect.

**Types of a field or payload:** `int`, `float`, `str`, `bool`, `List[T]`, `Map[str, T]`, `T?`, or a struct or enum with its
own `read` and `write`, nested to any depth. Any other type is a compile error at the field, unless you write `read` and `write`
by hand: a tuple, a `Set`, a generic type, a map with another key, an alias of such a type or of a scalar (`type Id = int`),
a type parameter.

**Documents**

| Type | Document |
|---|---|
| struct | an object of its fields |
| enum, unit variant | `"V"` |
| enum, one payload | `{"V": p}` |
| enum, more payloads | `{"V": [p0, p1, …]}` |

- An unknown key is ignored. An unknown variant is an error.
- A missing key takes the default of the field, which is evaluated only then. Without a default a `T?` field is `None`,
  and any other field is an error.
- An error names the place: `expected int, found string at $.users[1].id`, `missing key 'name' at $`.
- A default runs as in `Team()`: its names are those of the module, and a fault in it points at the line of the field.

**Names in the document**

| Attribute | Above | Effect |
|---|---|---|
| `@rename("wire")` | a field or variant | its name in the document; wins over `@rename_all` |
| `@rename_all("style")` | the type | the names of all fields or variants |

- `style` is `snake_case`, `camelCase`, `PascalCase` or `kebab-case`. Words split at `_`, at a lower→upper boundary, and
  before the last capital of an acronym: `HTTPCode` → `http_code`.
- An unknown style, two equal attributes at one place, two fields or variants with one document name, `@rename` above
  the type and `@rename_all` above a field are compile errors.
- The names in the code do not change. Above a method, or on a type without a derive, both do nothing.

**Another format** needs a `Source` (one value of a parsed document: `kind`, `int`, `float`, `str`, `bool`, `get`, `items`,
`entries`) and a `Sink` (one call per written token). `Team.read(Decoder(MySource(doc)))` and
`team.write(Encoder(MySink()))` then work with no change to `Team`. A member written by hand uses the same `Decoder` and
`Encoder`:

```chezzi
import Decoder, Encoder, Schema from std.codec

struct Pair(Schema) {
    at: (int, int)

    fn read(decoder: Decoder) -> Pair! {
        return ?Pair((decoder.elem(0, 2)?.int()?, decoder.elem(1, 2)?.int()?))
    }

    fn write(self, encoder: Encoder) {
        encoder.out.begin_list()
        encoder.out.int(self.at.0)
        encoder.out.int(self.at.1)
        encoder.out.end_list()
    }
}
```

**`Shaped`** generates `shape()`, which describes the declaration as data. Import `Shape` with it; `ShapeField` and
`ShapeVariant` need no import:

```chezzi
import Shaped, Shape from std.codec

struct Point(Shaped) {
    x: int
}

Point.shape().to_source()      # "Point(x: int)"
```

### Macros from other modules

Import a macro by its name: `import twice from helpers`, or `import twice as double from helpers` for `@double(1)`.

- A macro may come from any module of the program, a dependency (`vendor.derive`) or `std`. It works in every module, not
  only in the main file. A macro, an attribute and a marked protocol also work through a module that only passes them on
  (`import twice as twice from helpers`).
- While it runs, a macro may use the functions (with their defaults) and top-level bindings of its own module, and `std`.
- It may not call a function, or read a binding or an `extern` fn, of another user module, nor use a method or a field
  default of a user type. Move a constant that it needs into its module.
- Code that it only quotes runs in the program, so these limits do not hold for it.

### Seeing an expansion

`chezzi expand <file>` runs the macros and prints the expansions of `<file>` in source order: a line for each generated
member, and for each declaration that a macro above a `fn` returned (`12:1 @timed load -> fn load(…) …`). For this file

```chezzi
import Schema, Decoder, Encoder from std.codec

struct User(Schema) {
    id: int
}
```

it prints

```text
3:8 @generated_by(derive_schema) read -> fn read(decoder: Decoder) -> Self! {decoder.expect("object")?; return ?User(Decoder.int(decoder.field("id")?)?)}
3:8 @generated_by(derive_schema) write -> fn write(self, encoder: Encoder) -> () {encoder.out.begin_object(); encoder.out.key("id"); Encoder.int(self.id, encoder); encoder.out.end_object()}
```

- For the expansions of an imported module, run it on that module.
- The position is that of the type when the marking is in another module, and that of the signature otherwise.
- A quoted statement or closure of several lines keeps its lines. The `Schema` default of a field `title` shows as a
  static method `_default$title`.
- It does not check the types of the result (`chezzi check` does), and a `gensym` name shows as `v$1`, without the
  part that each expansion adds.
- Two runs on one file print the same text.

### `std.meta`

The types and helpers for a macro. `chezzi docs std.meta` lists their fields.

- Views: `Expr`, `ExprKind`, `Span`, `Stmt`, `Pat`, `Arm`, `TypeExpr`, `Field`, `Param`, `Member`, `Struct`, `Variant`, `Enum`,
  `Item`, `Attr`, and `Decl`, which a macro above a `fn` returns.
- `to_source()` gives the source text. `ExprKind`, `Stmt`, `Pat`, `Arm` and `Item` do not have it.

| Helper | Gives |
|---|---|
| `ident(name)` | the identifier `name` of the caller |
| `gensym(prefix)` | an identifier that no other code has |
| `with_span(e, span)` | `e` with another position for errors |
| `return compile_error(msg, span)` | stops the compilation with `msg` at `span` |

A span knows its file, so an error for a field points at the file of that field. `Span(0, 0)` points at the call.

| Field | Holds |
|---|---|
| `Expr.kind` | the `ExprKind` |
| `attrs` of `Struct`, `Enum`, `Field`, `Variant` | the attributes as `Attr(name, args)`, each argument as its source text |
| `Struct.type_params`, `Enum.type_params` | the names of the type parameters |
| `Field.default` | the default as an `Expr?`, which a macro can splice |
| `Param.default`, `Param.variadic` | the default and the `...` of a parameter; `None` and `false` for a protocol member |
| `Member.attrs`, `run`, `code`, `with_body` | for [macros that rewrite a function](18-function-macros.md) |
| `doc` of `Struct`, `Enum`, `Field`, `Variant`, `Member`; `Item.doc()` | the doc comment as a `str`, `""` without one |

**Doc comments.** A doc is the `#` lines directly above the declaration, field, variant or protocol member; the exact
rule is in [doc comments](01-lexical-and-literals.md). Below an attribute, write it between the attribute and the
declaration: a comment above the attribute is not the doc. The `doc` of a returned member becomes the doc of the generated
method. An expression, a parameter and an attribute have no doc.

**Kinds of code.** `ExprKind` has a variant for code that a macro can take apart: literals, names, lists, tuples, maps, calls
with positional arguments, fields, `xs[0]`, operators, `e?`, `match` with `std.meta.Pat` arms, and a `Block` whose `Stmt`s
are `Let` (a plain `name := e`), `Ret` and `Plain`. All other code is `ExprKind.Other(text)`, with its source text. Any
other statement is a `Plain` of one.

- `xs[i]` is an `Other` too, because `xs[T]` can also apply a type.
- A macro can return, move and print an `Other` that came from source. `Expr.code` names its code.
- An `Other` that a macro builds from a string has no `code`, and splicing it is a compile error.

### `std.doc`

Turns the views of `std.meta` into Markdown, for a derive that writes documentation:

| Function | Gives |
|---|---|
| `std.doc.field(f: std.meta.Field) -> str` | a list item ``- `name: type` — doc`` |
| `std.doc.variant(v: std.meta.Variant) -> str` | a list item ``- `Name(T)` — doc`` |
| `std.doc.member(m: std.meta.Member) -> str` | a heading ``### `fn ...` `` and the doc |
| `std.doc.item(it: std.meta.Item) -> str` | a heading ``# `struct Name` `` or ``# `enum Name` ``, the doc, and a list `## Fields` or `## Variants` |

A derive returns the text as the body of a generated method, for example
`std.meta.ExprKind.Str(std.doc.item(item) + "\n\n" + std.doc.member(sig))`.

### Limits

- A `$` hole is an expression: not a type, a parameter name, a field name, a pattern or the target of an assignment.
- `$(xs...)` does not work in the arguments of a macro call.
- A quotation cannot hold a macro declaration or another quotation.
- A call `@name(...)` gives one expression. It cannot give a `Block`, a `Member` or statements, also when it stands as a
  statement.
- A macro cannot add a type or an import. A macro above a `fn` can add functions and bindings next to it.
- A generated `read` cannot make a value of a type parameter, whatever its bound, because generics are erased. Write that
  member by hand.
- `@quote` works in any function and gives a `std.meta` value there too.
