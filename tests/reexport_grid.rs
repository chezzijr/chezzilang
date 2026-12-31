//! An imported name is a member of the module that imports it, unless it starts with `_`: every kind
//! of name x every way to spell it x every path to its declaration, one program per cell, run
//! through the built `chezzi` binary. A cell prints what the same program prints when it imports the
//! declaration directly (path `direct`), so a re-exported name keeps its identity: its type, its
//! defaults and keyword names, its witnesses. A front file `shapes/mod.chz` also passes on the modules
//! of its own directory: `shapes.circle.X` after `import shapes`.

use crate::support::grid_cell::{Cell, Expect, run_grid};

const LIB: &str = "\
fn plain(x: int) -> int {
    return x + 1
}
fn kw(x: int, y: int = 2) -> int {
    return x + y
}
fn base() -> int {
    return 40
}
fn provided(x: int = base()) -> int {
    return x
}
fn rest(...xs: int) -> int {
    return xs.len()
}
fn id[T](x: T) -> T {
    return x
}
protocol Zero {
    fn zero() -> Self
}
struct W(Zero) {
    n: int
    fn zero() -> Self {
        return W(n=0)
    }
}
fn mk[T: Zero]() -> T {
    return T.zero()
}
extern \"libc.so.6\" {
    fn labs(x: int) -> int
}
LIMIT: const int = 5
COUNT := 6
LST := [1]
struct S {
    x: int
    fn up(self) -> int {
        return self.x + 1
    }
    fn make() -> S {
        return S(x=9)
    }
}
struct Box[T] {
    v: T
}
enum Color {
    Red
    Blue(int)
}
type Ints = List[int]
type Same = S
protocol Named {
    fn name(self) -> str
}
fn a_box() -> Box[int] {
    return Box(v=8)
}
";

struct Kind {
    module: &'static str,
    name: &'static str,
    /// Lines above the body that the cell needs whatever the path.
    header: &'static str,
    /// `{X}` is the name as the cell spells it.
    body: &'static str,
    prints: &'static str,
}

const fn lib(name: &'static str, body: &'static str, prints: &'static str) -> Kind {
    std_kind("lib", name, body, prints)
}

const fn std_kind(
    module: &'static str,
    name: &'static str,
    body: &'static str,
    prints: &'static str,
) -> Kind {
    Kind {
        module,
        name,
        header: "",
        body,
        prints,
    }
}

