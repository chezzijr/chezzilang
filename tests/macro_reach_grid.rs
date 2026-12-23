//! A name that only a macro's output holds is compiled as a written one is: one program per
//! (kind of name, place the macro's output goes). Each program builds the name from two halves, so
//! no source text spells it.

#[path = "support/grid_cell.rs"]
mod grid_cell;

use grid_cell::{Cell, Expect, run_grid};

struct Name {
    label: &'static str,
    /// The whole name: the generated program must not hold it.
    name: &'static str,
    decls: &'static str,
    /// The macro's body, which returns an expression of type `str`.
    build: &'static str,
    prints: &'static str,
}

const NAMES: &[Name] = &[
    Name {
        label: "std_fn",
        name: "stringify",
        decls: "import std.json\n",
        build: "    m := @quote: json
    f := member(m, \"string\" + \"ify\")
    return @quote: $(f)(json.Json.Num(3.0))\n",
        prints: "3.0",
    },
    Name {
        label: "prelude_type",
        name: "Range",
        decls: "",
        build: "    f := std.meta.ident(\"Ra\" + \"nge\")
    return @quote: $(f)(?0, ?5).by(2).step.str()\n",
        prints: "2",
    },
    Name {
        label: "bodied_native_method",
        name: "unwrap",
        decls: "fn three() -> int?:\n    return ?3\n",
        build: "    o := @quote: three()
    f := member(o, \"un\" + \"wrap\")
    return @quote: $(f)().str()\n",
        prints: "3",
    },
    Name {
        label: "protocol_default",
        name: ".ne",
        decls: "import Eq from std.cmp\n\nfn one() -> int:\n    return 1\n",
        build: "    o := @quote: one()
    f := member(o, \"n\" + \"e\")
    return @quote: $(f)(2).str()\n",
        prints: "true",
    },
];

struct Place {
    label: &'static str,
    /// `{BUILD}` is the [`Name::build`] body.
    src: &'static str,
}

const PLACES: &[Place] = &[
    Place {
        label: "expression",
        src: "@macro\nfn mk() -> std.meta.Expr:\n{BUILD}\nprint(@mk())\n",
    },
    Place {
        label: "generated_member",
        src: "protocol Built:
    @generated_by(derive)
    fn built(self) -> str

struct Row(Built):
    n: int

@macro
fn derive(sig: std.meta.Member, item: Item) -> std.meta.Expr:
{BUILD}
print(Row(1).built())\n",
    },
    // `lit` runs `h` at compile time, so the program that runs `lit` needs the name too.
    Place {
        label: "run_by_a_later_macro",
        src: "@macro\nfn mk() -> std.meta.Expr:\n{BUILD}
fn h() -> str:
    return @mk()

@macro
fn lit() -> std.meta.Expr:
    s := h()
    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Str(s))

print(@lit())\n",
    },
];

const HEAD: &str = "import std.meta
import Item from std.meta

fn member(o: std.meta.Expr, name: str) -> std.meta.Expr:
    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Field(o, name))

";

#[test]
fn a_name_only_a_macro_builds_is_compiled() {
    let mut cells = Vec::new();
    for n in NAMES {
        for p in PLACES {
            let src = format!("{}{HEAD}{}", n.decls, p.src.replace("{BUILD}", n.build));
            assert!(!src.contains(n.name), "{} is spelled in:\n{src}", n.name);
            cells.push(Cell {
                name: format!("{}/{}", n.label, p.label),
                files: vec![("main.chz".to_string(), src)],
                expect: Expect::Prints(n.prints.to_string()),
            });
        }
    }
    run_grid("macro_reach", &cells, &[]);
}
