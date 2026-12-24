//! A free name in an `@quote:` means the top-level name of the module that holds the quote: one
//! program per (kind of name, where the caller is, what the caller itself binds under that name).

#[path = "support/grid_cell.rs"]
mod grid_cell;

use grid_cell::{Cell, Expect, run_grid};

struct Kind {
    label: &'static str,
    /// The name the caller binds too.
    name: &'static str,
    /// The top level of the macro's module.
    decls: &'static str,
    /// The quote's text, whose value prints as 1.
    quote: &'static str,
}

const DEEP: &str = "fn one() -> int {\n    return 1\n}\n";

const KINDS: &[Kind] = &[
    Kind {
        label: "fn",
        name: "helper",
        decls: "fn helper() -> int {\n    return 1\n}\n",
        quote: "helper()",
    },
    Kind {
        label: "fn_as_value",
        name: "helper",
        decls: "fn helper() -> int {\n    return 1\n}\nfn call(f: fn() -> int) -> int {\n    return f()\n}\n",
        quote: "call(helper)",
    },
    Kind {
        label: "fn_with_a_default",
        name: "helper",
        decls: "K := 1\nfn helper(n: int = K, by: int = 1) -> int {\n    return n * by\n}\n",
        quote: "helper(by=1)",
    },
    Kind {
        label: "private_fn",
        name: "_helper",
        decls: "fn _helper() -> int {\n    return 1\n}\n",
        quote: "_helper()",
    },
    Kind {
        label: "generic_fn",
        name: "pick",
        decls: "fn pick[T](x: T) -> T {\n    return x\n}\n",
        quote: "pick(1) * pick[int](1)",
    },
    Kind {
        label: "binding",
        name: "K",
        decls: "K := 1\n",
        quote: "K",
    },
    Kind {
        label: "destructured_binding",
        name: "B",
        decls: "A, B := (0, 1)\n",
        quote: "\"{B}\".len()",
    },
    Kind {
        label: "private_binding",
        name: "_k",
        decls: "_k := 1\n",
        quote: "_k",
    },
    Kind {
        label: "private_binding_called",
        name: "_f",
        decls: "_f := fn() -> int: 1\n",
        quote: "_f()",
    },
    Kind {
        label: "reassigned_binding",
        name: "V",
        decls: "V := 0\nfn bump() -> int {\n    V = 1\n    return 0\n}\n",
        quote: "bump() + V",
    },
    Kind {
        label: "const_binding",
        name: "C",
        decls: "C: const int = 1\n",
        quote: "[x * C for x in [1]][0]",
    },
    Kind {
        label: "struct_constructor",
        name: "Point",
        decls: "struct Point {\n    x: int\n    y: int = 2\n}\n",
        quote: "Point(x=1).x",
    },
    Kind {
        label: "private_struct",
        name: "_Point",
        decls: "struct _Point {\n    x: int\n    fn get(self) -> int {\n        return self.x\n    }\n}\n",
        quote: "_Point(1).get()",
    },
    Kind {
        label: "static_method",
        name: "Point",
        decls: "struct Point {\n    x: int\n    fn new() -> Point {\n        return Point(1)\n    }\n}\n",
        quote: "Point.new().x",
    },
    Kind {
        label: "enum_variant",
        name: "Color",
        decls: "enum Color {\n    Red\n    Green\n    fn n(self) -> int {\n        match self {\n            Color.Red { return 0 }\n            Color.Green { return 1 }\n        }\n    }\n}\n",
        quote: "Color.Green.n()",
    },
    Kind {
        label: "imported_variant",
        name: "Green",
        decls: "import Green from Color\nenum Color {\n    Red\n    Green\n    fn n(self) -> int {\n        match self {\n            Color.Red { return 0 }\n            Color.Green { return 1 }\n        }\n    }\n}\n",
        quote: "Green.n()",
    },
    Kind {
        label: "variant_in_a_pattern",
        name: "Color",
        decls: "enum Color {\n    Red\n    Green(int)\n}\nfn paint() -> Color {\n    return Color.Green(1)\n}\n",
        quote: "(fn() -> int: match paint() {\n            Color.Red: 0\n            Color.Green(n): n\n        })()",
    },
    Kind {
        label: "imported_variant_in_a_pattern",
        name: "Red",
        decls: "import Red from Color\nenum Color {\n    Red\n    Green(int)\n}\nfn paint() -> Color {\n    return Color.Red\n}\n",
        quote: "(fn() -> int: match paint() {\n            Red: 1\n            _: 0\n        })()",
    },
    Kind {
        label: "protocol_as_a_type",
        name: "Named",
        decls: "protocol Named {\n    fn n(self) -> int\n}\nstruct Tag(Named) {\n    fn n(self) -> int {\n        return 1\n    }\n}\n",
        quote: "(fn(x: Named) -> int: x.n())(Tag())",
    },
    Kind {
        label: "type_alias",
        name: "Id",
        decls: "type Id = int\n",
        quote: "(fn(x: Id) -> Id: x)(1)",
    },
    Kind {
        label: "type_in_a_let",
        name: "Point",
        decls: "struct Point {\n    x: int\n}\n",
        quote: "(fn() -> int {\n            ps: List[Point] = []\n            p: Point? = ?Point(1)\n            return ps.len() + p.unwrap().x\n        })()",
    },
    Kind {
        label: "type_argument",
        name: "Point",
        decls: "struct Point {\n    x: int\n}\nfn none[T]() -> List[T] {\n    return []\n}\n",
        quote: "none[Point]().len() + 1",
    },
    Kind {
        label: "extern_fn",
        name: "abs",
        decls: "extern \"libc\" {\n    fn abs(n: int) -> int\n}\n",
        quote: "abs(-1)",
    },
    Kind {
        label: "imported_name",
        name: "one",
        decls: "import one from deep\n",
        quote: "one()",
    },
    Kind {
        label: "renamed_import",
        name: "uno",
        decls: "import one as uno from deep\n",
        quote: "uno()",
    },
    Kind {
        label: "imported_module",
        name: "deep",
        decls: "import deep\n",
        quote: "deep.one()",
    },
    Kind {
        label: "dotted_module",
        name: "std",
        decls: "import std.math\nimport std.json\n",
        quote: "(fn(x: std.json.Json) -> int: 1)(std.json.Json.Num(std.math.sqrt(4.0)))",
    },
    Kind {
        label: "std_fn_no_source_names",
        name: "stringify",
        decls: "import stringify, Json from std.json\n",
        quote: "stringify(Json.Num(1.0)).len() - 2",
    },
    Kind {
        label: "local_of_another_quote",
        name: "helper",
        decls: "fn helper() -> int {\n    return 1\n}\n",
        quote: "(fn(n: int) -> int: n * helper())(1)",
    },
];