const KINDS: &[Kind] = &[
    lib(
        "plain",
        "print({X}(1))\ng := {X}\nprint(g(2), [1].map({X}))\n",
        "2\n3 [2]",
    ),
    lib("kw", "print({X}(1), {X}(x=1, y=5), {X}(1, y=3))\n", "3 6 4"),
    lib("provided", "print({X}(), {X}(1))\n", "40 1"),
    lib("rest", "print({X}(1, 2, 3))\n", "3"),
    lib(
        "id",
        "print({X}(3), {X}(\"s\"), {X}[int](4))\ng := {X}[int]\nprint(g(5))\n",
        "3 s 4\n5",
    ),
    Kind {
        header: "import W from lib\n",
        ..lib("mk", "w: W = {X}()\nprint(w, {X}[W]())\n", "W(n=0) W(n=0)")
    },
    lib("labs", "print({X}(-3))\n", "3"),
    lib("LIMIT", "print({X} + 1)\n", "6"),
    lib("COUNT", "print({X} + 1)\n", "7"),
    lib("LST", "{X}.push(2)\nprint({X})\n", "[1, 2]"),
    lib(
        "S",
        "s: {X} = {X}(x=1)\nprint(s, s.up(), {X}.make())\n",
        "S(x=1) 2 S(x=9)",
    ),
    Kind {
        header: "import a_box from lib\n",
        ..lib(
            "Box",
            "b: {X}[int] = a_box()\nprint(b, {X}(v=\"s\"))\nmatch b {\n    {X}(v): print(v)\n}\n",
            "Box(v=8) Box(v='s')\n8",
        )
    },
    lib(
        "Color",
        "c: {X} = {X}.Blue(4)\nfor x in [c, {X}.Red] {\n    match x {\n        {X}.Red: print(\"red\")\n        {X}.Blue(n): print(n)\n    }\n}\n",
        "4\nred",
    ),
    lib("Ints", "xs: {X} = [1]\nprint(xs)\n", "[1]"),
    lib("Same", "s: {X} = {X}(x=2)\nprint(s)\n", "S(x=2)"),
    lib(
        "Named",
        "struct Q({X}) {\n    n: int\n    fn name(self) -> str {\n        return \"q\"\n    }\n}\nfn g[T: {X}](t: T) -> str {\n    return t.name()\n}\nv: {X} = Q(n=1)\nprint(g(Q(n=1)), v.name())\n",
        "q q",
    ),
    std_kind("std.math", "sqrt", "print({X}(16.0))\n", "4.0"),
    std_kind("std.math", "PI", "print({X} > 3.0)\n", "true"),
    std_kind(
        "std.time",
        "timer",
        "t := {X}(1)\n_ := t.recv()\nprint(\"ok\")\n",
        "ok",
    ),
    std_kind("std.math", "divmod", "print({X}(7, 2))\n", "(3, 1)"),
    std_kind(
        "std.csv",
        "format",
        "print({X}([[\"a,b\"]]).trim())\n",
        "\"a,b\"",
    ),
    std_kind(
        "std.collections",
        "Counter",
        "c: {X}[int] = {X}({})\nc.add(1)\nprint(c.total())\n",
        "1",
    ),
    std_kind(
        "std.concurrency",
        "Shared",
        "s: {X}[int] = {X}(1)\ns.set(2)\nprint(s.get())\n",
        "2",
    ),
    std_kind(
        "std.ffi",
        "int32",
        "extern \"libc.so.6\" {\n    fn abs(x: {X}) -> {X}\n}\nprint(abs(-3))\n",
        "3",
    ),
    std_kind(
        "std.iter",
        "Iterator",
        "fn g() -> {X}[int] {\n    yield 1\n}\nfor i in g() {\n    print(i)\n}\n",
        "1",
    ),
    std_kind(
        "std.cmp",
        "Comparable",
        "fn lt[T: {X}](a: T, b: T) -> bool {\n    return a < b\n}\nprint(lt(1, 2))\n",
        "true",
    ),
    Kind {
        header: "import find from std.regex\n",
        ..std_kind(
            "std.regex",
            "Match",
            "fn text(m: {X}) -> str {\n    return m.text\n}\nm := find(\"b+\", \"abb\").unwrap().unwrap()\nprint(text(m))\n",
            "bb",
        )
    },
];

/// How a program reaches the declaration.
#[derive(Clone, Copy)]
enum Path {
    Direct,
    One,
    Two,
    Renamed,
}

/// The files between `main` and the declaration, the module `main` imports, and the name there.
fn path_files(p: Path, k: &Kind) -> (Vec<(String, String)>, String, String) {
    let (module, name) = (k.module, k.name);
    let front = |src: String| ("front.chz".to_string(), src);
    match p {
        Path::Direct => (Vec::new(), module.to_string(), name.to_string()),
        Path::One => (
            vec![front(format!("import {name} from {module}\n"))],
            "front".to_string(),
            name.to_string(),
        ),
        Path::Two => (
            vec![
                front(format!("import {name} from pkg.mid\n")),
                (
                    "pkg/mid.chz".to_string(),
                    format!("import {name} from {module}\n"),
                ),
            ],
            "front".to_string(),
            name.to_string(),
        ),
        Path::Renamed => (
            vec![front(format!("import {name} as other from {module}\n"))],
            "front".to_string(),
            "other".to_string(),
        ),
    }
}

fn kind_cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for k in KINDS {
        for (tag, p) in [
            ("direct", Path::Direct),
            ("one", Path::One),
            ("two", Path::Two),
            ("renamed", Path::Renamed),
        ] {
            let (mut files, module, name) = path_files(p, k);
            files.push(("lib.chz".to_string(), LIB.to_string()));
            let head = module.rsplit('.').next().unwrap().to_string();
            for (form, import, spelled) in [
                (
                    "from",
                    format!("import {name} from {module}\n"),
                    name.clone(),
                ),
                (
                    "qualified",
                    format!("import {module}\n"),
                    format!("{head}.{name}"),
                ),
            ] {
                let mut files = files.clone();
                files.push((
                    "main.chz".to_string(),
                    format!("{import}{}{}", k.header, k.body.replace("{X}", &spelled)),
                ));
                cells.push(Cell {
                    name: format!("{} {tag} {form}", k.name),
                    files,
                    expect: Expect::Prints(k.prints.to_string()),
                });
            }
        }
    }
    cells
}

/// How `main` reaches the module `circle` through the front file of its directory: the row's name, the
/// front files, the file of `circle`, the import in `main`, and what `main` calls the module.
type FrontRow = (
    &'static str,
    &'static [(&'static str, &'static str)],
    &'static str,
    &'static str,
    &'static str,
);

