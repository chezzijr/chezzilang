//! The unused-import warning: one program per way to import a name and per way to use one, checked
//! with the built `chezzi` binary. `warns` lists the names that must be reported, once each; every
//! other import of the program must be silent.

use crate::support::tmp_dir::TmpDir;
use std::process::Command;

const LIB: &str = "\
fn f(x: int = 1) -> int {
    return x
}
fn g() -> int {
    return 2
}
struct Box {
    n: int
}
enum Color {
    Red
    Blue(int)
}
protocol Named {
    fn name(self) -> str
}
type Ints = List[int]
LIMIT := 5
";

const MACROS: &str = "\
import std.meta
import f from lib
import g from lib

@macro
fn twice(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: $(e) + $(e)
}

@macro
fn quoted(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: f($(e))
}

@macro
fn tag(name: std.meta.Expr) -> std.meta.Attr {
    return std.meta.Attr(\"tag\", [name.to_source()])
}
";

/// `(name, main.chz, names that warn)`.
const CELLS: &[(&str, &str, &[&str])] = &[
    // ---- never used, each import form.
    ("module", "import lib\nprint(1)\n", &["lib"]),
    ("std module", "import std.json\nprint(1)\n", &["json"]),
    ("dotted module", "import pkg.deep\nprint(1)\n", &["deep"]),
    ("module alias", "import lib as l\nprint(1)\n", &["l"]),
    ("from", "import f from lib\nprint(1)\n", &["f"]),
    (
        "passed on, renamed",
        "import f as h from lib\nprint(1)\n",
        &[],
    ),
    ("one of two", "import f, g from lib\nprint(f())\n", &["g"]),
    (
        "both of two",
        "import f, g from lib\nprint(1)\n",
        &["f", "g"],
    ),
    (
        "std namespace",
        "import math, json from std\nprint(math.PI > 3.0)\n",
        &["json"],
    ),
    (
        "variant",
        "import Color from lib\nimport Red, Blue from Color\nprint(Red)\n",
        &["Blue"],
    ),
    (
        "comment and text are no use",
        "import f from lib\n# f()\nprint(\"f\", r\"f\")\n",
        &["f"],
    ),
    (
        "variant alias",
        "import Color from lib\nimport Red as R from Color\nprint(1)\n",
        &["R"],
    ),
    (
        "std namespace, alias",
        "import json as json, math as m from std\nprint(1)\n",
        &["json", "m"],
    ),
    // ---- wanted as it is.
    ("passed on", "import f as f from lib\nprint(1)\n", &[]),
    (
        "module under its own name",
        "import lib as lib\nprint(1)\n",
        &["lib"],
    ),
    ("side effects", "import lib as _\nprint(1)\n", &[]),
    ("private name", "import f as _f from lib\nprint(1)\n", &[]),
    // ---- used, each position.
    ("call", "import f from lib\nprint(f())\n", &[]),
    ("value", "import f from lib\nh := f\nprint(h(1))\n", &[]),
    ("module member", "import lib\nprint(lib.f())\n", &[]),
    (
        "dotted, last name",
        "import pkg.deep\nprint(deep.d())\n",
        &[],
    ),
    (
        "dotted, full path",
        "import pkg.deep\nprint(pkg.deep.d())\n",
        &[],
    ),
    (
        "std full path",
        "import std.math\nprint(std.math.PI > 3.0)\n",
        &[],
    ),
    ("constructor", "import Box from lib\nprint(Box(n=1))\n", &[]),
    (
        "annotation",
        "import Box from lib\nfn h(b: Box) -> int {\n    return b.n\n}\n",
        &[],
    ),
    (
        "qualified annotation",
        "import lib\nfn h(b: lib.Box) -> int {\n    return b.n\n}\n",
        &[],
    ),
    (
        "alias type",
        "import Ints from lib\nxs: Ints = [1]\nprint(xs)\n",
        &[],
    ),
    (
        "field type",
        "import Box from lib\nstruct S {\n    b: Box?\n}\n",
        &[],
    ),
    (
        "bound",
        "import Named from lib\nfn h[T: Named](t: T) -> str {\n    return t.name()\n}\n",
        &[],
    ),
    (
        "protocol list",
        "import Named from lib\nstruct S(Named) {\n    fn name(self) -> str {\n        return \"s\"\n    }\n}\n",
        &[],
    ),
    (
        "pattern",
        "import lib\nimport Color from lib\nfn h(c: lib.Color) -> int {\n    match c {\n        Color.Red: return_one()\n        Color.Blue(n): print(n)\n    }\n    return 1\n}\nfn return_one() {\n}\n",
        &[],
    ),
    (
        "variant pattern",
        "import Color from lib\nimport Red, Blue from Color\nfn h(c: Color) {\n    match c {\n        Red: print(1)\n        Blue(n): print(n)\n    }\n}\n",
        &[],
    ),
    (
        "variant import only",
        "import Color from lib\nimport Red from Color\nprint(Red)\n",
        &[],
    ),
    ("string hole", "import f from lib\nprint(\"{f()}\")\n", &[]),
    (
        "format spec",
        "import LIMIT from lib\nprint(\"{1:{LIMIT}}\")\n",
        &[],
    ),
    (
        "default argument",
        "import f from lib\nfn h(x: int = f()) -> int {\n    return x\n}\n",
        &[],
    ),
    (
        "test",
        "import f from lib\ntest \"t\" {\n    assert f() == 1\n}\n",
        &[],
    ),
    (
        "uncalled generic",
        "import f from lib\nfn h[T](t: T) -> T {\n    print(f())\n    return t\n}\n",
        &[],
    ),
    (
        "ffi type",
        "import int32 from std.ffi\nextern \"libc\" {\n    fn abs(x: int32) -> int32\n}\n",
        &[],
    ),
    // ---- nothing names it, but it brings in a std protocol default that the program calls.
    (
        "default method",
        "import Eq from std.cmp\nprint((3).ne(2))\n",
        &[],
    ),
    (
        "default method, module import",
        "import std.collections\nprint([1].is_empty())\n",
        &[],
    ),
    (
        "default method, indirect",
        "import std.io\nprint((3).ne(2))\n",
        &[],
    ),
    (
        "default method, two files",
        "import viacmp\nprint((3).ne(2))\n",
        &[],
    ),
    (
        "default method not called",
        "import Eq from std.cmp\nprint(3 != 2)\n",
        &["Eq"],
    ),
    (
        "a default every program has",
        "import std.json\nstruct R {\n    origin: int\n}\nprint(R(1).origin)\n",
        &["json"],
    ),
    (
        "a default its type always has",
        "import std.io\nstruct R {\n    limit: int\n}\nprint(R(1).limit)\n",
        &["io"],
    ),
    (
        "default method, one name used",
        "import f, g from libcmp\nprint(f(), (3).ne(2))\n",
        &["g"],
    ),
    // ---- used by code that is gone, or not there yet, when the checker runs.
    (
        "macro call",
        "import twice from macros\nprint(@twice(2))\n",
        &[],
    ),
    (
        "quoted name",
        "import quoted from macros\nprint(@quoted(2))\n",
        &[],
    ),
    (
        "attribute",
        "import tag from macros\n@tag(\"x\")\nstruct S {\n    n: int\n}\n",
        &[],
    ),
    (
        "derive",
        "import Schema, Decoder, Encoder from std.codec\nstruct U(Schema) {\n    id: int\n}\n",
        &[],
    ),
    (
        "derive, no field",
        "import Schema, Decoder, Encoder from std.codec\nstruct U(Schema) {\n}\n",
        &[],
    ),
];

#[test]
fn unused_import_grid() {
    let mut bad = String::new();
    for (name, src, warns) in CELLS {
        let t = TmpDir::new();
        t.write("chezzi.toml", "[project]\n");
        t.write("lib.chz", LIB);
        t.write("macros.chz", MACROS);
        t.write("libcmp.chz", &format!("import std.cmp\n{LIB}"));
        t.write("viacmp.chz", "import std.cmp\n");
        t.write("pkg/deep.chz", "fn d() -> int {\n    return 3\n}\n");
        let main = t.write("main.chz", src);
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["check", main.to_str().unwrap()])
            .output()
            .expect("run chezzi check");
        let err = String::from_utf8_lossy(&out.stderr);
        let mut got: Vec<&str> = err
            .lines()
            .filter_map(|l| l.split_once("unused import '")?.1.split_once('\''))
            .map(|(n, _)| n)
            .collect();
        got.sort_unstable();
        // `macros.chz` has one unused import when it is in the graph: `g`.
        let mut want = warns.to_vec();
        if src.contains("from macros") {
            want.push("g");
        }
        if !out.status.success() || got != want {
            bad.push_str(&format!("[{name}] want {want:?}, got {got:?}\n{err}\n"));
        }
    }
    assert!(bad.is_empty(), "\n{bad}");
}

