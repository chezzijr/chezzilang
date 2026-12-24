//! A struct's or enum's protocol list (`struct Sq(Shape):`) is checked at the declaration, as
//! Rust checks `impl P for T`: each entry names a protocol with as many type arguments as it takes,
//! the type writes every method of each listed protocol with the protocol's signature and satisfies
//! each of its parents (supertraits), and a bundle (`Arithmetic`) is listed by its parts. Each cell is one program run through `chezzi check`: it must fail with
//! the cell's text at the cell's line. An empty `()` is a parse error (the grammar corpus has it
//! too, `tests/corpus/reject/protocol_list_empty.chz`). The accepted forms run in
//! `tests/chz/spec/protocol_list_test.chz`.

use std::process::Command;

struct Cell {
    tag: &'static str,
    src: &'static str,
    /// `main.chz:<line>:<col>` of the error.
    at: &'static str,
    text: &'static str,
}

const CELLS: &[Cell] = &[
    Cell {
        tag: "wrong_sig",
        src: "import Stringable from std.string\n\
              struct P(Stringable) {\n    x: int\n    fn str(self, pad: int) -> str {\n        return \"p\"\n    }\n}\n",
        at: "main.chz:2:10",
        text: "'P' lists Stringable but does not satisfy it (method 'str' has the wrong signature): \
               Stringable needs `fn str(self) -> str`",
    },
    Cell {
        tag: "missing_method",
        src: "protocol Shape {\n    fn area(self) -> float\n}\nstruct Sq(Shape) {\n    s: float\n}\n",
        at: "main.chz:4:11",
        text: "'Sq' lists Shape but does not satisfy it (missing method 'area'): \
               Shape needs `fn area(self) -> float`",
    },
    Cell {
        tag: "missing_parent",
        src: "protocol Named {\n    fn name(self) -> str\n}\n\
              protocol Greeter(Named) {\n    fn greet(self) -> str\n}\n\
              struct G(Greeter) {\n    n: str\n    fn greet(self) -> str {\n        return \"hi\"\n    }\n}\n",
        at: "main.chz:7:10",
        text: "'G' lists Greeter, which needs Named: list (Named)",
    },
    Cell {
        tag: "lists_bundle",
        src: "import Arithmetic from std.ops\nstruct W(Arithmetic) {\n    n: int\n}\n",
        at: "main.chz:2:10",
        text: "'W' lists Arithmetic, but Arithmetic is a bundle; list its parts: (Add, Sub, Mul, Div)",
    },
    Cell {
        tag: "missing_overload",
        src: "import From from std.convert\n\
              struct R(From[int], From[bool]) {\n    n: int\n    fn from(x: int) -> R {\n        return R(x)\n    }\n}\n",
        at: "main.chz:2:21",
        text: "From needs `fn from(x: bool) -> Self`",
    },
    Cell {
        tag: "not_a_protocol",
        src: "struct Pt {\n    x: int\n}\nstruct S(Pt) {\n    x: int\n}\n",
        at: "main.chz:4:10",
        text: "'Pt' is a type, not a protocol: 'S' can list only protocols",
    },
    Cell {
        tag: "not_a_protocol_scalar",
        src: "enum E(int) {\n    A\n}\n",
        at: "main.chz:1:8",
        text: "'int' is a type, not a protocol: 'E' can list only protocols",
    },
    Cell {
        tag: "unknown",
        src: "struct S(Nope) {\n    x: int\n}\n",
        at: "main.chz:1:10",
        text: "unknown protocol 'Nope' in the protocol list of 'S'",
    },
    Cell {
        tag: "unimported_std",
        src: "struct S(Stringable) {\n    x: int\n}\n",
        at: "main.chz:1:10",
        text: "unknown name 'Stringable' in the protocol list of 'S'",
    },
    Cell {
        tag: "iterator_unimported",
        src: "struct C(Iterator[int]) {\n    n: int\n}\n",
        at: "main.chz:1:10",
        text: "unknown name 'Iterator' in the protocol list of 'C'; import it from std.iter",
    },
    Cell {
        tag: "duplicate",
        src: "protocol Shape {\n    fn area(self) -> float\n}\n\
              struct Sq(Shape, Shape) {\n    s: float\n    fn area(self) -> float {\n        return self.s\n    }\n}\n",
        at: "main.chz:4:18",
        text: "'Sq' lists Shape twice; remove the repeated entry",
    },
    Cell {
        tag: "duplicate_with_args",
        src: "import From from std.convert\n\
              struct R(From[int], From[int]) {\n    n: int\n    fn from(x: int) -> R {\n        return R(x)\n    }\n}\n",
        at: "main.chz:2:21",
        text: "'R' lists From[int] twice; remove the repeated entry",
    },
    Cell {
        tag: "arity_missing_args",
        src: "import From from std.convert\nstruct S(From) {\n    x: int\n}\n",
        at: "main.chz:2:10",
        text: "'S' lists From with no type arguments, but From takes 1 (`From[..]`)",
    },
    Cell {
        tag: "arity_extra_args",
        src: "protocol Shape {\n    fn area(self) -> float\n}\nstruct S(Shape[int]) {\n    x: int\n}\n",
        at: "main.chz:4:10",
        text: "'S' lists Shape with type arguments, but Shape takes none",
    },
    Cell {
        tag: "empty",
        src: "struct S() {\n    x: int\n}\n",
        at: "main.chz:1:10",
        text: "a protocol list needs at least one protocol",
    },
];