const FRONT_ROWS: &[FrontRow] = &[
    (
        "import shapes",
        &[("shapes/mod.chz", "import .circle\n")],
        "shapes/circle.chz",
        "import shapes",
        "shapes.circle",
    ),
    (
        "path from the root",
        &[("shapes/mod.chz", "import shapes.circle\n")],
        "shapes/circle.chz",
        "import shapes",
        "shapes.circle",
    ),
    (
        "alias",
        &[("shapes/mod.chz", "import .circle\n")],
        "shapes/circle.chz",
        "import shapes as sh",
        "sh.circle",
    ),
    (
        "relative",
        &[("shapes/mod.chz", "import .circle\n")],
        "shapes/circle.chz",
        "import .shapes",
        "shapes.circle",
    ),
    (
        "dotted, last name",
        &[("a/shapes/mod.chz", "import .circle\n")],
        "a/shapes/circle.chz",
        "import a.shapes",
        "shapes.circle",
    ),
    (
        "dotted, full path",
        &[("a/shapes/mod.chz", "import .circle\n")],
        "a/shapes/circle.chz",
        "import a.shapes",
        "a.shapes.circle",
    ),
    (
        "front in front",
        &[
            ("shapes/mod.chz", "import .round\n"),
            ("shapes/round/mod.chz", "import .circle\n"),
        ],
        "shapes/round/circle.chz",
        "import shapes as sh",
        "sh.round.circle",
    ),
    (
        "child is a directory",
        &[("shapes/mod.chz", "import .circle as circle\n")],
        "shapes/circle/mod.chz",
        "import shapes",
        "shapes.circle",
    ),
];

/// Every kind through every front row: the same output as the direct import has.
fn front_cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for k in KINDS {
        for (row, fronts, circle, import, module) in FRONT_ROWS {
            // The module that declares the kind, or for std one that passes the name on.
            let source = if k.module == "lib" {
                LIB.to_string()
            } else {
                format!("import {0} as {0} from {1}\n", k.name, k.module)
            };
            let dotted = circle.trim_end_matches(".chz").trim_end_matches("/mod");
            let header = k.header.replace("lib", &dotted.replace('/', "."));
            let body = k.body.replace("{X}", &format!("{module}.{}", k.name));
            let mut files = vec![
                ((*circle).to_string(), source),
                ("main.chz".to_string(), format!("{import}\n{header}{body}")),
            ];
            files.extend(fronts.iter().map(|(f, s)| (f.to_string(), s.to_string())));
            cells.push(Cell {
                name: format!("{} front: {row}", k.name),
                files,
                // `import shapes.circle` has the same limit.
                expect: if k.name == "Box" {
                    Expect::Rejects("struct patterns use two-level paths")
                } else {
                    Expect::Prints(k.prints.to_string())
                },
            });
        }
    }
    cells
}

const SHAPES: &str = "import .circle\n";

