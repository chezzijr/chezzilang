## Imports & module resolution

Grammar: dot paths, `import..from`, alias at both levels, **no** `from..import`:

```chezzi
import std.io                       # whole module → io.read_file(...)
import std.io as sio                # module alias → sio.read_file(...)
import read_file, write_file from std.io   # named (no braces)
import read_file as rf from std.io  # named + alias
import math from std                # a std module by name, like `import std.math`
```

**Bound name and full path.** An un-aliased `import a.b` binds the last segment `b` (Go reading) AND
the full path `a.b` (Python reading), so `b.X` and `a.b.X` name one module, which initializes once.

1. **No implicit children or parents.** `a.b.X` resolves only after `import a.b` in this file.
   `import a` never binds `a.b`, and a bare `import std` is an error (`std` is a namespace).
2. **Longest imported prefix wins**, statically at check time: `a.b.c.X` is module `a.b.c` when
   both `a.b` and `a.b.c` are imported. Packages, types and methods never become runtime values.
3. **`as` binds only the alias:** `import a.b as c` does not bind `a.b`.
4. **Shadowing:** a local, parameter, type parameter or module-level name spelled like the head
   hides the full path.
5. **Same last segment:** `import a.math` plus `import b.math` keeps both full paths; a bare
   `math` use is an ambiguity error that suggests `import a.math as am`.
6. **`import X from std`** binds std's module `X` (Python `from os import path`); it does not bind
   `std.X`. `import std.math` plus `import math from std` bind `math` once. `import X from` a user
   package directory is not supported: write `import pkg.X`.

Struct patterns stay two-level (`deep.Point(x)`, never `pkg.deep.Point(x)`).

Resolution uses an **optional root marker**, which removes Python's run-relative trap:

1. Pick the run's **origin**. For `chezzi run <file>` it is that file. For a bare `chezzi run` (no file
   → the manifest entrypoint) it is the *cwd*, the directory you launched from.
2. Walk *up* from the origin for the **nearest** `chezzi.toml`. Found → that dir is root. **Not found
   → the script's own dir is root** (`run <file>`) / an error (bare `run` needs a manifest).
3. `std.*` is reserved and resolves to the **stdlib**. Its source comes from `$CHEZZI_STD` if that env
   var is set (a dev override: "use *this* tree", exclusive; a module missing from it is an error, never
   a fall-back), else from the **stdlib baked into the binary** (`std/*.chz` is `include_str!`'d, and parsed into an encoded AST, at
   compile time, like the `docs/*.md` topics). An installed `chezzi` is therefore self-contained: it
   needs no source checkout. A **pre-built** binary plus an edited `std/*.chz` is stale until you
   rebuild it (`cargo run`/`cargo test` rebuild automatically; otherwise use `$CHEZZI_STD`).
4. `a.b.c` resolves inside the importing module's **package**: `std.*` first (step 3); else if `a` is
   a direct dependency alias of that package, `<dep root>/b/c.chz` (a bare `a` alone is
   `<dep root>/a.chz`, the same bare-name rule); else `<package root>/a/b/c.chz`.
   **No `./` relative imports.**

Single-file scripts need zero config (the Deno/Bun/Go model); `chezzi.toml` matters only once a project
spans multiple files.

**Malformed graphs fail with a clean diagnostic, never a host crash.** Import **cycles** (`A↔B`,
self-import) are a clean error (Go-style). A transitive import chain deeper than **256** modules is
rejected with `import chain too deep (exceeds 256)` at the offending import. Diamond re-imports dedupe
and do **not** count toward depth.

**One root per package.** The entry package's root is computed **once** (the nearest `chezzi.toml`
above the origin, steps 1–2), and resolves every import written inside that package (step 4),
whatever module it is in. A dependency is its own package with its own root: the directory its
`chezzi.toml` was fetched to (or the path given), never re-derived by walking up from a module
inside it. Only a package's **own** `[dependencies]` are mounted in it, so a transitive dependency
never leaks into the app.

- `chezzi run <file>` → origin is the file; the entry root is the nearest `chezzi.toml` **above the
  file**.
- bare `chezzi run` (manifest entrypoint) → origin is the **cwd**; the entry root is the nearest
  `chezzi.toml` **above the cwd** (the manifest that declares the `[project] entrypoint`). The entry
  file and its imports resolve against *that* manifest's dir, so a bare run gives the same result
  from any subdirectory that shares the same nearest manifest.

**Nearest marker wins (sub-packages).** A **nested** `chezzi.toml` in a subdirectory is a real
boundary: it becomes the root for any file **run from beneath it**, like Go's `go.mod`, Cargo's
`Cargo.toml` and npm's `package.json`. So `chezzi run vendor/lib/tool.chz` treats `vendor/lib/` as its
root (if it holds a `chezzi.toml`), and its `import util` resolves to `vendor/lib/util.chz`. A bare
`chezzi run` from the *outer* project is one run rooted at the outer manifest: it does **not** consult
a nested marker. When you vendor code, a subtree is a sub-package only for runs that start inside it
— and a declared dependency is always the package at its own root, never the nearest marker of the
module file that imports it.

