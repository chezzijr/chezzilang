//! TICKET-180: the name-resolution grid. Every binder kind x every name kind it can shadow
//! x every position the name can be read in, one generated program per cell, run through the
//! built `chezzi` binary. The expected value is the CPython / Rust meaning: the innermost
//! binding wins, and a module binds each name once, a type included (owner 2026-10-16), so a
//! same-module `fn S` beside a type `S` is a second binding.
//!
//! The checker decides what a name means and the compiler reads that decision
//! (`checker::ResolutionTable`). A red cell here means the two halves disagree again.

use crate::support::grid_tests::assert_rows;
use std::path::{Path, PathBuf};
use std::process::Command;

enum Expect {
    Prints(String),
    /// A declaration the language rejects by a named rule; the fragment is part of the message.
    Rejects(&'static str),
}

struct Cell {
    name: String,
    files: Vec<(String, String)>,
    expect: Expect,
}

/// The module name a declaration binds; a type binds it too (owner 2026-10-16).
#[derive(Clone, Copy, PartialEq)]
enum Binds {
    /// No module name: a builtin, or a name that is a member of a module.
    Nothing,
    /// The name came from an import.
    Import,
    /// The module declares the name itself.
    Own,
}

/// A name the binder shadows, and the declaration that puts it in scope.
struct Kind {
    tag: &'static str,
    name: &'static str,
    decl: &'static str,
    /// The argument the call cell passes (the defaulted-fn kind calls `f(1)`).
    arg: u32,
    /// The module name the declaration binds, if any.
    binds: Binds,
}

const KINDS: &[Kind] = &[
    Kind {
        tag: "builtin_fn",
        name: "ord",
        decl: "",
        arg: 4,
        binds: Binds::Nothing,
    },
    Kind {
        tag: "builtin_ctor",
        name: "Channel",
        decl: "",
        arg: 4,
        binds: Binds::Nothing,
    },
    Kind {
        tag: "std_ctor",
        name: "timer",
        decl: "import std.time\n",
        arg: 4,
        binds: Binds::Nothing,
    },
    Kind {
        tag: "struct",
        name: "P",
        decl: "struct P {\n    x: int\n}\n",
        arg: 4,
        binds: Binds::Own,
    },
    Kind {
        tag: "enum",
        name: "E",
        decl: "enum E {\n    A\n}\n",
        arg: 4,
        binds: Binds::Own,
    },
    Kind {
        tag: "alias",
        name: "Q",
        decl: "struct P {\n    x: int\n}\ntype Q = P\n",
        arg: 4,
        binds: Binds::Own,
    },
    Kind {
        tag: "imported_fn",
        name: "f",
        decl: "import f from lib\n",
        arg: 4,
        binds: Binds::Import,
    },
    Kind {
        tag: "imported_type",
        name: "T",
        decl: "import T from lib\n",
        arg: 4,
        binds: Binds::Import,
    },
    Kind {
        tag: "module",
        name: "math",
        decl: "import std.math\n",
        arg: 4,
        binds: Binds::Import,
    },
    // A defaulted fn: the checker binds its omitted argument (TICKET-182).
    Kind {
        tag: "defaulted_fn",
        name: "f",
        decl: "fn f(a: int, b: int = 10) -> int {\n    return a + b\n}\n",
        arg: 1,
        binds: Binds::Own,
    },
    // TICKET-300: a compiler-temp spelling is an ordinary user name.
    Kind {
        tag: "temp_spelled",
        name: "__opt1",
        decl: "",
        arg: 4,
        binds: Binds::Nothing,
    },
    Kind {
        tag: "temp_spelled_recv",
        name: "__optrecv1",
        decl: "",
        arg: 4,
        binds: Binds::Nothing,
    },
];

const LIB: &str = "struct T {\n    x: int\n}\nfn f(n: int) -> str {\n    return \"L{n}\"\n}\nfn h(n: int) -> str {\n    return \"B{n}\"\n}\n";

const S_DECL: &str =
    "struct S {\n    k: int\n    fn h(self, n: int) -> str {\n        return \"B{n}\"\n    }\n}\n";

/// What the binder binds and how the cell reads it.
struct Pos {
    tag: &'static str,
    ty: &'static str,
    ret: &'static str,
    zero: &'static str,
    value: String,
    read: String,
    expect: String,
}

fn positions(k: &Kind) -> Vec<Pos> {
    let n = k.name;
    vec![
        Pos {
            tag: "call",
            ty: "fn(int) -> str",
            ret: "str",
            zero: "\"\"",
            value: "fn(n: int) -> str: \"B{n}\"".into(),
            read: format!("{n}({})", k.arg),
            expect: format!("B{}", k.arg),
        },
        Pos {
            tag: "value",
            ty: "int",
            ret: "int",
            zero: "0",
            value: "7".into(),
            read: n.into(),
            expect: "7".into(),
        },
        Pos {
            tag: "member",
            ty: "S",
            ret: "str",
            zero: "\"\"",
            value: "S(k=4)".into(),
            read: format!("{n}.h(4)"),
            expect: "B4".into(),
        },
    ]
}

/// The enum and `ALL` come from one list, so a new binder is in `ALL`; every decision below is an
/// exhaustive `match`, so the build fails until it decides the variant.
macro_rules! binders {
    ($($v:ident),+ $(,)?) => {
        #[derive(Clone, Copy, PartialEq)]
        enum Binder {
            $($v),+
        }
        impl Binder {
            const ALL: &'static [Binder] = &[$(Binder::$v),+];
        }
    };
}

binders!(
    Param,
    Local,
    ToplevelLet,
    ForVar,
    MatchBinding,
    ClosureParam,
    ComprehensionVar,
    WaitRecv,
    NestedFn,
    ToplevelFn,
    ImportAlias,
    MatchCapture,
    ElseErr,
    StmtElseErr
);

impl Binder {
    fn tag(self) -> &'static str {
        match self {
            Binder::Param => "param",
            Binder::Local => "local",
            Binder::ToplevelLet => "toplevel_let",
            Binder::ForVar => "for_var",
            Binder::MatchBinding => "match_binding",
            Binder::ClosureParam => "closure_param",
            Binder::ComprehensionVar => "comprehension_var",
            Binder::WaitRecv => "wait_recv",
            Binder::NestedFn => "nested_fn",
            Binder::ToplevelFn => "toplevel_fn",
            Binder::ImportAlias => "import_alias",
            Binder::MatchCapture => "match_capture",
            Binder::ElseErr => "else_err",
            Binder::StmtElseErr => "stmt_else_err",
        }
    }