/// `(cell, shapes/mod.chz, main.chz, the output or a part of the error)`.
const FRONT_RULES: &[(&str, &str, &str, Result<&str, &str>)] = &[
    (
        "generic struct",
        SHAPES,
        "import shapes\nb: shapes.circle.Box[int] = shapes.circle.a_box()\nprint(b, shapes.circle.Box(v=1).v)\n",
        Ok("Box(v=8) 1"),
    ),
    (
        "same declaration",
        SHAPES,
        "import shapes\nimport shapes as s\nimport S from shapes.circle\nx: shapes.circle.S = S(x=1)\ny: s.circle.S = x\nprint(y, shapes.circle.plain == s.circle.plain)\n",
        Ok("S(x=1) true"),
    ),
    (
        "own name kept with as",
        SHAPES,
        "import shapes as shapes\nprint(shapes.circle.plain(1))\n",
        Ok("2"),
    ),
    (
        "in a macro's output",
        SHAPES,
        "import add from macros\nprint(@add(1))\n",
        Ok("11"),
    ),
    (
        "in a macro's argument",
        SHAPES,
        "import shapes\nimport add from macros\nprint(@add(shapes.circle.kw(1, y=3)))\n",
        Ok("14"),
    ),
    // ---- a name in front of the path hides it.
    (
        "hidden by a local",
        SHAPES,
        "import shapes\nstruct P {\n    circle: int\n}\nfn f() -> int {\n    shapes := P(7)\n    return shapes.circle\n}\nprint(f(), shapes.circle.plain(1))\n",
        Ok("7 2"),
    ),
    (
        "hidden by a parameter",
        SHAPES,
        "import shapes as s\nstruct P {\n    circle: int\n}\nfn f(s: P) -> int {\n    return s.circle\n}\nprint(f(P(7)), s.circle.plain(1))\n",
        Ok("7 2"),
    ),
    (
        "hidden by a type parameter",
        SHAPES,
        "import shapes as s\nfn f[s](x: s) -> int {\n    return s.circle.plain(1)\n}\nprint(f(1))\n",
        Err("'s' resolves to the generic type parameter 's' here"),
    ),
    (
        "hidden by a module-level name",
        SHAPES,
        "import a.shapes\na := 5\nprint(shapes.circle.K)\nprint(a.shapes.circle.K)\n",
        Err("type int has no field 'shapes'"),
    ),
    // ---- an import that the file writes itself.
    (
        "written too, before",
        SHAPES,
        "import shapes.circle\nimport shapes\nprint(shapes.circle.plain(1), circle.plain(2))\n",
        Ok("2 3"),
    ),
    (
        "written too, after",
        SHAPES,
        "import shapes\nimport shapes.circle\nprint(shapes.circle.plain(1), circle.plain(2))\n",
        Ok("2 3"),
    ),
    (
        "a bound name hides a written path",
        SHAPES,
        "import a.shapes as shapes\nimport shapes.circle\nprint(shapes.circle.K, circle.plain(1))\n",
        Ok("1 2"),
    ),
    (
        "one last segment, two paths",
        SHAPES,
        "import a.shapes\nimport b.shapes\nprint(a.shapes.circle.K, b.shapes.circle.K)\n",
        Ok("1 2"),
    ),
    (
        "one last segment, bare",
        SHAPES,
        "import a.shapes\nimport b.shapes\nprint(shapes.circle.K)\n",
        Err("ambiguous"),
    ),
    // ---- what a front file does not pass on.
    (
        "from",
        SHAPES,
        "import circle from shapes\n",
        Err(
            "'circle' is a module that 'shapes' imports, not a member of it; write `import shapes.circle`",
        ),
    ),
    (
        "another alias",
        "import .circle as c\n",
        "import shapes\nprint(shapes.c.plain(1))\n",
        Err(
            "'c' is a module that 'shapes' imports, not a member of it; write `import shapes.circle`",
        ),
    ),
    (
        "another alias, own name",
        "import .circle as c\n",
        "import shapes\nprint(shapes.circle.plain(1))\n",
        Err("module 'shapes' has no member 'circle'"),
    ),
    (
        "private module",
        "import ._hidden\n",
        "import shapes\nprint(shapes._hidden.K)\n",
        Err("module 'shapes' has no member '_hidden'"),
    ),
    (
        "deeper module",
        "import .solid.cube\n",
        "import shapes\nprint(shapes.cube.K)\n",
        Err("write `import shapes.solid.cube`"),
    ),
    (
        "module of another directory",
        "import util\n",
        "import shapes\nprint(shapes.util.K)\n",
        Err("'util' is a module that 'shapes' imports, not a member of it; write `import util`"),
    ),
    (
        "std module",
        "import std.io\n",
        "import shapes\nshapes.io.read_file(\"x\")\n",
        Err("'io' is a module that 'shapes' imports, not a member of it; write `import std.io`"),
    ),
    (
        "through a plain file",
        SHAPES,
        "import plain\nprint(plain.shapes.circle.K)\n",
        Err("'shapes' is a module that 'plain' imports, not a member of it; write `import shapes`"),
    ),
    // ---- the hint is a path that this file can write.
    (
        "dependency",
        SHAPES,
        "import dep\nprint(dep.hello.K)\n",
        Ok("5"),
    ),
    (
        "dependency, deeper module",
        SHAPES,
        "import dep\nprint(dep.cube.K)\n",
        Err("write `import dep.solid.cube`"),
    ),
    (
        "dependency of a dependency",
        SHAPES,
        "import dep\nprint(dep.far.K)\n",
        Err("'far' is a module that 'dep' imports, not a member of it\n"),
    ),
];

