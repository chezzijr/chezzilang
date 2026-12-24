//! UFCS `Protocol.method(value, …)`, one generated program per cell, run through the built
//! `chezzi` binary. The first argument is the receiver; a bodied default is called directly and a
//! requirement dispatches on the receiver. Also pins a protocol-typed receiver's default against a
//! same-named method of another signature on the witness.

#[path = "support/grid_cell.rs"]
mod grid_cell;

use grid_cell::{Cell, Expect, run_grid};

const SHAPE: &str = "\
protocol Shape {
    fn area(self) -> float
    fn describe(self) -> str {
        return \"shape of area {self.area()}\"
    }
}
";

fn cell(name: &str, src: &str, expect: Expect) -> Cell {
    Cell {
        name: name.to_string(),
        files: vec![("main.chz".to_string(), src.to_string())],
        expect,
    }
}

fn cells() -> Vec<Cell> {
    vec![
        // A std requirement through its protocol name.
        cell(
            "Eq.eq: equal",
            "import Eq from std.cmp\nprint(Eq.eq(1, 1))\n",
            Expect::Prints("true".to_string()),
        ),
        cell(
            "Eq.eq: unequal",
            "import Eq from std.cmp\nprint(Eq.eq(1, 2))\n",
            Expect::Prints("false".to_string()),
        ),
        // A std default through its protocol name (Error.origin has a body).
        cell(
            "Error.origin: concrete receiver",
            "struct E(Error) {\n    fn error(self) -> str {\n        return \"e\"\n    }\n}\nprint(Error.origin(E()))\n",
            Expect::Prints("None".to_string()),
        ),
        cell(
            "Error.origin: protocol-typed receiver",
            "struct E(Error) {\n    fn error(self) -> str {\n        return \"e\"\n    }\n}\ne: Error = E()\nprint(Error.origin(e))\n",
            Expect::Prints("None".to_string()),
        ),
        // A user protocol's default, and a requirement beside it.
        cell(
            "user default",
            &format!(
                "{SHAPE}struct Sq(Shape) {{\n    s: float\n    fn area(self) -> float {{\n        return self.s * self.s\n    }}\n}}\nprint(Shape.describe(Sq(2.0)))\n"
            ),
            Expect::Prints("shape of area 4.0".to_string()),
        ),
        cell(
            "user requirement",
            &format!(
                "{SHAPE}struct Sq(Shape) {{\n    s: float\n    fn area(self) -> float {{\n        return self.s * self.s\n    }}\n}}\nprint(Shape.area(Sq(2.0)))\n"
            ),
            Expect::Prints("4.0".to_string()),
        ),
        // The default through UFCS, the same-named method through its receiver.
        cell(
            "same-named method: receiver wins, UFCS keeps the default",
            &format!(
                "{SHAPE}struct Sq(Shape) {{\n    s: float\n    fn area(self) -> float {{\n        return self.s * self.s\n    }}\n    fn describe(self) -> str {{\n        return \"own\"\n    }}\n}}\nsq := Sq(2.0)\nprint(sq.describe())\nprint(Shape.describe(sq))\n"
            ),
            Expect::Prints("own\nshape of area 4.0".to_string()),
        ),
        // A protocol-typed receiver reaches the DEFAULT, not the witness's same-named member.
        cell(
            "protocol-typed receiver: default, not the witness member",
            "struct D(Error) {\n    fn error(self) -> str {\n        return \"e\"\n    }\n    fn origin(self) -> str {\n        return \"own\"\n    }\n}\nd := D()\ne: Error = d\nprint(d.origin())\nprint(e.origin())\n",
            Expect::Prints("own\nNone".to_string()),
        ),
        // A static requirement has no receiver to run on.
        cell(
            "static requirement is rejected",
            "protocol Maker {\n    fn make() -> int\n}\nprint(Maker.make())\n",
            Expect::Rejects("is a STATIC requirement"),
        ),
        // Arity and type are checked against the default's signature.
        cell(
            "wrong arity",
            "import Eq from std.cmp\nprint(Eq.eq(1))\n",
            Expect::Rejects("expects 1 argument(s), got 0"),
        ),
        cell(
            "wrong argument type",
            "import Eq from std.cmp\nprint(Eq.eq(1, \"x\"))\n",
            Expect::Rejects("expected int"),
        ),
        // A missing receiver is a miss, not a silent zero-arg call.
        cell(
            "no receiver",
            "import Eq from std.cmp\nprint(Eq.eq())\n",
            Expect::Rejects("needs a receiver"),
        ),
    ]
}

#[test]
fn a_protocol_member_is_reached_through_its_protocol_name() {
    run_grid("protocol-member", &cells(), &[]);
}