    /// Does the binder declare a name of the MODULE (a top-level let, fn or import alias)? The
    /// other eight bind in a scope below it.
    fn binds_module_name(self) -> bool {
        match self {
            Binder::ToplevelLet | Binder::ToplevelFn | Binder::ImportAlias => true,
            Binder::Param
            | Binder::Local
            | Binder::ForVar
            | Binder::MatchBinding
            | Binder::ClosureParam
            | Binder::ComprehensionVar
            | Binder::WaitRecv
            | Binder::NestedFn
            | Binder::MatchCapture
            | Binder::ElseErr
            | Binder::StmtElseErr => false,
        }
    }
}

/// The cell's expected rejection, from the one fact both sides carry: does the binder declare a
/// module name, and does the name already hold one. A module binds each name once.
fn rejection(binder: Binder, prior: Binds) -> Option<&'static str> {
    match (binder.binds_module_name(), prior) {
        (false, _) | (true, Binds::Nothing) => None,
        (true, Binds::Import) => Some("is already imported"),
        (true, Binds::Own) => Some("is already defined"),
    }
}

/// The binder kinds that bind a VALUE; `None` when the binder cannot bind this position.
fn bind(binder: Binder, n: &str, p: &Pos) -> Option<String> {
    let (ty, ret, zero, e, r) = (p.ty, p.ret, p.zero, &p.value, &p.read);
    match binder {
        Binder::Param => Some(format!(
            "fn g({n}: {ty}) -> {ret} {{\n    return {r}\n}}\nprint(g({e}))\n"
        )),
        Binder::Local => Some(format!(
            "fn g() -> {ret} {{\n    {n} := {e}\n    return {r}\n}}\nprint(g())\n"
        )),
        Binder::ToplevelLet => Some(format!("{n} := {e}\nprint({r})\n")),
        Binder::ForVar => Some(format!("for {n} in [{e}] {{\n    print({r})\n}}\n")),
        Binder::MatchBinding => Some(format!(
            "match ?{e} {{\n    ?{n}: print({r})\n    None: print(\"none\")\n}}\n"
        )),
        Binder::ClosureParam => Some(format!("print((fn({n}: {ty}) -> {ret}: {r})({e}))\n")),
        Binder::ComprehensionVar => Some(format!("print([{r} for {n} in [{e}]][0])\n")),
        Binder::WaitRecv => Some(format!(
            "fn g() -> {ret} {{\n    ch := Channel[{ty}](1)\n    ch.send({e})\n    out := {zero}\n    wait {{\n        {n} := ch.recv() {{\n            {n} := {n} else: panic(\"ch closed\")\n            out = {r}\n        }}\n    }}\n    return out\n}}\nprint(g())\n"
        )),
        Binder::NestedFn => (p.tag == "call").then(|| {
            format!(
                "fn g() -> str {{\n    fn {n}(n: int) -> str {{\n        return \"B{{n}}\"\n    }}\n    return {r}\n}}\nprint(g())\n"
            )
        }),
        Binder::ToplevelFn => (p.tag == "call").then(|| {
            format!("fn {n}(n: int) -> str {{\n    return \"B{{n}}\"\n}}\nprint({r})\n")
        }),
        Binder::ImportAlias => {
            (p.tag == "member").then(|| format!("import lib as {n}\nprint({r})\n"))
        }
        Binder::MatchCapture => {
            (p.tag != "call").then(|| format!("match {e} {{\n    {n}: print({r})\n}}\n"))
        }
        // Only the full-path cells bind an `else` error name.
        Binder::ElseErr | Binder::StmtElseErr => None,
    }
}

/// Cells the language rejects by a named declaration rule, with the rule.
fn named_rejection(b: Binder, k: &Kind) -> Option<&'static str> {
    rejection(b, k.binds)
}

// One test per declaration kind, and per family of cells outside the kind x position grid.
grid_tests!(ROWS in name_resolution: [
    builtin_fn, builtin_ctor, std_ctor, r#struct, r#enum, alias, imported_fn, imported_type, module, defaulted_fn, temp_spelled, temp_spelled_recv,
    same_module_fn, p2, field, order, typed_use, head_shape, t187, full_path, submodule_hides_member, self_keyword
] => crate::name_resolution_grid::assert_row);

#[test]
fn every_kind_has_a_test() {
    let is_kind = |row: &&str| KINDS.iter().any(|k| k.tag == *row);
    let rows: Vec<&str> = ROWS.iter().copied().filter(is_kind).collect();
    assert_rows(&rows, KINDS.iter().map(|k| k.tag));
}

fn cells_of(row: &str) -> Vec<Cell> {
    match row {
        "same_module_fn" => same_module_fn_cells(),
        "p2" => p2_cells(),
        "field" => field_cells(),
        "order" => order_cells(),
        "typed_use" => typed_use_cells(),
        "head_shape" => head_shape_cells(),
        "t187" => t187_cells(),
        "full_path" => full_path_cells(),
        "submodule_hides_member" => submodule_hides_member_cells(),
        "self_keyword" => self_keyword_cells(),
        kind => kind_cells(KINDS.iter().find(|k| k.tag == kind).expect("a kind")),
    }
}

