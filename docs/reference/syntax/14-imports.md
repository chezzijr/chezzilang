## 12. Imports & modules

```chezzi fragment
import std.fs                    # use as  fs.read_file(...)
import std.fs as sfs             # module alias → sfs.read_file(...)
import read_file, write_file from std.fs   # pull names in (no braces)
import read_file as rf from std.fs         # named + alias
import core.db.pool              # local module → <root>/core/db/pool.chz, or the directory's core/db/pool/mod.chz
pool.get()                       # by its last segment,
core.db.pool.get()               # or by its full path (only without `as`)
import math from std             # a std module by name, like `import std.math`
import .util                     # the file util.chz beside this one → util.sq(3)
import sq from .util             # a name from it
```

- **Every import starts with `import`.** Python's `from M import X` is `unexpected 'from' in expression`.
- **Only at the top level of a file**: in a function or a block it is `import must be a top-level declaration`. A function,
  a value or a module is used only below its import.
- **A file binds each name once.** A second import that binds `math` is `'math' is already imported`; with another name
  (`import std.math as m2`) it is accepted. So are `import std.math` and `import math from std` together, which bind one module.
- **An import and a declaration cannot share a name** either, also an imported type and a `fn`. The later one is the error:
  `'f' is already imported`, `type 'f' is already defined`.

Which file a dotted path names, the full path, shadowing and two modules with the same last segment are in
[Imports & module resolution](../spec/02-imports.md).

### Variant import

`import V from Enum` makes a variant of an enum a bare name in this file. The enum is declared in this file or bound by an
`import … from` in it.

```chezzi
enum Color {
    Red
    Green
}
import Red, Green from Color
import Green as G from Color     # another name
print(Red, G)                    # Red Green
match Color.Red {
    Red: print("r")              # a pattern too
    Green: print("g")
}
```

- Without the import, `print(Green)` is `'Green' is a variant of enum 'Color'; write it qualified as 'Color.Green'`.
- **A module wins.** `import Point from geo` is a module import if a module `geo` exists. With a dotted path
  (`import V from a.b`) it is always a module.
- **One name, one binding.** After the import, a top-level `Red := …`, `fn`, type or import of `Red` is
  `'Red' is already imported`. A local `Red` shadows the variant.
- The import stays in its file: another module cannot take `Red` from this one.
- The enums behind `T?` and `T!E` have no name, so nothing imports or qualifies their variants. Write the values `?x`, `!e` and
  `None`, and the patterns `?v`, `!e` and `None`. An alias (`type F = int?`) is only a type.

### Packages and dependencies

A project can depend on another Chezzi package. `chezzi.toml` gives it a **local alias**, which is the first segment of an
import and is known only in that package:

```toml
[dependencies]
greeter = { git = "https://github.com/alice/greeter", tag = "v0.1.0" }
local = { path = "../local" }
```

```chezzi fragment
import greeter             # <greeter root>/greeter.chz, or <greeter root>/mod.chz
import greeter.hello       # <greeter root>/hello.chz
import greeter.hello as h  # the same module, bound as `h`
```

- **The modules of a package are at its root**, for the package itself too: in `greeter`, `import hello` is the same file.
  `src/` is only a convention for the entry script.
- **Only your own `[dependencies]` can be imported.** For a dependency of `a`, `import b.util` is `cannot find module 'b.util'`
  with `'b' is not a direct dependency of this package (it is declared by 'a')`. Add `b` to your manifest too.
- An alias cannot be `std`. An alias that is also a module of the project (`foo.chz` beside `foo = { ... }`) is an error:
  `import 'foo' is ambiguous: 'foo' is both a dependency and a module in this package`.
- All imports of one file share one module, in whatever way they are written, so its top level runs once.

| Command | Effect |
|---|---|
| `chezzi add <spec>` | writes the dependency line, also from a subdirectory; a path is stored relative to the project root |
| `chezzi fetch` | resolves every tag again, writes the full commit of each source to `chezzi.lock`, and restores `.chezzi/`. A checkout that you changed is an error that names `chezzi fetch --force` |
| `chezzi vendor` | copies the locked packages to `vendor/` for an offline build; never uses the network |

`run`, `check`, `test` and the editor never fetch.

### Reserved names