fn front_rule_cells() -> Vec<Cell> {
    FRONT_RULES
        .iter()
        .map(|(name, front, main, want)| Cell {
            name: (*name).to_string(),
            files: [
                ("chezzi.toml", "[dependencies]\ndep = { path = \"libs/dep\" }\n"),
                ("libs/dep/chezzi.toml", "[dependencies]\nfar = { path = \"../far\" }\n"),
                ("libs/dep/mod.chz", "import .hello\nimport .solid.cube\nimport far\n"),
                ("libs/dep/hello.chz", "K := 5\n"),
                ("libs/dep/solid/cube.chz", "K := 6\n"),
                ("libs/far/chezzi.toml", ""),
                ("libs/far/mod.chz", "K := 7\n"),
                ("util.chz", "K := 1\n"),
                ("plain.chz", "import shapes\n"),
                (
                    "macros.chz",
                    "import std.meta\nimport shapes as s\n@macro\nfn add(e: std.meta.Expr) -> std.meta.Expr {\n    return @quote: s.circle.kw($(e), y=5) + s.circle.LIMIT\n}\n",
                ),
                ("shapes/mod.chz", *front),
                ("shapes/circle.chz", LIB),
                ("shapes/_hidden.chz", "K := 1\n"),
                ("shapes/solid/cube.chz", "K := 1\n"),
                ("a/shapes/mod.chz", SHAPES),
                ("a/shapes/circle.chz", "K := 1\n"),
                ("b/shapes/mod.chz", SHAPES),
                ("b/shapes/circle.chz", "K := 2\n"),
                ("main.chz", *main),
            ]
            .map(|(f, s)| (f.to_string(), s.to_string()))
            .to_vec(),
            expect: match want {
                Ok(out) => Expect::Prints((*out).to_string()),
                Err(text) => Expect::Rejects(text),
            },
        })
        .collect()
}

