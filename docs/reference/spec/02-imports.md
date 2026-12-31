## Imports & module resolution

This chapter says which file an import names. [Imports & modules](../syntax/14-imports.md) has the import forms, private
names, packages and reserved names in full.

```chezzi
import std.io                       # whole module → io.read_file(...)
import std.io as sio                # module alias → sio.read_file(...)
import read_file, write_file from std.io   # named (no braces)
import read_file as rf from std.io  # named + alias
import math from std                # a std module by name, like `import std.math`
```

There is no `from … import`.

### Bound name and full path

`import a.b` binds the last segment `b` and the full path `a.b`. `b.X` and `a.b.X` name one module, and its top level runs
once.

1. **No implicit children or parents.** `a.b.X` needs `import a.b` in this file. `import a` does not give `a.b`, with one
   exception: the front file `a/mod.chz` [passes `b` on](../syntax/14-imports.md#what-an-import-binds), because it has
   `import .b` itself. A bare `import std` is an error, because `std` is only a namespace.
2. **The longest imported prefix wins**, at check time: with `a.b` and `a.b.c` imported, `a.b.c.X` is in module `a.b.c`. A
   package, a type or a method never becomes a run-time value by this.
3. **`as` binds only the alias:** `import a.b as c` does not bind `a.b`. A relative `import .b` binds only `b`.
4. **Shadowing:** a local, a parameter, a type parameter or a module-level name with the name of the first segment hides the
   full path.
5. **Same last segment:** after `import a.math` and `import b.math` both full paths work, and a bare `math` is an ambiguity
   error that suggests `import a.math as am`.
6. **`import X from std`** binds the std module `X` but not `std.X`. `import std.math` and `import math from std` together
   bind `math` once. For your own package directory this form does not exist: write `import pkg.X`.

A struct pattern has at most two levels: `deep.Point(x)`, never `pkg.deep.Point(x)`.

### Which file an import names

**The root.** `chezzi run <file>` starts at the directory of the file, a bare `chezzi run` at the current directory. The
nearest `chezzi.toml` in that directory or above it marks the root. With none, the directory of the file is the root, and a
bare `chezzi run` is an error. So a single-file script needs no configuration, and a bare run gives the same result from
every subdirectory with the same nearest manifest.

`a.b.c` is then the first of these:

1. `std.*` is reserved for the standard library.
2. If `a` is an alias in the `[dependencies]` of the package that the importing file is in: `<dependency root>/b/c.chz`. A
   bare `import a` is `<dependency root>/a.chz` or `<dependency root>/mod.chz`.
3. `<package root>/a/b/c.chz`.

**A directory is a module too.** Its front file is `mod.chz`: `import a.b.c` is `a/b/c.chz` or `a/b/c/mod.chz`.

- If both files exist, the import is an error that names them. `shapes.chz` beside a directory `shapes/` without a `mod.chz`
  is an ordinary module.
- A front file has only the name of its directory. `import shapes.mod` is an error that says to write `import shapes`, and a
  `mod.chz` at the root cannot be imported: rename it.
- The other files of the directory have their own path: `import shapes.circle` is `shapes/circle.chz`, and it does not load
  `shapes/mod.chz`.

An alias with the same name as a module of the package is an ambiguity error.

**`.x` is a file beside this one.** A path that starts with a dot is looked up from the directory of the importing file:

```chezzi fragment
# services/billing/render.chz
import .util                        # services/billing/util.chz, or services/billing/util/mod.chz
import sq from .util                # each import form works
import .pdf.page                    # services/billing/pdf/page.chz
```

- It names the same module as the path from the root: `import .util` and `import services.billing.util` share one file, and its
  top level runs once.
- `import .util` binds only `util`, never a full path. So beside another import that ends in `util`, one of the two needs an
  `as`: without it, `util` is `'util' is already imported`.
- In a `mod.chz`, the directory is its own: in `shapes/mod.chz`, `.circle` is `shapes/circle.chz`. A file in `shapes/` imports
  its neighbour with `import .circle`, not through `import shapes`, which would be an import cycle.
- It does not depend on where the run starts, and a directory in front may have a name that is no identifier (`my-dir/`).
- It never names a dependency or the standard library, and `import V from .X` is never a [variant import](../syntax/14-imports.md#variant-import).
- There is no `..`. For a file in another directory, write the path from the root.
- The file must be under the root. A link to a file outside has no relative imports.

**The root is computed once** and is the same for every module of the package. A dependency is a package with its own root:
the directory of its own `chezzi.toml`. Only the `[dependencies]` of a package itself can be imported in it, so a dependency
of a dependency is not visible in the app.

**A nested `chezzi.toml` is the root for a file that you run from below it**, like Go's `go.mod`.
`chezzi run vendor/lib/tool.chz` with a `vendor/lib/chezzi.toml` reads `import util` as `vendor/lib/util.chz`. A run that
starts at the outer project does not look at the nested one.

**The standard library is inside the `chezzi` binary**, so an installed `chezzi` needs no source files. If you edit
`std/*.chz`, rebuild, or set `$CHEZZI_STD` to the directory. Then only that directory is used, and a module that is missing
there is an error.

**Errors:** an import cycle, a self-import too, is `import cycle: ca -> cb -> ca`. A chain of more than 256 modules is
`import chain too deep (exceeds 256)`, at the import that is too deep. A module that is imported by two paths does not add to
the depth. With no `chezzi.toml`, `cannot find module` also names the root that was used, and a directory above it that has the
module: a `chezzi.toml` there makes the import work from every file.

An error for a module that is near names the fix:

| you write | what exists | the error says |
|---|---|---|
| `import util` in `d/a.chz` | `d/util.chz` | write `.util` |
| `import shapes` | `shapes/` without a `mod.chz` | add a `mod.chz` to it |
| `shapes.circle` after `import shapes` | `shapes/circle.chz`, not passed on | write `import shapes.circle` and use `circle` |

### Types belong to their module

A `struct`, `enum`, `protocol` or `type` alias is exported by default, as a function is (there is no `pub`), also when the
module itself [imported the name](../syntax/14-imports.md#what-an-import-binds). Another module reaches it only through an
import:

```chezzi fragment
import core.geo                      # binds `geo`
p: geo.Point = geo.Point(1, 2)       # constructor and annotation
c := geo.Color.Red                   # enum variant
xs: List[geo.Point] = []             # inside a generic type

import Point from core.geo           # named import: use the bare name
q := Point(3, 4)
import Point as Pt from core.geo     # new name
```

- **A name that begins with `_` is private to its module**: a value, `fn`, type, alias, protocol, method or struct field.
  Both `lib._helper` and `import _helper from lib` are `'_helper' is private to module 'lib'`.
- After `import geo`, a bare `Point` is an error that names the import to add:
  ``unknown type 'Point'; import it from geo (`import Point from geo`)``.
- **Only the name of a type needs an import.** A field or a method of a value always works: after `import make from geo`,
  `w := make()` has `w.x` and `w.bump()`.
- Two modules may declare a type with the same name. They are different types, and each one prints as `Point(...)`, also in
  error messages and in JSON. When one type error names both, it adds the module: `expected a.Col, found b.Col` (the
  full dotted path when the last segments are equal, the bare name when that is equal too).
- `T?`, `T!E` and the other built-in types keep one name in all modules.
- An imported alias is resolved in the module that declares it. An alias cannot name an FFI width type (`type Len = int32` is
  an error): a width describes the C boundary only.

### `chezzi.toml`

`chezzi init [dir]` makes a new project: `chezzi.toml`, `src/main.chz`, `src/main_test.chz` and a `.gitignore` with
`.chezzi/`. The manifest marks the root and holds these keys:

| Key | Meaning |
|---|---|
| `[project]` `name` | the file name that `chezzi build` gives the program |
| `[project]` `version` | information only |
| `[project]` `entrypoint` | what a bare `chezzi run` or `chezzi build` runs: a dotted module path, and an optional `:function` to call after it. `init` writes `"src.main:main"`, so `src/main.chz` does not call `main` itself |
| `[dependencies]` | alias to `{ path = "..." }` or `{ git = "URL", tag = "..." }` (or `rev`); see [packages](../syntax/14-imports.md#packages-and-dependencies) |
| `[libraries]` | the name in an `extern` block to a `.so` in the package; see [C FFI](../syntax/15-ffi.md) |

- The reader knows `[section]` headers, `key = "value"` strings, inline `{ ... }` tables in `[dependencies]`, and `#`
  comments.
- It ignores unknown keys and sections. A malformed entry in `[dependencies]` or `[libraries]` is an error.
- An empty `chezzi.toml` is a valid root marker. Only a bare `chezzi run` or `chezzi build` needs `entrypoint`.