**Only keywords are reserved.** A built-in function (`print`), a built-in type (`int`, `List`), a std type (`int32`, `Match`) or a
std protocol (`Comparable`) is an ordinary name. A declaration or an import with that name hides the built-in one in this
module, also in a type position:

```chezzi
struct List {                    # the built-in List is not visible in this module
    n: int
}
l: List = List(3)
fn ord(c: str) -> int {          # ord() in this module calls this fn
    return 7
}
import std.math as int           # int.abs(-9)
fn f[List](x: List) -> List {    # a type parameter hides the name in its fn
    return x
}
```

A local, a parameter or a loop variable can do the same (`print := 5`, `fn f(int: int)`). A call of the name is then
`int is not callable`.

**A keyword cannot be a name anywhere**: a binding, a parameter, a loop variable, a function, a type, a field, a variant, an import
alias. This includes `None`, `Self`, `true` and `false`, so `None` always means the absent value:

```
None := 5              # error: expected identifier, found reserved keyword 'None' (a keyword cannot be used as a name)
```

- `from` may name a member: a method (`fn from(x: int) -> Q`) and a name after `.` or `?.` (`Q.from(3)`). A free `fn from()` or
  `from := 1` is an error.
- `self` is not a keyword: `self := 5` in a method binds it again for the rest of the body.

**The std protocols** are members of their std modules ([table](07-protocols.md)); only `Any` and `Error` are global.

- **You import a protocol only to write its name**: in a bound (`[T: Add]`, `where`), a value type, a protocol that embeds it, or
  the list of a type (`struct Rat(From[int], From[str])`). Without the import it is
  ``unknown name 'Add' in bound on 'T'; import it from std.ops (`import Add from std.ops`)``.
- The syntax behind a protocol needs no import: operators, `x[i]`, slices, `for`, `in`, `T.from(...)`, interpolation, map keys,
  `!` and `recover`. Built-in types satisfy their protocols without a method that you can see.