fn kind_cells(k: &Kind) -> Vec<Cell> {
    let mut cells = Vec::new();
    for p in positions(k) {
        for &binder in Binder::ALL {
            let Some(body) = bind(binder, k.name, &p) else {
                continue;
            };
            let src = format!("{}{S_DECL}{body}", k.decl);
            let expect = match named_rejection(binder, k) {
                Some(frag) => Expect::Rejects(frag),
                None => Expect::Prints(p.expect.clone()),
            };
            cells.push(Cell {
                name: format!("{}/{}/{}", binder.tag(), k.tag, p.tag),
                files: vec![("main.chz".into(), src), ("lib.chz".into(), LIB.into())],
                expect,
            });
        }
    }
    // Pattern head: a bare catch-all arm named like the declaration binds the scrutinee.
    cells.push(Cell {
        name: format!("match_arm/{}/pattern", k.tag),
        files: vec![
            (
                "main.chz".into(),
                format!(
                    "{}match 5 {{\n    {n}: print({n})\n}}\n",
                    k.decl,
                    n = k.name
                ),
            ),
            ("lib.chz".into(), LIB.into()),
        ],
        expect: Expect::Prints("5".into()),
    });
    cells
}

const SHAPES_LIB: &str = r#"struct T {
    x: int
}
enum E {
    A
    B(int)
}
fn f(n: int) -> str {
    return "L{n}"
}
fn g[U](v: U) -> U {
    return v
}
struct Box[V] {
    v: V
    fn of(v: V) -> Box[V] {
        return Box(v)
    }
}
fn say(n: int) {
    print("D{n}")
}
"#;

const SHAPES_MAIN: &str = r#"import lib
import std.json
struct S {
    k: int
    fn make(k: int) -> S {
        return S(k)
    }
    fn shout(n: int) {
        print("S{n}")
    }
    fn get(self) -> int {
        return self.k
    }
}
enum C {
    Red
    Val(int)
}
struct Box[V] {
    v: V
    fn of(v: V) -> Box[V] {
        return Box(v)
    }
    fn pick[W](v: V, w: W) -> W {
        return w
    }
}
struct Pair[A, B] {
    a: A
    b: B
    fn of(a: A, b: B) -> Pair[A, B] {
        return Pair(a, b)
    }
}
fn run_defer() {
    defer lib.say(21)
    defer S.shout(22)
    print("body")
}
fn h(n: int) -> int {
    return n + 1
}
fn id[U](v: U) -> U {
    return v
}
print(h(1))
print(lib.f(2))
print(lib.T(3))
print(S.make(4))
print(C.Red)
print(C.Val(5))
print(lib.E.A)
print(lib.E.B(6))
print(Box[int].of(7))
print(Pair[int, str].of(8, "p"))
s := S(9)
print(s.get())
print(lib.g[int](10))
print(Box[int].pick[str](11, "w"))
print(S.make(12).k)
xs := [S(13)]
print(xs[0].k)
fi := id[int]
print(fi(14))
lf := lib.f
print(lf(15))
m := match C.Val(18) {
    C.Val(n): n
    C.Red: 0
}
print(m)
n2 := match lib.E.B(19) {
    lib.E.B(n): n
    _: 0
}
print(n2)
r := json.decode[lib.T]("{{\"x\": 20}}")
print(r)
run_defer()
parallel {
    spawn lib.say(23)
}
"#;

const SHAPES_OUT: &str = "2\nL2\nT(x=3)\nS(k=4)\nRed\nVal(5)\nA\nB(6)\nBox(v=7)\nPair(a=8, b='p')\n9\n10\nw\n12\n13\n14\nL15\n18\n19\nT(x=20)\nbody\nS22\nD21\nD23";

/// One program with every head position the compiler lowers as a name. A node the compiler reads
/// without a checker record turns it red with `internal: no name resolution recorded`.
fn head_shape_cells() -> Vec<Cell> {
    vec![with_lib(
        "shapes/every_head_position",
        SHAPES_MAIN,
        SHAPES_LIB,
        Expect::Prints(SHAPES_OUT.into()),
    )]
}

fn one(name: &str, main: String, expect: Expect) -> Cell {
    Cell {
        name: name.into(),
        files: vec![("main.chz".into(), main)],
        expect,
    }
}

fn with_lib(name: &str, main: &str, lib: &str, expect: Expect) -> Cell {
    Cell {
        name: name.into(),
        files: vec![
            ("main.chz".into(), main.into()),
            ("lib.chz".into(), lib.into()),
        ],
        expect,
    }
}

/// A same-module `fn S` beside a type `S` is a second binding (owner 2026-10-16).
fn same_module_fn_cells() -> Vec<Cell> {
    let p = "struct P {\n    x: int\n}\n";
    let bn = "(n: int) -> str {\n    return \"B{n}\"\n}\n";
    vec![
        one(
            "toplevel_fn/struct/raw_ctor_in_own_body",
            format!("{p}fn P(n: int) -> P {{\n    return P(n)\n}}\nprint(P(4))\n"),
            Expect::Rejects("is already defined"),
        ),
        one(
            "toplevel_fn/struct/value_read_in_own_body",
            format!(
                "{p}fn P(x: int) -> P {{\n    if x > 100 {{\n        return P(x=x)\n    }}\n    f := P\n    return f(x + 100)\n}}\nprint(P(4))\n"
            ),
            Expect::Rejects("is already defined"),
        ),
        // A variant lives under its enum, so a top-level `fn` may share its name; the bare call
        // is the fn, as the bare read is (Rust: `fn Circle` beside `Shape::Circle` prints `1`).
        one(
            "toplevel_fn/variant_name/call",
            "enum Shape {\n    Circle(int)\n}\nfn Circle() -> int {\n    return 1\n}\nprint(Circle(), Shape.Circle(2))\n".into(),
            Expect::Prints("1 Circle(2)".into()),
        ),
        // `None` is a value, not a constructor (Rust E0618 `expected function, found Option<_>`).
        one(
            "builtin/none/called",
            "x := None(1)\n".into(),
            Expect::Rejects("is not callable"),
        ),
        one(
            "toplevel_fn/alias/k2_recursive_call",
            format!(
                "{p}type Q = P\nfn Q(s: str) -> P {{\n    if s == \"\" {{\n        return P(0)\n    }}\n    return Q(s[1..])\n}}\nprint(Q(\"abc\"))\n"
            ),
            Expect::Rejects("is already defined"),
        ),
        with_lib(
            "importer/struct/qualified_call",
            "import lib\nprint(lib.P(4))\n",
            &format!("{p}fn P{bn}"),
            Expect::Rejects("is already defined"),
        ),
        with_lib(
            "importer/alias/qualified_call",
            "import lib\nprint(lib.Q(4))\n",
            &format!("{p}type Q = P\nfn Q{bn}"),
            Expect::Rejects("is already defined"),
        ),
        with_lib(
            "importer/alias/k3_str_arg",
            "import lib\nprint(lib.Q(\"abc\"))\n",
            &format!("{p}type Q = P\nfn Q(s: str) -> P {{\n    return P(s.len())\n}}\n"),
            Expect::Rejects("is already defined"),
        ),
        with_lib(
            "importer/alias/k3_int_arg",
            "import lib\nprint(lib.Q(5))\n",
            &format!("{p}type Q = P\nfn Q(s: str) -> P {{\n    return P(s.len())\n}}\n"),
            Expect::Rejects("is already defined"),
        ),
    ]
}