/// What the caller binds: a label, its top level (`N` is the name) and its call of the macro.
const CALLERS: &[(&str, &str, &str)] = &[
    ("nothing", "", "print(@m())\n"),
    ("a_global", "N := 99\n", "print(@m())\nassert N == 99\n"),
    (
        "a_parameter",
        "",
        "fn f(N: int) -> int {\n    return @m() + N - N\n}\nprint(f(99))\nprint(f(N=98))\n",
    ),
    (
        "a_local",
        "",
        "fn f() -> int {\n    N := 99\n    g := fn() -> int: @m() + N\n    return g() - N\n}\nprint(f())\n",
    ),
    (
        "a_loop_variable",
        "",
        "for N in [99] {\n    print(@m() + N - 99)\n}\n",
    ),
];

#[test]
fn a_quoted_name_is_the_quotes_modules_own() {
    let mut cells = Vec::new();
    for k in KINDS {
        let quote = format!(
            "import std.meta\n@macro\nfn m() -> std.meta.Expr {{\n    return @quote {{\n        {}\n    }}\n}}\n",
            k.quote
        );
        for (caller, globals, call) in CALLERS {
            let globals = globals.replace('N', k.name);
            let call = call.replace('N', k.name);
            // `deep.chz` is a dependency of the macro's module only.
            let files = vec![("deep.chz".to_string(), DEEP.to_string())];
            let prints = if *caller == "a_parameter" {
                "1\n1"
            } else {
                "1"
            };
            let mut cell = |place: &str, mut own: Vec<(String, String)>| {
                own.splice(0..0, files.iter().cloned());
                cells.push(Cell {
                    name: format!("{}/{place}/{caller}", k.label),
                    files: own,
                    expect: Expect::Prints(prints.to_string()),
                });
            };
            let lib = format!("{}{quote}", k.decls);
            let main = format!("import m from lib\n{globals}{call}");
            cell(
                "another_file",
                vec![("lib.chz".into(), lib), ("main.chz".into(), main)],
            );
            // One module binds a name once.
            if *caller != "a_global" {
                cell(
                    "same_file",
                    vec![("main.chz".into(), format!("{}{quote}{call}", k.decls))],
                );
            }
        }
    }
    run_grid("quoted_names", &cells, &[]);
}