- `From[S]` (`fn from(x: S) -> Self`, static) is only a bound, never the type of a value
  ([§7a](05-structs.md#7a-static-associated-methods--the-no-self--static-rule)).
- `PathLike` (`fn as_path(self) -> bytes`) is the path argument of the file functions: a `str`, `bytes`, `bytearray` or `path.Path`.
- `BytesLike` (`fn as_bytes(self) -> bytes`) is the argument of a function that takes any data, such as the body of
  `request.post`: a `str`, `bytes` or `bytearray`.

### What an import binds

**`import X from M` copies the value when the import runs**, as in Python. A later change of the module's global is not visible
through the bare name; read `M.X` for the live value. A container is the same object, so you can change its content:

```chezzi fragment
import COUNT, LST from lib.st
import lib.st
LST.push(7)     # ok: the same list as st.LST
COUNT = 99      # error: cannot assign to 'COUNT' imported from module 'lib.st' (a from-imported global is a snapshot
                # copy — call a mutator fn in that module, or use a Shared/Ref)
COUNT := 99     # error: 'COUNT' is already imported
st.COUNT = 5    # error: cannot assign to field 'COUNT' of module st
```

Only the module itself writes its globals.

**A module member** can be anything that the module declares, and everything is exported (there is no `pub`):

```chezzi fragment
import core.geo
import Point as Pt from core.geo     # a new name for a type
import int8 as Byte from std.ffi     # also for an FFI width

p: geo.Point = geo.Point(1, 2)       # type and constructor; prints Point(x=1, y=2), without the module
xs: List[geo.Point] = []             # in a generic type
c := geo.Color.Red                   # variant
c0 := geo.Counter.zero()             # static method, of an enum too
geo.on_draw(p)                       # a global that holds a function
ys := geo.empty_list[int]()          # type argument of a generic function
zs: List[str] = geo.empty_list()     # or from the annotation
```

- A call of another value is `module 'm' member 'N' is not callable (it has type int)`.
- A bare type name from a module that you imported whole is an error with the fix:
  ``unknown type 'Point'; import it from core.geo (`import Point from core.geo`)``. Std types (`Match`, `int32`) need their import
  too.
- Two modules may declare a type with the same name. An imported alias is resolved in its own module
  ([types belong to their module](../spec/02-imports.md#types-belong-to-their-module)).

**A `_` name is private to its module**: a value, function, type, alias, protocol, method or struct field. Another module cannot
reach it by import or by `lib._helper`: `'_helper' is private to module 'lib'`.

**An imported name is a member too**, so a module can pass on what it imports. It stays the same declaration, with its type,
defaults, keyword names and type parameters. Give it a `_` name to keep it private. A directory passes on its names in its
front file `mod.chz`:

```chezzi fragment
# shapes/mod.chz, the front file of the directory shapes/
import area, Circle from .circle
import helper as _helper from util

# main.chz
import shapes                        # or: import area, Circle from shapes
print(shapes.area(2.0))              # ok
c: shapes.Circle = shapes.Circle(1.0)
shapes._helper()                     # error: '_helper' is private to module 'shapes'
```

- A global is copied at each step: `shapes.COUNT` is the value at the time when `shapes` imported it.
- In a file that is not a `mod.chz`, write `area as area` if the file itself does not use the name, or it is an
  [unused import](#unused-imports-warn). The same is true in a `mod.chz` for a name from another directory.

**A front file passes on the modules of its own directory.** After `import .circle` in `shapes/mod.chz`, a file that writes only
`import shapes` can use `shapes.circle`, and with `import shapes as s` it is `s.circle`:

```chezzi fragment
# shapes/mod.chz
import .circle                       # or: import shapes.circle

# main.chz
import shapes
print(shapes.circle.area(2.0))       # as after `import shapes.circle`
c: shapes.circle.Circle = shapes.circle.Circle(1.0)
```

- `shapes.X` is always the module `shapes/X.chz` or `shapes/X/mod.chz`. So the import must be of a module that is directly in the
  directory, under its own name: `import .circle as c`, `import .solid.cube` and `import ._hidden` pass nothing on.
- It goes down: if `shapes/mod.chz` has `import .solid` and `shapes/solid/mod.chz` has `import .cube`, then `shapes.solid.cube`
  works.
- **Every other module that is imported whole is not a member**: after `import util` in `shapes/mod.chz`, `shapes.util` is an error
  that says to write `import util`.
- `import circle from shapes` is an error too, because `circle` is a module: write `import shapes.circle`.
- A bound name hides the path of another module: after `import lib.shapes` and `import shapes.circle`, `shapes` is `lib/shapes`, so
  `shapes.circle` is `lib/shapes/circle.chz`, or an error if `lib/shapes/mod.chz` does not pass it on. Use the bound name `circle`,
  or an `as`.

**The full path** (`std.concurrency.Shared` after `import std.concurrency`) works wherever the bound name does: expression,
annotation, constructor, static method, variant, pattern head of an enum, generic bound. The rules are in
[Bound name and full path](../spec/02-imports.md#bound-name-and-full-path). In addition:

- After `import pkg` and `import pkg.deep`, `pkg.deep` is always the module, even if `pkg.chz` has a member `deep`. To use the
  member, write `import deep as f from pkg`.
- Every binder with the name of the first segment hides the path: also a `match` capture, the error name of an `else`, and a
  nested `fn`.
- After `import a.math` and `import b.math`, the name `math` is taken: `math := 3` is `'math' is already imported`.
- A struct pattern has at most two levels: `deep.Point(x)`. `pkg.deep.Point(x)` is `struct patterns use two-level paths`.

#### Unused imports warn

An import whose name stands nowhere else in its file is a **warning**, never an error:

```chezzi fragment
import std.json        # unused import 'json': remove it, or write 'import std.json as _' …
import f, g from lib   # unused import 'g': remove it, or write 'g as g' to pass it on …
print(f())
```

| to keep the import | write |
|---|---|
| pass a name on to importers | `import g as g from lib`, or a new name: `import g as h from lib` |
| run the module's top level only | `import lib as _` |

These never warn:
- in a `mod.chz`: a name from a file in its directory or below it (`import area from .circle`), and a module that it
  [passes on](#what-an-import-binds) (`import .circle`). `import std.json` and `import .solid.cube` warn there too
- a name used only in a type, a pattern, a string hole, a macro call, a quote or the output of a macro
- an import for a std default method that the program calls: `(3).ne(2)` needs `std.cmp`, and `xs.is_empty()` needs
  `std.collections`. `std.cmp` counts when another import brings it in
- a name that also stands in the file with another meaning (a local or a field `g`): the rule reads names, not scopes, so it can
  miss an unused import
- anything in a `std.*` module