fn p2_cells() -> Vec<Cell> {
    let b = "struct P {\n    x: int\n}\n".to_string();
    vec![
        Cell {
            name: "p2/alias_of_ambiguous_module_type".into(),
            files: vec![
                (
                    "main.chz".into(),
                    "import x.b\nimport y.b\ntype R = b.P\nprint(R(1))\n".into(),
                ),
                ("x/b.chz".into(), b.clone()),
                ("y/b.chz".into(), b),
            ],
            expect: Expect::Rejects("'b' is ambiguous"),
        },
        one(
            "p2/generic_alias_turbofish",
            "struct Box[T] {\n    v: T\n}\ntype BB = Box\nprint(BB[int](9))\n".into(),
            Expect::Prints("Box(v=9)".into()),
        ),
    ]
}

const FIELD_LIB: &str = "struct T {\n    x: int\n}\nfn f(n: int) -> str {\n    return \"L{n}\"\n}\nfn h(n: int) -> str {\n    return \"B{n}\"\n}\nenum E {\n    A\n}\nA := 4\nk := 4\n";

const FIELD_DECLS: &str = "struct V {\n    A: int\n    k: int\n    pi: int\n}\nstruct W {\n    E: V\n}\nfn id(v: int) -> int {\n    return v\n}\n";

/// A head a value binder can hide in a value-field read `X.m`.
struct FieldHead {
    tag: &'static str,
    name: &'static str,
    decl: &'static str,
    member: &'static str,
    ty: &'static str,
    value: &'static str,
    /// The module name the head binds.
    binds: Binds,
}

const VV: &str = "V(A=4, k=4, pi=4)";

#[rustfmt::skip]
const FIELD_HEADS: &[FieldHead] = &[
    FieldHead { tag: "struct", name: "P", decl: "struct P {\n    x: int\n}\n", member: "k", ty: "V", value: VV, binds: Binds::Own },
    FieldHead { tag: "enum", name: "E", decl: "enum E {\n    A\n}\n", member: "A", ty: "V", value: VV, binds: Binds::Own },
    FieldHead { tag: "enum_alias", name: "R", decl: "enum E {\n    A\n}\ntype R = E\n", member: "A", ty: "V", value: VV, binds: Binds::Own },
    FieldHead { tag: "alias", name: "Q", decl: "struct P {\n    x: int\n}\ntype Q = P\n", member: "k", ty: "V", value: VV, binds: Binds::Own },
    FieldHead { tag: "imported_type", name: "T", decl: "import T from lib\n", member: "k", ty: "V", value: VV, binds: Binds::Import },
    FieldHead { tag: "module", name: "math", decl: "import std.math\n", member: "pi", ty: "V", value: VV, binds: Binds::Import },
    FieldHead { tag: "qualified_enum", name: "lib", decl: "import lib\n", member: "E.A", ty: "W", value: "W(E=V(A=4, k=4, pi=4))", binds: Binds::Import },
];

/// The read `r` in one context, every line indented `ind` spaces.
fn field_block(r: &str, ctx: &str, ind: usize) -> String {
    let lines: Vec<String> = match ctx {
        "read" => vec![format!("print({r})")],
        "arg" => vec![format!("print(id({r}))")],
        "scrutinee" => vec![
            format!("m := match {r} {{"),
            "    v: v".into(),
            "}".into(),
            "print(m)".into(),
        ],
        _ => vec![
            "fn ret() -> int {".into(),
            format!("    return {r}"),
            "}".into(),
            "print(ret())".into(),
        ],
    };
    let pad = " ".repeat(ind);
    lines.iter().map(|l| format!("{pad}{l}\n")).collect()
}

fn field_bind(binder: Binder, n: &str, ty: &str, e: &str, r: &str, ctx: &str) -> Option<String> {
    let b = |ind| field_block(r, ctx, ind);
    // A closure body is one expression: only the `read` and `arg` contexts fit.
    let one_expr = || match ctx {
        "read" => Some(r.to_string()),
        "arg" => Some(format!("id({r})")),
        _ => None,
    };
    match binder {
        Binder::Param => Some(format!("fn g({n}: {ty}) {{\n{}}}\ng({e})\n", b(4))),
        Binder::Local => Some(format!("fn g() {{\n    {n} := {e}\n{}}}\ng()\n", b(4))),
        Binder::ToplevelLet => Some(format!("{n} := {e}\n{}", b(0))),
        Binder::ForVar => Some(format!("for {n} in [{e}] {{\n{}}}\n", b(4))),
        Binder::MatchBinding => Some(format!(
            "match ?{e} {{\n    ?{n} {{\n{}    }}\n    None: print(\"none\")\n}}\n",
            b(8)
        )),
        Binder::WaitRecv => Some(format!(
            "fn g() {{\n    ch := Channel[{ty}](1)\n    ch.send({e})\n    wait {{\n        {n} := ch.recv() {{\n            {n} := {n} else: panic(\"ch closed\")\n{}        }}\n    }}\n}}\ng()\n",
            b(12)
        )),
        Binder::ImportAlias => Some(format!("import lib as {n}\n{}", b(0))),
        Binder::ClosureParam => {
            one_expr().map(|x| format!("print((fn({n}: {ty}) -> int: {x})({e}))\n"))
        }
        Binder::ComprehensionVar => {
            one_expr().map(|x| format!("print([{x} for {n} in [{e}]][0])\n"))
        }
        // A fn is no value binder of a field read.
        Binder::NestedFn
        | Binder::ToplevelFn
        | Binder::MatchCapture
        | Binder::ElseErr
        | Binder::StmtElseErr => None,
    }
}