/// A macro module: `import std.meta`, `decls`, and `fn m(e)` with `body`.
fn lib(decls: &str, body: &str) -> (String, String) {
    let text = format!(
        "import std.meta\n{decls}@macro\nfn m(e: std.meta.Expr) -> std.meta.Expr {{\n    return {body}\n}}\n"
    );
    ("lib.chz".to_string(), text)
}

fn main_of(text: &str) -> (String, String) {
    ("main.chz".to_string(), text.to_string())
}

#[test]
fn a_name_the_quote_did_not_write_or_its_module_does_not_bind_is_the_callers() {
    let helper = "fn helper() -> int {\n    return 1\n}\n\
                  fn quoted() -> std.meta.Expr {\n    return @quote: helper\n}\n";
    let mine = "import m from lib\nfn helper() -> int {\n    return 2\n}\nK := 3\n";
    let call =
        |f: &str, e: &str| format!("std.meta.Expr(e.span, std.meta.ExprKind.Call({f}, {e}))");
    let cases: &[(&str, String, &str, &str)] = &[
        ("unbound", "@quote: K + $(e)".into(), "print(@m(0))\n", "3"),
        (
            "unbound_and_a_parameter",
            "@quote: K + $(e)".into(),
            "fn f(K: int) -> int {\n    return @m(0)\n}\nprint(f(4))\n",
            "4",
        ),
        (
            "unbound_type",
            "@quote: (fn(x: Mine) -> int: x.n)($(e))".into(),
            "struct Mine {\n    n: int\n}\nprint(@m(Mine(7)))\n",
            "7",
        ),
        (
            "ident",
            call("std.meta.ident(\"helper\")", "[]"),
            "print(@m(0))\n",
            "2",
        ),
        (
            "a_string_hole",
            "@quote: $(\"helper\")()".into(),
            "print(@m(0))\n",
            "2",
        ),
        (
            "an_argument",
            "@quote: $(e) * 10 + helper()".into(),
            "print(@m(helper()))\n",
            "21",
        ),
        (
            "an_argument_that_stays_code",
            "@quote: [helper(), $(e)]".into(),
            "print(@m((fn() -> int: helper())()))\n",
            "[1, 2]",
        ),
        (
            "with_span_keeps_the_home",
            "std.meta.with_span(quoted(), e.span)".into(),
            "print(@m(0)())\n",
            "1",
        ),
    ];
    let mut cells = Vec::new();
    for (name, body, call, prints) in cases {
        cells.push(Cell {
            name: (*name).to_string(),
            files: vec![lib(helper, body), main_of(&format!("{mine}{call}"))],
            expect: Expect::Prints((*prints).to_string()),
        });
    }
    run_grid("quoted_names_callers", &cells, &[]);
}