**Types are module-scoped (Python-style).** A `struct` / `enum` / `type` alias belongs to its declaring
module. Every top-level type is exported by default (like functions; no `pub`), a name the module
imports included ([details](../syntax/14-imports.md#what-an-import-binds)), and other modules reach
it **only via import**, by the same bound last-segment name a function uses:

```chezzi fragment
import core.geo                      # binds `geo`
p: geo.Point = geo.Point(1, 2)       # qualified construction + annotation
c := geo.Color.Red                   # qualified enum variant
xs: List[geo.Point] = []             # qualified type inside a generic

import Point from core.geo           # named import → bare use
q := Point(3, 4)                     # bare construction
import Point as Pt from core.geo     # rename on import (user types only)
```

**A `_` name is module-private in every module.** A value, `fn`, type, alias, protocol, method or
struct field whose name begins with `_` is reachable only inside the module that declares it. The
declaring module keeps full access; an importer gets `'_helper' is private to module 'lib'` for
both the qualified (`lib._helper`) and the `from`-import spelling. Every other name stays exported
by default (no `pub`).

- A bare use of a type whose module was imported whole (`import geo`) but not named-imported is a
  **check-time error** (`unknown type 'Point'; import it from geo`).
- Two modules MAY declare the same type name with no collision.
- This gate applies only to *naming/constructing* the type. **Reading a field or calling a method on a
  VALUE of that type always works, import-free**: member resolution uses the value's own module-scoped
  identity. So after `import make from geo`, `w := make()` still resolves `w.x` / `w.bump()`, although
  bare `Point` is an unknown type (the module-owned `Match`/`ProcResult` rule is the same).

**Identity is separate from display.** Every user `struct` / `enum` / variant / `type` alias has ONE
canonical **identity key**, always module-qualified: `<module-key>::Name` (the module key is the
declaring module's dotted path, or the entry file's stem).
- The key is the runtime type tag and the key into every layout table (construction, field/method
  resolution, `match`-pattern variant ids, `json.decode` targets). The
  checker, compiler, and VM derive it identically. Two modules' `Point` are `a::Point` and `b::Point`,
  with no collision special case.
- The **display name** is the bare `Name`. All user-facing output (print/`str`, error messages,
  `json.decode` errors, `repr`) renders the bare name, so two colliding `Point`s **both** print
  `Point(...)`. JSON *encode* also emits bare names.
- One compile-time exception: a type diagnostic that names two DIFFERENT types with the same bare name
  qualifies both by module (`expected a.Col, found b.Col`; the full dotted path when the last segments
  also match, and bare again if that is still ambiguous). Runtime output never changes.
- Reserved/native types (`T!E`/`T?`/…, `Iterator`, the std library type surface on `import std.*`, and
  the FFI width names like `int32`) are **not** module-keyed; they keep their bare name globally.
- An imported `type` alias is **transparent**: its body resolves in the *defining* module's scope. An
  alias body never holds an FFI width type: `type Len = int32` is a compile error (a width describes
  the C boundary only).

`chezzi init [dir]` scaffolds a new project (`chezzi.toml` + `src/main.chz` + an example `*_test.chz` +
a `.gitignore` holding `.chezzi/`). The generated `chezzi.toml` is **both a root marker and a parsed
manifest**: the resolver checks for its *presence* to fix the root, and the toolchain parses its keys.
- `name`/`version` are metadata.
- **`entrypoint`** (a dotted module path + optional `:function`, scaffolded as `"src.main:main"`) is what
  a bare `chezzi run` executes; the `:main` suffix calls `main`, so the scaffolded `src/main.chz` needs no
  trailing call.
- **`[dependencies]`** maps a local alias to `{ path = "..." }` or `{ git = "URL", tag|rev = "..." }`;
  **`[libraries]`** maps an `extern` name to a package-relative `.so`. Both are read by the resolver
  (see "Packages" in the imports chapter).
- The parser is a small fixed-schema reader (`[section]` headers, `key = "value"` string pairs,
  inline `{ ... }` tables inside `[dependencies]`, `#` comments). It ignores unknown keys/sections,
  and an empty `chezzi.toml` is a valid root marker (all fields unset; `entrypoint` is required only
  for the no-file `chezzi run`). A malformed `[dependencies]`/`[libraries]` entry is an error, not a
  silently skipped line.

## Architecture — pipeline

```
source.chz
  → Lexer        (decides whether a `{` opens a block or a map/set)
  → Parser       (Pratt expr parsing + recursive-descent stmts) → AST
  → Desugar      (AST → AST lowering: comprehensions, defaults, interpolation)
  → Checker      (local inference; explicit fn sigs; machine-readable errors) → typed AST
  → Bytecode compiler → Stack VM (+ mark-sweep GC)
```

The desugar pass does not lower `?.`/`??`: they survive to the checker, which picks the lowering by
operand type (`lower_carrier_option`/`lower_carrier_try`/`lower_carrier_result_coalesce`; the compiler
calls the same functions). Each component is an isolated, separately-testable module, and the bytecode
VM is the only engine. Golden tests assert the VM's output against a literal expectation. For the file
that owns each area, see [`owners.md`](../../contributing/owners.md).

## Roadmap

Milestones, status and what comes next: [`PROGRESS.md`](../../../PROGRESS.md).

## Verification

- **Per-phase Rust unit tests**: lexer token streams, parser AST shapes, checker accept/reject cases.
- **Golden tests**: `examples/**/*.chz` and `tests/golden/**/*.chz` + `*.expected`; the harness runs each on the VM and asserts stdout matches the `.expected` file.
- **Manual end-to-end** through the `chezzi` CLI subcommand for each phase (`tokens`/`ast`/`run`).
- **LLM-codegen eval**: feed the grammar cheatsheet + `--errors=json` to a model and measure the first-try compile rate; failures feed grammar/error-message work.
- **Perf check**: tracked against CPython with the `benches/` harness (`benches/run.chz`, hyperfine);
  baseline + per-bench bottleneck analysis in [`benchmarks.md`](../../contributing/benchmarks.md).
  Chezzi measured ~1.3×–3.9× slower than CPython (worst on call/alloc-bound benches), with startup ~11× faster.
