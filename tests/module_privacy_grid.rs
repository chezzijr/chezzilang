//! A `_` name is module-private in EVERY module, user modules included. One program per cell,
//! run through the built `chezzi` binary: the declaration lives in `lib.chz` and the use cell is
//! `main.chz`. Cells cover fn / type / alias / protocol / method / field x qualified / from-import,
//! plus the same-module side (the declaring module keeps access, and a public fn/ method may use one).

#[path = "support/grid_cell.rs"]
mod grid_cell;

use grid_cell::{Cell, Expect, run_grid};

const LIB: &str = "\
fn _helper() -> int {
    return 1
}
fn use_helper() -> int {
    return _helper()
}
struct _Impl {
    n: int
}
type _Len = int
protocol _Shape {
    fn area(self) -> int
}
struct P {
    _x: int
    fn _m(self) -> int {
        return self._x
    }
    fn x2(self) -> int {
        return self._x * 2
    }
}
";

fn main_src(body: &str) -> String {
    body.to_string()
}

/// One `main.chz` importing `lib` and the program that tries the private name.
fn cells() -> Vec<Cell> {
    let mut cells = Vec::new();
    let mut cell = |name: &str, src: String, expect: Expect| {
        cells.push(Cell {
            name: name.to_string(),
            files: vec![
                ("lib.chz".to_string(), LIB.to_string()),
                ("main.chz".to_string(), src),
            ],
            expect,
        })
    };

    // ---- the declaring module keeps access (public fns/methods reach the private name) ----
    cell(
        "inside: public fn calls private fn",
        main_src("import lib\nprint(lib.use_helper())\n"),
        Expect::Prints("1".to_string()),
    );
    cell(
        "inside: public method reads private field",
        main_src("import lib\nprint(lib.P(3).x2())\n"),
        Expect::Prints("6".to_string()),
    );

    // ---- fn: qualified call, value read, from-import ----
    cell(
        "fn: qualified call",
        main_src("import lib\nprint(lib._helper())\n"),
        Expect::Rejects("'_helper' is private to module 'lib'"),
    );
    cell(
        "fn: qualified value read",
        main_src("import lib\nprint(lib._helper)\n"),
        Expect::Rejects("'_helper' is private to module 'lib'"),
    );
    cell(
        "fn: from-import",
        main_src("import _helper from lib\nprint(_helper())\n"),
        Expect::Rejects("'_helper' is private to module 'lib'"),
    );

    // ---- type: qualified annotation/ctor, from-import ----
    cell(
        "type: qualified annotation",
        main_src("import lib\nx: lib._Impl = lib._Impl(1)\nprint(x.n)\n"),
        Expect::Rejects("'_Impl' is private to module 'lib'"),
    );
    cell(
        "type: from-import",
        main_src("import _Impl from lib\nx := _Impl(1)\nprint(x.n)\n"),
        Expect::Rejects("'_Impl' is private to module 'lib'"),
    );

    // ---- alias: qualified annotation, from-import ----
    cell(
        "alias: qualified annotation",
        main_src("import lib\nx: lib._Len = 1\nprint(x)\n"),
        Expect::Rejects("'_Len' is private to module 'lib'"),
    );
    cell(
        "alias: from-import",
        main_src("import _Len from lib\nx: _Len = 1\nprint(x)\n"),
        Expect::Rejects("'_Len' is private to module 'lib'"),
    );

    // ---- protocol: from-import, qualified bound ----
    cell(
        "protocol: from-import",
        main_src(
            "import _Shape from lib\nstruct Sq(_Shape) {\n    n: int\n    fn area(self) -> int {\n        return self.n\n    }\n}\nfn f[T: _Shape](x: T) -> int {\n    return x.area()\n}\nprint(f(Sq(2)))\n",
        ),
        Expect::Rejects("'_Shape' is private to module 'lib'"),
    );
    cell(
        "protocol: qualified bound",
        main_src(
            "import lib\nstruct Sq(lib._Shape) {\n    n: int\n    fn area(self) -> int {\n        return self.n\n    }\n}\nfn f[T: lib._Shape](x: T) -> int {\n    return x.area()\n}\nprint(f(Sq(2)))\n",
        ),
        Expect::Rejects("'_Shape' is private to module 'lib'"),
    );

    // ---- field: read, write, method-call receiver ----
    cell(
        "field: read",
        main_src("import lib\np := lib.P(3)\nprint(p._x)\n"),
        Expect::Rejects("'_x' is private to module 'lib'"),
    );
    cell(
        "field: write",
        main_src("import lib\np := lib.P(3)\np._x = 4\n"),
        Expect::Rejects("'_x' is private to module 'lib'"),
    );
    cell(
        "field: read through the type's own method",
        main_src("import lib\nprint(lib.P(3)._m())\n"),
        Expect::Rejects("'_m' is private to module 'lib'"),
    );

    // ---- method: call, value read ----
    cell(
        "method: call",
        main_src("import lib\np := lib.P(3)\nprint(p._m())\n"),
        Expect::Rejects("'_m' is private to module 'lib'"),
    );
    cell(
        "method: value read",
        main_src("import lib\np := lib.P(3)\nf := p._m\nprint(f())\n"),
        Expect::Rejects("'_m' is private to module 'lib'"),
    );

    // ---- same module: every kind works with no import ----
    cell(
        "same module: all kinds",
        main_src(
            "fn _helper() -> int {\n    return 1\n}\nstruct _Impl {\n    n: int\n}\ntype _Len = int\nprotocol _Shape {\n    fn area(self) -> int\n}\nstruct P {\n    _x: int\n    fn _m(self) -> int {\n        return self._x\n    }\n}\nfn _area_of[T: _Shape](x: T) -> int {\n    return x.area()\n}\nstruct Sq(_Shape) {\n    n: int\n    fn area(self) -> int {\n        return self.n\n    }\n}\nv: _Len = 2\nprint(_helper())\nprint(_Impl(4).n)\nprint(v)\np := P(3)\nprint(p._x)\nprint(p._m())\nprint(_area_of(Sq(5)))\n",
        ),
        Expect::Prints("1\n4\n2\n3\n3\n5".to_string()),
    );

    cells
}

#[test]
fn module_private_names_are_closed_outside_their_module() {
    run_grid("module-privacy", &cells(), &[]);
}