/// The accepted side of the supertrait and bundle rules (plan acceptance 9): a type that lists a
/// protocol and its parent runs, and a type that lists a bundle's parts meets the bundle.
const ACCEPTS: &[(&str, &str, &str)] = &[
    (
        "lists_parent_and_child",
        "protocol Named {\n    fn name(self) -> str\n}\n\
         protocol Greeter(Named) {\n    fn greet(self) -> str\n}\n\
         struct G(Named, Greeter) {\n    n: str\n    fn name(self) -> str {\n        return self.n\n    }\n\
         \x20   fn greet(self) -> str {\n        return \"hi \" + self.name()\n    }\n}\n\
         fn hello(g: Greeter) -> str {\n    return g.greet()\n}\nprint(hello(G(\"ada\")))\n",
        "hi ada\n",
    ),
    (
        "lists_bundle_parts",
        "import Add, Sub, Mul, Div, Arithmetic from std.ops\n\
         struct V(Add, Sub, Mul, Div) {\n    n: int\n\
         \x20   fn add(self, other: V) -> V {\n        return V(self.n + other.n)\n    }\n\
         \x20   fn sub(self, other: V) -> V {\n        return V(self.n - other.n)\n    }\n\
         \x20   fn mul(self, other: V) -> V {\n        return V(self.n * other.n)\n    }\n\
         \x20   fn div(self, other: V) -> V {\n        return V(self.n / other.n)\n    }\n}\n\
         fn twice[T: Arithmetic](x: T) -> T {\n    return x + x\n}\nprint(twice(V(4)).n)\n",
        "8\n",
    ),
    (
        "listed_parent_meets_a_conditional_method",
        "import Eq, Hashable, Comparable from std.cmp\nstruct Cond[T](Eq, Hashable) {\n    v: T\n\
         \x20   fn eq(self, other: Self) -> bool where T: Comparable {\n        return self.v == other.v\n    }\n\
         \x20   fn hash(self) -> int {\n        return 7\n    }\n}\n\
         m := {Cond(1): \"a\"}\nprint(m[Cond(1)])\n",
        "a\n",
    ),
];

#[test]
fn a_type_that_meets_the_supertrait_and_bundle_rules_runs() {
    let dir = std::env::temp_dir().join(format!("chezzi-protocol-list-ok-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    for (tag, src, want) in ACCEPTS {
        std::fs::write(dir.join("main.chz"), src).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["run", "main.chz"])
            .current_dir(&dir)
            .output()
            .expect("run chezzi");
        let stdout = String::from_utf8_lossy(&out.stdout);
        if !out.status.success() || stdout != *want {
            failures.push(format!(
                "[{tag}] want {want:?}, got (exit {:?}) {stdout:?} {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn every_bad_protocol_list_is_rejected_at_its_entry() {
    let dir = std::env::temp_dir().join(format!("chezzi-protocol-list-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut failures = Vec::new();
    for cell in CELLS {
        std::fs::write(dir.join("main.chz"), cell.src).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["check", "main.chz"])
            .current_dir(&dir)
            .output()
            .expect("run chezzi");
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let at_line = text
            .lines()
            .find(|l| l.contains(cell.at))
            .unwrap_or_default();
        if out.status.success() || !at_line.contains(cell.text) {
            failures.push(format!(
                "[{}] want `{}` at {}, got (exit {:?}):\n{text}",
                cell.tag,
                cell.text,
                cell.at,
                out.status.code()
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