#[test]
fn a_hidden_import_changes_nothing_else() {
    let cell = |name: &str, files: Vec<(String, String)>, prints: &str| Cell {
        name: name.to_string(),
        files,
        expect: Expect::Prints(prints.to_string()),
    };
    let file = |name: &str, text: &str| (name.to_string(), text.to_string());
    let info = "import std.meta
import Item from std.meta
struct Info {
    n: int
}
protocol Sized {
    fn size(self) -> int
}
struct Box[T] {
    v: T
}
K := 5
type _Num = int
fn _ten(n: int) -> _Num {
    return n * 10
}
fn total(xs: List[int]) -> int {
    return xs[0] + xs[1]
}
@macro
fn derive_info(sig: std.meta.Member, item: Item) -> List[std.meta.Member] {
    return @quote {
        fn info(self, extra: Info = Info(K)) -> Info {
            i: Info = Info(_ten(extra.n))
            return i
        }
        fn both[U: Sized](self, x: U, b: Box[U]) -> _Num {
            return x.size() + b.v.size() + total([K, K])
        }
        fn total(self, K: int) -> int {
            return total([K, 1])
        }
        fn gen(self) -> List[T] {
            return [self.id]
        }
    }
}
";
    let shape = "import Shaped from proto
struct P(Shaped) {
    x: int
}
enum E(Shaped) {
    A
    B(int)
}
print(P.shape().to_source(), E.shape().to_source())
";
    let cells = [
        // `types` lists a protocol of `proto`, whose macro is in `mac`: `types` gets an import of
        // `mac`, a dependency of its dependency.
        cell(
            "member_signature",
            vec![
                file("mac.chz", info),
                file(
                    "proto.chz",
                    "import derive_info, Info from mac
protocol HasInfo[T] {
    @generated_by(derive_info)
    fn info(self, extra: Info) -> Info
    fn gen(self) -> List[T]
}
",
                ),
                file(
                    "types.chz",
                    "import HasInfo from proto
struct Info {
    mine: str
}
struct User(HasInfo[int]) {
    id: int
}
fn K() -> int {
    return 3
}
",
                ),
                main_of(
                    "import User from types
import Sized, Box from mac
struct S(Sized) {
    fn size(self) -> int {
        return 1
    }
}
u := User(1)
print(u.info().n, u.both(S(), Box(S())), u.total(7), u.gen())
",
                ),
            ],
            "50 12 8 [1]",
        ),
        // The derive of `std.codec` writes `Shape`, `ShapeField` and `ShapeVariant`.
        cell(
            "std_macro",
            vec![
                file(
                    "proto.chz",
                    "import Shape, derive_shape from std.codec
protocol Shaped {
    @generated_by(derive_shape)
    fn shape() -> Shape
}
",
                ),
                main_of(&shape.replace(
                    "import Shaped from proto",
                    "import Shaped from proto\nimport Shape from std.codec",
                )),
            ],
            "P(x: int) enum E(A, B(int))",
        ),
        // Each module prints once, in the order of the written imports.
        cell(
            "initialization_order",
            vec![
                file("a.chz", "print(\"a\")\nX := 1\n"),
                file("b.chz", "import a\nprint(\"b\")\n"),
                (
                    "lib.chz".to_string(),
                    format!(
                        "import b\nimport X from a\n{}",
                        lib("print(\"lib\")\n", "@quote: X + $(e)").1
                    ),
                ),
                file("c.chz", "print(\"c\")\n"),
                main_of("import c\nimport m from lib\nprint(@m(1))\n"),
            ],
            "c\na\nb\nlib\n2",
        ),
        // Two hidden imports of one module, and one of a module that main imports itself.
        cell(
            "several_uses",
            vec![
                lib(
                    "V := 1\nfn f() -> int {\n    return V\n}\nfn set(n: int) {\n    V = n\n}\n",
                    "@quote: f() * 100 + V * 10 + $(e)",
                ),
                main_of("import m, set from lib\nprint(@m(0), @m(1))\nset(2)\nprint(@m(2))\n"),
            ],
            "110 111\n222",
        ),
        // The parameter that the first call hides is an argument of the second, and its label stays.
        cell(
            "a_hidden_parameter_in_a_later_macro",
            vec![main_of(
                "import std.meta
fn n() -> int {
    return 1
}
@macro
fn one() -> std.meta.Expr {
    return @quote: n()
}
@macro
fn plus(e: std.meta.Expr) -> std.meta.Expr {
    return @quote: $(e) + n()
}
struct S {
    k: int
    fn n(self, n: int) -> int {
        return @one() * 100 + @plus((fn() -> int: n)()) + n
    }
}
fn f(n: int = 5) -> int {
    n += 1
    return @one() * 100 + @plus((fn() -> int: n)())
}
print(S(1).n(n=3), f(), f(n=7))
",
            )],
            "107 107 109",
        ),
        // A std fn that no source of the caller names, through a from-import the lib renames.
        cell(
            "std_fn_body",
            vec![
                file(
                    "mid.chz",
                    "import std.json\nfn x() -> json.Json {\n    return json.Json.Num(1.0)\n}\n",
                ),
                lib(
                    "import stringify as text from std.json\nimport x from mid\n",
                    "@quote: text(x())",
                ),
                main_of("import std.json\nimport m from lib\nprint(@m(0))\n"),
            ],
            "1.0",
        ),
    ];
    run_grid("quoted_names_effects", &cells, &[]);
}