/// `(name, shapes/mod.chz, names that warn)`: a front file imports its own directory for its importers.
const FRONT_CELLS: &[(&str, &str, &[&str])] = &[
    ("child module", "import .circle\n", &[]),
    ("child module, from the root", "import shapes.circle\n", &[]),
    ("child directory", "import .solid\n", &[]),
    ("child, other alias", "import .circle as c\n", &["c"]),
    ("deeper module", "import .solid.cube\n", &["cube"]),
    ("from a child", "import f, g from .circle\n", &[]),
    (
        "from a child, from the root",
        "import f from shapes.circle\n",
        &[],
    ),
    ("from a deeper module", "import c from .solid.cube\n", &[]),
    ("from another directory", "import f from lib\n", &["f"]),
    ("module of another directory", "import lib\n", &["lib"]),
    ("std module", "import std.json\n", &["json"]),
    ("from std", "import json from std\n", &["json"]),
];

#[test]
fn unused_import_in_a_front_file() {
    let mut bad = String::new();
    // The same text in a plain file of the directory keeps every warning.
    for (name, src, warns) in FRONT_CELLS {
        for (file, main) in [
            ("shapes/mod.chz", "import shapes as _\n"),
            ("shapes/plain.chz", "import shapes.plain as _\n"),
        ] {
            let t = TmpDir::new();
            t.write("chezzi.toml", "[project]\n");
            t.write("lib.chz", LIB);
            t.write("shapes/circle.chz", LIB);
            t.write("shapes/solid/mod.chz", "");
            t.write("shapes/solid/cube.chz", "c := 1\n");
            t.write(file, src);
            let main = t.write("main.chz", main);
            let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
                .args(["check", main.to_str().unwrap()])
                .output()
                .expect("run chezzi check");
            let err = String::from_utf8_lossy(&out.stderr);
            let got = err.matches("unused import '").count();
            let named = warns
                .iter()
                .all(|w| err.contains(&format!("unused import '{w}'")));
            let want = if file == "shapes/mod.chz" {
                warns.len()
            } else {
                1 + src.matches(',').count()
            };
            if !out.status.success() || !named || got != want {
                bad.push_str(&format!("[{name}, {file}] want {want}: {warns:?}\n{err}\n"));
            }
        }
    }
    assert!(bad.is_empty(), "\n{bad}");
}

/// The warning stands at the name and says what to write instead.
#[test]
fn unused_import_text() {
    let t = TmpDir::new();
    t.write("lib.chz", LIB);
    let main = t.write(
        "main.chz",
        "import std.json\nimport g, f from lib\nprint(g())\nimport Color from lib\nimport Red from Color\nimport regex as r from std\n",
    );
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(["check", main.to_str().unwrap()])
        .output()
        .expect("run chezzi check");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "a warning keeps exit code 0: {err}");
    for want in [
        "main.chz:1:12): unused import 'json': remove it, or write 'import std.json as _' if only its top level must run",
        "main.chz:2:11): unused import 'f': remove it, or write 'f as f' to pass it on to importers",
        "main.chz:5:8): unused import 'Red': remove it\n",
        "main.chz:6:17): unused import 'r': remove it, or write 'import std.regex as _' if only its top level must run",
    ] {
        assert!(err.contains(want), "want {want}\ngot {err}");
    }
}