fn field_rejection(b: Binder, h: &FieldHead) -> Option<&'static str> {
    rejection(b, h.binds)
}

/// The value-field read position: a value binder named like a type or module, read as `X.m`
/// (not called) in a print, an argument, a match scrutinee and a return.
fn field_cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for h in FIELD_HEADS {
        for ctx in ["read", "arg", "scrutinee", "return"] {
            for &binder in Binder::ALL {
                let r = format!("{}.{}", h.name, h.member);
                let Some(body) = field_bind(binder, h.name, h.ty, h.value, &r, ctx) else {
                    continue;
                };
                let expect = match field_rejection(binder, h) {
                    Some(frag) => Expect::Rejects(frag),
                    None => Expect::Prints("4".into()),
                };
                cells.push(with_lib(
                    &format!("{}/{}/field_{ctx}", binder.tag(), h.tag),
                    &format!("{}{FIELD_DECLS}{body}", h.decl),
                    FIELD_LIB,
                    expect,
                ));
            }
        }
    }
    cells
}

const ORDER_PRE: &str = "struct V {\n    A: int\n}\n";

const ORDER_LIB: &str = "A := 4\n";

/// A top-level binding named like a builtin, a type or an enum, read in a fn body.
struct OrderHead {
    tag: &'static str,
    binding: &'static str,
    body: &'static [&'static str],
    /// The same head as one expression, for the inline body whose type is inferred.
    inline: &'static str,
    ret: &'static str,
    out: &'static str,
    /// The typed-use cell's `y: <wrong> = g()` and the rejection it expects.
    wrong: &'static str,
    rejects: &'static str,
}

const ORD_BIND: &str = "ord := fn(s: str) -> int: 1000\n";
const P_BIND: &str = "p := fn(n: int) -> str: \"v{n}\"\n";
const INT_AS_STR: &str = "cannot assign int to variable of type str";
const STR_AS_INT: &str = "cannot assign str to variable of type int";

#[rustfmt::skip]
const ORDER_HEADS: &[OrderHead] = &[
    OrderHead { tag: "ord_call", binding: ORD_BIND, body: &["return ord(\"a\")"], inline: "ord(\"a\")", ret: "int", out: "1000", wrong: "str", rejects: INT_AS_STR },
    OrderHead { tag: "ord_read", binding: ORD_BIND, body: &["h := ord", "return h(\"a\")"], inline: "[ord][0](\"a\")", ret: "int", out: "1000", wrong: "str", rejects: INT_AS_STR },
    OrderHead { tag: "p_call", binding: P_BIND, body: &["return p(4)"], inline: "p(4)", ret: "str", out: "v4", wrong: "int", rejects: STR_AS_INT },
    OrderHead { tag: "p_read", binding: P_BIND, body: &["h := p", "return h(4)"], inline: "[p][0](4)", ret: "str", out: "v4", wrong: "int", rejects: STR_AS_INT },
    OrderHead { tag: "e_field", binding: "e := V(4)\n", body: &["return e.A"], inline: "e.A", ret: "int", out: "4", wrong: "str", rejects: INT_AS_STR },
    OrderHead { tag: "x_read", binding: "x := 5\n", body: &["return x"], inline: "x", ret: "int", out: "5", wrong: "str", rejects: INT_AS_STR },
];

/// `fn g` over the head: an inline expression body, whose type is inferred, or an annotated block
/// body.
fn order_fn(h: &OrderHead, annotated: bool) -> String {
    if !annotated {
        return format!("fn g(): {}\n", h.inline);
    }
    let sig = format!("fn g() -> {} {{\n", h.ret);
    let body: String = h.body.iter().map(|l| format!("    {l}\n")).collect();
    format!("{sig}{body}}}\n")
}

fn order_pair(h: &OrderHead, before: bool, annotated: bool) -> String {
    let f = order_fn(h, annotated);
    if before {
        format!("{ORDER_PRE}{}{f}", h.binding)
    } else {
        format!("{ORDER_PRE}{f}{}", h.binding)
    }
}

/// Walk order (owner notes 06:58Z, 08:31Z): a fn body's head is the top-level binding whether
/// the binding is above or below the fn, and no answer depends on which checker walk decides it.
fn order_cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for h in ORDER_HEADS {
        for (ann, annotated) in [("inferred", false), ("annotated", true)] {
            for (order, before) in [("before", true), ("after", false)] {
                cells.push(with_lib(
                    &format!("order/{order}/{ann}/{}", h.tag),
                    &format!("{}print(g())\n", order_pair(h, before, annotated)),
                    ORDER_LIB,
                    Expect::Prints(h.out.into()),
                ));
            }
        }
    }
    let p = "struct P {\n    x: int\n}\n";
    let fn_p = "fn P(n: int) -> str {\n    return \"B{n}\"\n}\n";
    let g_p = "fn g(): P(4)\n";
    let e = "enum E {\n    A\n}\n";
    let g_e = "fn g(): E.A\n";
    let imp = "import lib as E\n";
    let raw = [
        (
            "swap/fn_first/call",
            format!("{p}{fn_p}{g_p}print(g())\n"),
            Expect::Rejects("is already defined"),
        ),
        (
            "swap/fn_last/call",
            format!("{p}{g_p}{fn_p}print(g())\n"),
            Expect::Rejects("is already defined"),
        ),
        // A whole-module import and a same-module type may not share a name, in either order;
        // the enum comes first in both, so the error names it.
        (
            "swap/import_first/enum_field",
            format!("{e}{imp}{g_e}print(g())\n"),
            Expect::Rejects("type 'E' is already defined"),
        ),
        (
            "swap/import_last/enum_field",
            format!("{e}{g_e}{imp}print(g())\n"),
            Expect::Rejects("type 'E' is already defined"),
        ),
        // Top-level statements keep lexical order (owner 07:27Z, Q2 (b); CPython).
        (
            "toplevel/builtin_call_above_let",
            format!("print(ord(\"a\"))\n{ORD_BIND}print(ord(\"a\"))\n"),
            Expect::Prints("97\n1000".into()),
        ),
        (
            "toplevel/builtin_read_above_let",
            format!("f := ord\nprint(f(\"a\"))\n{ORD_BIND}print(ord(\"a\"))\n"),
            Expect::Prints("97\n1000".into()),
        ),
        (
            "toplevel/enum_field_above_let",
            format!("enum E {{\n    A\n}}\n{ORDER_PRE}print(E.A)\nE := V(4)\nprint(E.A)\n"),
            Expect::Rejects("is already defined"),
        ),
        (
            "order/after/closure/ord_call",
            format!("f := fn() -> int: ord(\"a\")\n{ORD_BIND}print(f())\n"),
            Expect::Prints("1000".into()),
        ),
        (
            "order/inferred_return_type_of_a_global",
            "x := \"s\"\nfn f(): x\ny: int = f()\nprint(y)\n".into(),
            Expect::Rejects(STR_AS_INT),
        ),
    ];
    for (name, main, expect) in raw {
        cells.push(with_lib(name, &main, ORDER_LIB, expect));
    }
    cells
}