#[test]
fn a_message_shows_a_quoted_name_as_written() {
    let decls = "import std.fs
struct Point {
    x: int
    _h: int = 0
}
V := 1
fn helper(n: int) -> int {
    if n == 0 {
        panic(\"boom\")
    }
    return n
}
";
    let cases = [
        (
            "helper(\"s\")",
            "argument 1 of 'helper': expected int, found str",
        ),
        ("helper()", "'helper' expects 1 argument(s), got 0"),
        ("helper(0)", "at helper (called at"),
        ("helper(k=1)", "unknown named argument 'k'"),
        ("Point(\"s\")", "argument 1 of 'Point': expected int"),
        ("Point(1).y", "type Point has no field 'y'"),
        // Only a top-level `_` name of the module is open to its quotes.
        ("Point(1)._h", "'_h' is private to module 'lib'"),
        ("V()", "member 'V' is not callable"),
        ("V.nope", "type int has no field 'nope'"),
        (
            "(fn() -> int {\n        V = 2\n        return 0\n    })()",
            "cannot assign to field 'V' of module lib",
        ),
        ("fs.nope()", "module 'fs' has no member 'nope'"),
        ("(fn(x: V) -> int: 1)(2)", "unknown type 'V'"),
        ("nope(1)", "unknown name 'nope'"),
    ];
    let root = std::env::temp_dir().join(format!("chezzi-quoted-messages-{}", std::process::id()));
    for (i, (quote, want)) in cases.into_iter().enumerate() {
        let files = [
            lib(decls, &format!("@quote: {quote}")),
            main_of("import m from lib\nprint(@m(0))\n"),
        ];
        let got = grid_cell::run_program(&root.join(i.to_string()), &files);
        assert!(
            !got.ok && got.stderr.contains(want),
            "{quote}: {}",
            got.stderr
        );
        // `$(` is source text that the message quotes.
        assert!(!got.stderr.contains("$m"), "{quote}: {}", got.stderr);
    }
    // A parameter that a quoted name of its own file displaced.
    let main = "import std.meta\nfn n() -> int {\n    return 1\n}\n\
                @macro\nfn one() -> std.meta.Expr {\n    return @quote: n()\n}\n\
                fn f(n: int) -> int {\n    return @one() + n.nope + n()\n}\n\
                f(k=2)\nf()\n";
    let got = grid_cell::run_program(&root.join("own"), &[main_of(main)]);
    for want in [
        "its parameters are: n",
        "'f' expects 1 argument(s)",
        "no field 'nope'",
    ] {
        assert!(got.stderr.contains(want), "{}", got.stderr);
    }
    assert!(!got.stderr.contains("$q"), "{}", got.stderr);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_user_cannot_spell_the_way_to_a_private_name() {
    let lib = lib(
        "fn _hid() -> int {\n    return 1\n}\n",
        "@quote: _hid() + $(e)",
    );
    let cells = [
        ("from", "import _hid from lib\nprint(_hid())\n"),
        ("module", "import lib\nprint(lib._hid())\n"),
        (
            "argument",
            "import m from lib\nimport lib\nprint(@m(lib._hid()))\n",
        ),
    ]
    .map(|(name, main)| Cell {
        name: name.to_string(),
        files: vec![lib.clone(), main_of(main)],
        expect: Expect::Rejects("'_hid' is private to module 'lib'"),
    });
    run_grid("quoted_names_private", &cells, &[]);
}

/// A bare constant in an arm is an error in plain code, and never a binder in a quote.
#[test]
fn a_quoted_arm_may_not_name_a_constant() {
    let quote = "@quote: (fn() -> int {\n        match $(e) {\n            LIM { return 100 }\n            \
                 _ { return 2 }\n        }\n    })()";
    let (_, lib_text) = lib("LIM: const int = 3\n", quote);
    let cell = |name: &str, files: Vec<(String, String)>, expect: Expect| Cell {
        name: name.to_string(),
        files,
        expect,
    };
    let is_const = Expect::Rejects("`LIM` is a constant");
    let other = lib("import LIM from deep\n", quote);
    let deep = ("deep.chz".to_string(), "LIM: const int = 3\n".to_string());
    // Not a constant: the name binds the value, as in plain code.
    let binder = lib("LIM := 3\n", &quote.replace("return 100", "return LIM"));
    let main = main_of("import m from lib\nprint(@m(5))\n");
    // A parameter or a local of the same name shadows the constant, so the arm binds.
    let shadow = |decls: &str, f: &str| {
        let quote = format!(
            "@quote: ({f}        match $(e) {{\n            LIM {{ return LIM }}\n        }}\n    }})({})",
            if f.contains("int)") { "9" } else { "" }
        );
        vec![deep.clone(), lib(decls, &quote), main.clone()]
    };
    let param = "fn(LIM: int) -> int {\n";
    let local = "fn() -> int {\n        LIM := 4\n        print(LIM)\n";
    let (declares, imports) = ("LIM: const int = 3\n", "import LIM from deep\n");
    // In the caller's own code, where the macro quotes the constant too.
    let inc = "import std.meta\nimport LIM from deep\n@macro\nfn inc(e: std.meta.Expr) -> std.meta.Expr {\n    \
               return @quote: $(e) + LIM\n}\n";
    let own = |f: &str, arm: &str| {
        let f = format!(
            "{f}    match 5 {{\n        LIM {{ return @inc({arm}) }}\n    }}\n}}\nprint(w(9))\n"
        );
        vec![deep.clone(), main_of(&format!("{inc}{f}"))]
    };
    let cells = [
        cell(
            "own_arm",
            own("fn w(n: int) -> int {\n", "n"),
            is_const.clone(),
        ),
        cell(
            "own_arm_and_a_parameter",
            own("fn w(LIM: int) -> int {\n", "LIM"),
            Expect::Prints("8".into()),
        ),
        cell(
            "a_parameter",
            shadow(declares, param),
            Expect::Prints("5".into()),
        ),
        cell(
            "a_parameter_imported",
            shadow(imports, param),
            Expect::Prints("5".into()),
        ),
        cell(
            "a_local",
            shadow(declares, local),
            Expect::Prints("4\n5".into()),
        ),
        cell(
            "a_local_imported",
            shadow(imports, local),
            Expect::Prints("4\n5".into()),
        ),
        cell(
            "another_file",
            vec![("lib.chz".to_string(), lib_text.clone()), main.clone()],
            is_const.clone(),
        ),
        cell(
            "same_file",
            vec![main_of(&format!("{lib_text}print(@m(5))\n"))],
            is_const.clone(),
        ),
        cell(
            "imported",
            vec![deep.clone(), other, main.clone()],
            is_const,
        ),
        cell("a_binding", vec![binder, main], Expect::Prints("5".into())),
    ];
    run_grid("quoted_names_const_arm", &cells, &[]);
}

#[test]
fn a_type_parameter_of_a_quoted_member_is_its_own() {
    let lib = "import std.meta
struct T {
    v: int
}
@macro
fn derive(sig: std.meta.Member, item: std.meta.Item) -> List[std.meta.Member] {
    return @quote {
        fn get(self) -> int {
            return self.id(3) + self.own().v + self.first(1) + self.same(self.own()).v
        }
        fn id[T](self, x: T) -> T {
            y: T = x
            return y
        }
        fn first[T](self, x: T, xs: List[T] = List[T]()) -> int {
            return xs.len()
        }
        fn same(self, T: T) -> T {
            r: T = T
            return r
        }
        fn own(self) -> T {
            t: T = T(4)
            return t
        }
    }
}
protocol P {
    @generated_by(derive)
    fn get(self) -> int
}
";
    let user = "struct S(P) {\n    a: int\n}\nprint(S(1).get())\n";
    let another = vec![
        ("lib.chz".to_string(), lib.to_string()),
        main_of(&format!("import P from lib\n{user}")),
    ];
    let cells = [
        ("another_file", another),
        ("same_file", vec![main_of(&format!("{lib}{user}"))]),
    ]
    .map(|(name, files)| Cell {
        name: name.to_string(),
        files,
        expect: Expect::Prints("11".to_string()),
    });
    run_grid("quoted_names_type_param", &cells, &[]);
}

/// A macro can build a name with any text, the compiler's own spelling of a quoted name included.
#[test]
fn a_built_name_that_looks_quoted_is_unknown() {
    let bodies = [
        ("ident", "std.meta.ident(\"$m99$x\")"),
        ("ident_0", "std.meta.ident(\"$m0$x\")"),
        ("dotted", "std.meta.ident(\"$m99$a.b\")"),
        ("gensym", "std.meta.gensym(\"$m97\")"),
        (
            "home",
            "std.meta.Expr(e.span, std.meta.ExprKind.Ident(\"x\"), None, 99)",
        ),
    ];
    let cells = bodies.map(|(name, body)| Cell {
        name: name.to_string(),
        files: vec![lib("", body), main_of("import m from lib\nprint(@m(1))\n")],
        expect: Expect::Rejects("unknown name"),
    });
    run_grid("quoted_names_forged", &cells, &[]);
}

/// The program that runs a macro calls `print`: a top-level name of the caller may not catch it.
#[test]
fn a_constant_named_print_does_not_reach_the_macro_program() {
    let main = "import m from lib\nprint: const int = 3\nx := @m(1)\nassert x + print == 5\n";
    let cells = [Cell {
        name: "print".to_string(),
        files: vec![lib("", "@quote: $(e) + 1"), main_of(main)],
        expect: Expect::Prints(String::new()),
    }];
    run_grid("quoted_names_print", &cells, &[]);
}