fn rule_cells() -> Vec<Cell> {
    const FRONT: &str = "import plain as _plain, S as _S from lib\nimport kw as other from lib\nimport util\nimport sub.deep\nfn use_it() -> int {\n    return _plain(_S(x=1).x)\n}\n";
    const PRIVATE: &str = "'_plain' is private to module 'front'";
    const MODULE: &str = "'util' is a module that 'front' imports";
    let rows: &[(&str, &str, &str, Result<&str, &'static str>)] = &[
        (
            "private used at home",
            FRONT,
            "import front\nprint(front.use_it())\n",
            Ok("2"),
        ),
        (
            "private from",
            FRONT,
            "import _plain from front\n",
            Err(PRIVATE),
        ),
        (
            "private qualified",
            FRONT,
            "import front\nprint(front._plain(1))\n",
            Err(PRIVATE),
        ),
        (
            "private type",
            FRONT,
            "import _S from front\n",
            Err("'_S' is private to module 'front'"),
        ),
        (
            "old name of a rename",
            FRONT,
            "import kw from front\n",
            Err("module 'front' has no member 'kw'"),
        ),
        (
            "module from",
            FRONT,
            "import util from front\n",
            Err(MODULE),
        ),
        (
            "module qualified",
            FRONT,
            "import front\nprint(front.util.K)\n",
            Err(MODULE),
        ),
        (
            "module call",
            FRONT,
            "import front\nfront.util()\n",
            Err(MODULE),
        ),
        (
            "dotted module",
            FRONT,
            "import deep from front\n",
            Err("write `import sub.deep`"),
        ),
        // The import of the prelude types is one nobody wrote.
        (
            "prelude type",
            FRONT,
            "import front\nprint(front.Range)\n",
            Err("module 'front' has no member 'Range'"),
        ),
        (
            "prelude type from",
            FRONT,
            "import Range from front\n",
            Err("module 'front' has no member 'Range'"),
        ),
        (
            "one name, two paths",
            "import plain from lib\n",
            "import plain from front\nimport lib\nprint(plain == lib.plain, plain(1))\n",
            Ok("true 2"),
        ),
        (
            "own declaration beside an import",
            "import plain from lib\nfn plain() -> int {\n    return 1\n}\n",
            "import front\n",
            Err("already imported"),
        ),
        // A global is the front module's copy, as Python's is.
        (
            "global is a snapshot",
            "import V from vals\n",
            "import front\nimport vals\nvals.bump()\nprint(front.V, vals.V)\n",
            Ok("1 2"),
        ),
        (
            "global is read-only",
            "import V from vals\n",
            "import front\nfront.V = 3\n",
            Err("front"),
        ),
        (
            "a match on a re-exported enum",
            "import Color from lib\n",
            "import front\nimport lib\nc: front.Color = lib.Color.Blue(3)\nmatch c {\n    lib.Color.Red: print(0)\n    front.Color.Blue(n): print(n)\n}\n",
            Ok("3"),
        ),
    ];
    rows.iter()
        .map(|(name, front, main, want)| Cell {
            name: (*name).to_string(),
            files: [
                ("lib.chz", LIB),
                ("util.chz", "K := 1\n"),
                ("sub/deep.chz", "K := 1\n"),
                ("vals.chz", "V := 1\nfn bump() {\n    V = V + 1\n}\n"),
                ("front.chz", *front),
                ("main.chz", *main),
            ]
            .map(|(f, s)| (f.to_string(), s.to_string()))
            .to_vec(),
            expect: match want {
                Ok(out) => Expect::Prints((*out).to_string()),
                Err(text) => Expect::Rejects(text),
            },
        })
        .collect()
}

#[test]
fn a_re_exported_name_is_the_declaration() {
    run_grid("reexport-kinds", &kind_cells(), &[]);
}

#[test]
fn only_a_public_name_is_re_exported() {
    run_grid("reexport-rules", &rule_cells(), &[]);
}

#[test]
fn a_front_file_passes_on_its_directory() {
    run_grid("reexport-front", &front_cells(), &[]);
}

#[test]
fn a_front_file_passes_on_nothing_else() {
    run_grid("reexport-front-rules", &front_rule_cells(), &[]);
}

/// `shapes` is the bound name of `lib/shapes`, so it hides the path of `shapes/circle.chz`, whatever
/// `lib/shapes/mod.chz` passes on: an import there must not change what another file reads.
#[test]
fn what_a_front_file_passes_on_unhides_no_other_path() {
    const VALUE: &str =
        "struct C {\n    r: int\n    fn area(self) -> str: \"value\"\n}\ncircle := C(1)\n";
    const HIDDEN: &str = "module 'shapes' has no member 'circle'";
    let rejects = |fragment| Expect::Rejects(fragment);
    let prints = |out: &str| Expect::Prints(out.to_string());
    let mut cells = Vec::new();
    for import in ["import lib.shapes", "import lib.shapes as shapes"] {
        for (name, front, expect) in [
            ("nothing, a value", VALUE.to_string(), prints("value")),
            (
                "another module, a value",
                format!("import .sq\n{VALUE}"),
                prints("value"),
            ),
            ("nothing", String::new(), rejects(HIDDEN)),
            (
                "another module",
                "import .sq\n".to_string(),
                rejects(HIDDEN),
            ),
            (
                "a module of that name",
                "import .circle\n".to_string(),
                prints("lib"),
            ),
        ] {
            for (order, imports) in [
                ("before", format!("{import}\nimport shapes.circle\n")),
                ("after", format!("import shapes.circle\n{import}\n")),
            ] {
                let area = |text: &str| format!("fn area() -> str: \"{text}\"\n");
                cells.push(Cell {
                    name: format!("{import}, {order}, passes on {name}"),
                    files: vec![
                        ("shapes/circle.chz".into(), area("top")),
                        ("lib/shapes/circle.chz".into(), area("lib")),
                        ("lib/shapes/sq.chz".into(), area("sq")),
                        ("lib/shapes/mod.chz".into(), front.clone()),
                        (
                            "main.chz".into(),
                            format!("{imports}print(shapes.circle.area())\n"),
                        ),
                    ],
                    expect: match &expect {
                        Expect::Prints(out) => Expect::Prints(out.clone()),
                        Expect::Rejects(text) => Expect::Rejects(text),
                        Expect::Twin(_) => unreachable!("no cell here has a twin"),
                    },
                });
            }
        }
    }
    // In an annotation the bound name hides nothing, unless a module of that name is passed on.
    for (front, expect) in [
        ("", Expect::Prints("1".into())),
        ("import .sq\n", Expect::Prints("1".into())),
        (
            "import .circle\n",
            Expect::Rejects("module 'shapes.circle' has no type 'Top'"),
        ),
    ] {
        cells.push(Cell {
            name: format!("annotation, {front:?}"),
            files: vec![
                (
                    "shapes/circle.chz".into(),
                    "struct Top {\n    n: int\n}\n".into(),
                ),
                ("lib/shapes/circle.chz".into(), String::new()),
                ("lib/shapes/sq.chz".into(), String::new()),
                ("lib/shapes/mod.chz".into(), front.into()),
                (
                    "main.chz".into(),
                    "import lib.shapes\nimport shapes.circle\nx: shapes.circle.Top = circle.Top(1)\nprint(x.n)\n".into(),
                ),
            ],
            expect,
        });
    }
    run_grid("reexport-hidden-path", &cells, &[]);
}