/// Typed use (plan-validation 08:28Z): an inferred `fn g` returns the global's type in both
/// orders, so a wrong annotation at the use site is rejected with the exact type.
fn typed_use_cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for h in ORDER_HEADS {
        for (order, before) in [("before", true), ("after", false)] {
            cells.push(with_lib(
                &format!("typed_use/{order}/{}", h.tag),
                &format!(
                    "{}y: {} = g()\nprint(y)\n",
                    order_pair(h, before, false),
                    h.wrong
                ),
                ORDER_LIB,
                Expect::Rejects(h.rejects),
            ));
        }
    }
    cells
}

fn files(name: &str, fs: &[(&str, &str)], expect: Expect) -> Cell {
    Cell {
        name: name.into(),
        files: fs
            .iter()
            .map(|(p, s)| (p.to_string(), s.to_string()))
            .collect(),
        expect,
    }
}

/// TICKET-187: type position (bound through a local or qualified alias, from-import of an alias
/// with a fn twin), generic fn value (qualified and from-import; same-named and differently-named
/// caller `T`; pinned by annotation; HOF argument), and `.decode[T]` on every receiver kind.
fn t187_cells() -> Vec<Cell> {
    let named = "protocol Named {\n    fn name(self) -> str\n}\n";
    let show = "struct A(N) {\n    fn name(self) -> str {\n        return \"a\"\n    }\n}\nfn show[T: N](x: T) -> str {\n    return x.name()\n}\nprint(show(A()))\n";
    let pick = |tp: &str, f: &str| {
        format!(
            "import std.cmp\nstruct P {{\n    x: int\n}}\nfn pick[{tp}](a: {tp}, b: {tp}) -> {tp} {{\n    f := {f}\n    return f(a, b)\n}}\nprint(pick(P(1), P(2)).x)\n"
        )
    };
    let user_decode =
        "struct S {\n    fn decode[T](self, s: str) -> str {\n        return \"user\"\n    }\n}\n";
    vec![
        one(
            "t187/bound/local_alias",
            format!("{named}type N = Named\n{show}"),
            Expect::Prints("a".into()),
        ),
        files(
            "t187/bound/qualified_alias",
            &[
                (
                    "main.chz",
                    &format!("import named\ntype N = named.Named\n{show}"),
                ),
                ("named.chz", named),
            ],
            Expect::Prints("a".into()),
        ),
        with_lib(
            "t187/from_import/alias_ctor",
            "import Q from lib\nq: Q = Q(s=\"ab\")\nprint(q.s.len())\n",
            "struct P {\n    s: str\n}\ntype Q = P\n",
            Expect::Prints("2".into()),
        ),
        one(
            "t187/generic_value/qualified/same_name",
            pick("T", "cmp.max"),
            // The later call pins the local to the caller's `T`, whose Comparable bound fails.
            Expect::Rejects("does not satisfy Comparable"),
        ),
        one(
            "t187/generic_value/qualified/other_name",
            pick("U", "cmp.max"),
            Expect::Rejects("does not satisfy Comparable"),
        ),
        one(
            "t187/generic_value/from_import/same_name",
            pick("T", "max").replace("import std.cmp", "import max from std.cmp"),
            Expect::Rejects("does not satisfy Comparable"),
        ),
        one(
            "t187/generic_value/qualified/pinned",
            "import std.cmp\ng: fn(int, int) -> int = cmp.max\nprint(g(3, 4))\n".into(),
            Expect::Prints("4".into()),
        ),
        one(
            "t187/generic_value/from_import/pinned",
            "import max from std.cmp\ng: fn(int, int) -> int = max\nprint(g(3, 4))\n".into(),
            Expect::Prints("4".into()),
        ),
        one(
            "t187/generic_value/qualified/hof_arg",
            "import std.cmp\nprint([1, 5, 3].fold(0, cmp.max))\n".into(),
            Expect::Prints("5".into()),
        ),
        one(
            "t187/generic_value/from_import/hof_arg",
            "import max from std.cmp\nprint([1, 5, 3].fold(0, max))\n".into(),
            Expect::Prints("5".into()),
        ),
        one(
            "t187/decode/json_module",
            "import std.json\nprint(json.decode[int](\"7\"))\n".into(),
            Expect::Prints("7".into()),
        ),
        one(
            "t187/decode/json_alias",
            "import std.json as j\nprint(j.decode[List[int]](\"[1]\"))\n".into(),
            Expect::Prints("[1]".into()),
        ),
        one(
            "t187/decode/int_receiver",
            "n := 5\nprint(n.decode[int](\"7\"))\n".into(),
            Expect::Rejects("type int has no method 'decode'"),
        ),
        one(
            "t187/decode/user_generic_method",
            format!("{user_decode}print(S().decode[int](\"7\"))\n"),
            Expect::Prints("user".into()),
        ),
        one(
            "t187/decode/local_shadows_json",
            format!(
                "import std.json\n{user_decode}fn main() {{\n    json := S()\n    print(json.decode[int](\"7\"))\n}}\nmain()\n"
            ),
            Expect::Prints("user".into()),
        ),
    ]
}

