//! An imported name is a member of the module that imports it, unless it starts with `_`: every kind
//! of name x every way to spell it x every path to its declaration, one program per cell, run
//! through the built `chezzi` binary. A cell prints what the same program prints when it imports the
//! declaration directly (path `direct`), so a re-exported name keeps its identity: its type, its
//! defaults and keyword names, its witnesses.

#[path = "support/grid_cell.rs"]
mod grid_cell;

use grid_cell::{Cell, Expect, run_grid};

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
    std_kind("std.csv", "quote_field", "print({X}(\"a,b\"))\n", "\"a,b\""),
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