/// TICKET-300 (P4-1): `import a.b` binds the module path `a.b`; a binder named `a` hides it, so
/// `a.b.K` reads the binder's field chain (Go `fmt := 1; fmt.Println` fails: the local wins).
const FULL_HEAD: &str = "import a.b\nstruct B {\n    K: int\n}\nstruct A(Error) {\n    b: B\n    fn error(self) -> str {\n        return \"e\"\n    }\n}\n";

/// A program that binds `a` with `binder` and reads `a.b.K`; `V` is `A(b=B(K=9))`.
fn full_path_body(b: Binder) -> &'static str {
    match b {
        Binder::Param => "fn g(a: A) -> int {\n    return a.b.K\n}\nprint(g(A(b=B(K=9))))\n",
        Binder::Local => "fn g() -> int {\n    a := A(b=B(K=9))\n    return a.b.K\n}\nprint(g())\n",
        Binder::ToplevelLet => "a := A(b=B(K=9))\nprint(a.b.K)\n",
        Binder::ForVar => "for a in [A(b=B(K=9))] {\n    print(a.b.K)\n}\n",
        Binder::MatchBinding => {
            "match ?A(b=B(K=9)) {\n    ?a: print(a.b.K)\n    None: print(0)\n}\n"
        }
        Binder::ClosureParam => "print((fn(a: A) -> int: a.b.K)(A(b=B(K=9))))\n",
        Binder::ComprehensionVar => "print([a.b.K for a in [A(b=B(K=9))]][0])\n",
        Binder::WaitRecv => {
            "fn g() -> int {\n    ch := Channel[A](1)\n    ch.send(A(b=B(K=9)))\n    out := 0\n    wait {\n        a := ch.recv() {\n            a := a else: panic(\"ch closed\")\n            out = a.b.K\n        }\n    }\n    return out\n}\nprint(g())\n"
        }
        Binder::NestedFn => {
            "fn g() -> int {\n    fn a() -> int {\n        return 1\n    }\n    return a.b.K\n}\nprint(g())\n"
        }
        Binder::ToplevelFn => "fn a() -> int {\n    return 1\n}\nprint(a.b.K)\n",
        Binder::ImportAlias => "import lib as a\nprint(a.b.K)\n",
        Binder::MatchCapture => "match A(b=B(K=9)) {\n    a: print(a.b.K)\n}\n",
        Binder::ElseErr => {
            "fn f() -> int!A {\n    return !A(b=B(K=9))\n}\nfn g() -> int {\n    x := f() else a {\n        return a.b.K\n    }\n    return x\n}\nprint(g())\n"
        }
        Binder::StmtElseErr => {
            "fn f() -> !A {\n    return !A(b=B(K=9))\n}\nfn g() {\n    f() else a {\n        print(a.b.K)\n        return\n    }\n}\ng()\n"
        }
    }
}

fn full_path_expect(b: Binder) -> Expect {
    match b {
        Binder::NestedFn | Binder::ToplevelFn => {
            Expect::Rejects("type fn() -> int has no field 'b'")
        }
        Binder::ImportAlias => Expect::Rejects("module 'a' has no member 'b'"),
        Binder::Param
        | Binder::Local
        | Binder::ToplevelLet
        | Binder::ForVar
        | Binder::MatchBinding
        | Binder::ClosureParam
        | Binder::ComprehensionVar
        | Binder::WaitRecv
        | Binder::MatchCapture
        | Binder::ElseErr
        | Binder::StmtElseErr => Expect::Prints("9".into()),
    }
}

fn full_path_cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for &b in Binder::ALL {
        cells.push(files(
            &format!("full_path/{}", b.tag()),
            &[
                ("main.chz", &format!("{FULL_HEAD}{}", full_path_body(b))),
                ("a/b.chz", "K := 5\n"),
                ("lib.chz", LIB),
            ],
            full_path_expect(b),
        ));
    }
    let plain = [
        ("no_binder", "print(a.b.K)\n", "5"),
        (
            "match_capture_expr",
            "y := match A(b=B(K=9)) {\n    a: a.b.K\n}\nprint(y)\n",
            "9",
        ),
        (
            "match_capture_guard",
            "match A(b=B(K=9)) {\n    a if true: print(a.b.K)\n    _: print(0)\n}\n",
            "9",
        ),
    ];
    for (tag, body, out) in plain {
        cells.push(files(
            &format!("full_path/{tag}"),
            &[
                ("main.chz", &format!("{FULL_HEAD}{body}")),
                ("a/b.chz", "K := 5\n"),
                ("lib.chz", LIB),
            ],
            Expect::Prints(out.into()),
        ));
    }
    // `std.json.decode[int]` as a value: the head is a full module path, not a bound name.
    cells.push(files(
        "full_path/json_decode_value",
        &[(
            "main.chz",
            "import std.json\nf := std.json.decode[int]\nx := f(\"3\") else: panic(\"bad\")\nprint(x + 1)\n",
        )],
        Expect::Prints("4".into()),
    ));
    cells
}

/// `import pkg.deep` makes `pkg.deep` that module (the longest imported prefix), so no call position
/// reads the member `deep` of `pkg.chz` in its place. Without that import the member is called.
fn submodule_hides_member_cells() -> Vec<Cell> {
    const OWN: &str = "fn deep(a: int = 1) -> int {\n    return a\n}\n";
    const GENERIC: &str = "fn deep[T](a: T) -> T {\n    return a\n}\n";
    const CTOR: &str = "struct deep {\n    a: int\n}\n";
    let mut cells = Vec::new();
    for (tag, pkg, call, out) in [
        ("own", OWN, "print(pkg.deep())", "1"),
        (
            "reexport",
            "import deep from lib2\n",
            "print(pkg.deep())",
            "1",
        ),
        ("keyword", OWN, "print(pkg.deep(a=2))", "2"),
        ("generic", GENERIC, "print(pkg.deep(3))", "3"),
        ("turbofish", GENERIC, "print(pkg.deep[int](3))", "3"),
        ("ctor", CTOR, "print(pkg.deep(4).a)", "4"),
        (
            "spawn",
            OWN,
            "parallel {\n    spawn pkg.deep()\n}\nprint(1)",
            "1",
        ),
        (
            "defer",
            OWN,
            "fn f() {\n    defer pkg.deep()\n    print(1)\n}\nf()",
            "1",
        ),
    ] {
        for (order, imports, expect) in [
            ("no_submodule", "import pkg\n", Expect::Prints(out.into())),
            (
                "aliased",
                "import pkg\nimport pkg.deep as d\n",
                Expect::Prints(out.into()),
            ),
            (
                "after",
                "import pkg\nimport pkg.deep\n",
                Expect::Rejects("module pkg.deep is not callable"),
            ),
            (
                "before",
                "import pkg.deep\nimport pkg\n",
                Expect::Rejects("module pkg.deep is not callable"),
            ),
        ] {
            cells.push(files(
                &format!("submodule_hides_member/{tag}/{order}"),
                &[
                    ("main.chz", &format!("{imports}{call}\n")),
                    ("pkg.chz", pkg),
                    ("pkg/deep.chz", "K := 5\n"),
                    ("lib2.chz", OWN),
                ],
                expect,
            ));
        }
    }
    // The way out that the help names.
    cells.push(files(
        "submodule_hides_member/import_by_name",
        &[
            (
                "main.chz",
                "import pkg.deep\nimport deep as f from pkg\nprint(f(), pkg.deep.K)\n",
            ),
            ("pkg.chz", OWN),
            ("pkg/deep.chz", "K := 5\n"),
        ],
        Expect::Prints("1 5".into()),
    ));
    cells
}

/// TICKET-300 (SA-2): `Self` is a keyword. No declaration or binder takes the name; inside a
/// method it reads as the enclosing type, in a type and in a value position.
fn self_keyword_cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    for &b in Binder::ALL {
        for p in positions(&KINDS[0]) {
            let Some(body) = bind(b, "Self", &p) else {
                continue;
            };
            cells.push(files(
                &format!("self_kw/{}/{}", b.tag(), p.tag),
                &[("main.chz", &format!("{S_DECL}{body}")), ("lib.chz", LIB)],
                Expect::Rejects("reserved keyword 'Self'"),
            ));
        }
    }
    let decls = [
        ("struct", "struct Self {\n    x: int\n}\nprint(1)\n"),
        ("enum", "enum Self {\n    A\n}\nprint(1)\n"),
        ("fn", "fn Self() -> int {\n    return 1\n}\nprint(1)\n"),
        (
            "protocol",
            "protocol Self {\n    fn m(self) -> int\n}\nprint(1)\n",
        ),
        ("import_as", "import lib as Self\nprint(1)\n"),
        ("field", "struct P {\n    Self: int\n}\nprint(1)\n"),
        ("variant", "enum E {\n    Self\n}\nprint(1)\n"),
        ("typed_let", "Self: int = 1\nprint(1)\n"),
        (
            "typed_let_in_fn",
            "fn main() {\n    Self: int = 1\n    print(1)\n}\nmain()\n",
        ),
    ];
    for (tag, src) in decls {
        cells.push(files(
            &format!("self_kw/decl_{tag}"),
            &[("main.chz", src), ("lib.chz", LIB)],
            Expect::Rejects("reserved keyword 'Self'"),
        ));
    }
    let values = [
        (
            "value_struct",
            "struct P {\n    x: int\n    fn mk() -> Self {\n        return Self(x=1)\n    }\n    fn two() -> int {\n        return Self.mk().x + 1\n    }\n}\nprint(P.two())\n",
            "2",
        ),
        (
            "value_enum",
            "import Eq from std.cmp\nenum E(Eq) {\n    A\n    B\n    fn other(self) -> E {\n        return Self.B\n    }\n}\nprint(E.A.other() == E.B)\n",
            "true",
        ),
        (
            "value_ignores_a_local",
            "struct P {\n    x: int\n    fn mk() -> Self {\n        P := 3\n        return Self(x=P)\n    }\n}\nprint(P.mk().x)\n",
            "3",
        ),
    ];
    for (tag, src, out) in values {
        cells.push(files(
            &format!("self_kw/{tag}"),
            &[("main.chz", src)],
            Expect::Prints(out.into()),
        ));
    }
    cells
}

fn run_cell(root: &Path, idx: usize, c: &Cell) -> Result<(), String> {
    let dir: PathBuf = root.join(format!("c{idx}"));
    for (rel, src) in &c.files {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, src).unwrap();
    }
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("run")
        .arg("main.chz")
        .current_dir(&dir)
        .output()
        .expect("spawn chezzi");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let ok = match &c.expect {
        Expect::Prints(want) => out.status.success() && stdout.trim_end() == want,
        Expect::Rejects(frag) => !out.status.success() && stderr.contains(frag),
    };
    if ok {
        return Ok(());
    }
    let want = match &c.expect {
        Expect::Prints(w) => format!("prints {w:?}"),
        Expect::Rejects(f) => format!("rejects {f:?}"),
    };
    let first_err = stderr.lines().next().unwrap_or("");
    Err(format!(
        "{}: want {want}; got stdout {:?} stderr {first_err:?}",
        c.name,
        stdout.trim_end()
    ))
}

/// Cells red on the pre-TICKET-187 binary. They must stay red here; when one turns green, remove
/// it from the list.
const PINNED_RED: &[&str] = &[];

fn assert_row(row: &str) {
    let root = std::env::temp_dir().join(format!("chezzi-name-grid-{row}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let cells = cells_of(row);
    let mut fails = Vec::new();
    for (i, c) in cells.iter().enumerate() {
        let pinned = PINNED_RED.contains(&c.name.as_str());
        match (run_cell(&root, i, c), pinned) {
            (Err(e), false) => fails.push(e),
            (Ok(()), true) => fails.push(format!("{}: green; remove it from PINNED_RED", c.name)),
            _ => {}
        }
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(
        fails.is_empty(),
        "{} of {} name-resolution cells failed:\n{}",
        fails.len(),
        cells.len(),
        fails.join("\n")
    );
}
