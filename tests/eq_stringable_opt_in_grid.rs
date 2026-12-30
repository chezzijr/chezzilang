//! `Eq` and `Stringable` are opt-in: a struct or enum has `==` and `str()` only when it lists the
//! protocol, or one that builds on it. `print` and `"{x}"` show every value. Each use is checked on a
//! struct and an enum, declared here and imported, unlisted (rejected) and listed (accepted).

use std::process::Command;

use crate::support::tmp_dir::TmpDir;

/// Runs `chezzi <cmd> main.chz` in a folder that holds `files`; gives success and both streams.
fn chezzi(cmd: &str, files: &[(&str, &str)]) -> (bool, String) {
    let dir = TmpDir::new();
    for (name, src) in files {
        dir.write(name, src);
    }
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg(cmd)
        .arg(dir.join("main.chz"))
        .output()
        .expect("run chezzi");
    let text = [out.stdout, out.stderr].map(|s| String::from_utf8_lossy(&s).into_owned());
    (out.status.success(), text.concat())
}

/// `P` as a struct and as an enum, each with a maker, listing `list`.
fn decls(list: &str) -> [String; 2] {
    [
        format!("struct P{list} {{\n    x: int\n}}\nfn mk(x: int) -> P {{ return P(x) }}\n"),
        format!("enum P{list} {{\n    N\n    A(int)\n}}\nfn mk(x: int) -> P {{ return P.A(x) }}\n"),
    ]
}

const IMPORTS: &str = "import Eq, Hashable, Comparable from std.cmp\nimport Stringable from std.string\n\
import std.cmp\n";

/// The uses of `P` that need `Eq`: (declarations, statement). `a` and `b` are two `P`s.
const NEEDS_EQ: &[(&str, &str)] = &[
    ("", "print(a == b)"),
    ("", "print(a != b)"),
    ("", "print(a in [b])"),
    ("", "print([a].contains(b))"),
    ("", "print([a].index_of(b))"),
    ("", "print([a].dedup())"),
    ("", "print([a].unique())"),
    ("", "print([a] == [b])"),
    ("", "print([a].eq([b]))"),
    ("", "print((1, a) == (1, b))"),
    ("", "print({1: a} == {1: b})"),
    ("", "print(?a == ?b)"),
    ("", "print(a.eq(b))"),
    ("", "print(Eq.eq(a, b))"),
    ("", "print(Eq.ne(a, b))"),
    ("", "assert a == b"),
    (
        "fn f[T: Eq](v: T) -> bool { return v == v }\n",
        "print(f(a))",
    ),
    (
        "fn f[T: Eq](v: T) -> bool { return v == v }\n",
        "print(f([a]))",
    ),
    (
        "fn f[T: Eq](v: T) -> bool { return v == v }\n",
        "print(f(?a))",
    ),
    ("struct Q(Eq) {\n    p: P\n}\n", "print(Q(a))"),
    ("enum Q(Eq) {\n    V(P)\n}\n", "print(Q.V(a))"),
    ("struct Bx[T](Eq) {\n    v: T\n}\n", "print(Bx(a) == Bx(b))"),
    (
        "struct Q(Comparable) {\n    p: P\n    fn compare(self, other: Self) -> int { return 0 }\n}\n",
        "print(Q(a) < Q(b))",
    ),
];

/// The uses of `P` that need `Stringable`.
const NEEDS_STRINGABLE: &[(&str, &str)] = &[
    ("", "print(a.str())"),
    ("", "print([a].str())"),
    ("", "print(Stringable.str(a))"),
    ("", "x: Stringable = a\nprint(x)"),
    (
        "fn f[T: Stringable](v: T) -> str { return v.str() }\n",
        "print(f(a))",
    ),
    (
        "fn f[T: Stringable](v: T) -> str { return v.str() }\n",
        "print(f([a]))",
    ),
    (
        "fn f[T: Stringable](v: T) -> str { return v.str() }\n",
        "print(f((1, a)))",
    ),
    (
        "fn f[T: Stringable](v: T) -> str { return v.str() }\n",
        "print(f({1: a}))",
    ),
    (
        "fn f[T: Stringable](v: T) -> str { return v.str() }\n",
        "print(f(?a))",
    ),
    ("struct Q(Stringable) {\n    p: P\n}\n", "print(Q(a))"),
    ("enum Q(Stringable) {\n    V(P)\n}\n", "print(Q.V(a))"),
];

/// The uses that every `P` has.
const FREE: &[(&str, &str)] = &[
    ("", "print(a)"),
    ("", "print(\"{a} {[a]} {(1, a)} {a:>9}\")"),
    ("", "print([a], {1: a}, ?a)"),
    ("", "o: P? = None\nprint(o == None, None != o)"),
    ("", "o: Any = a\nprint(o == o)"),
    ("", "xs: List[Any] = [a]\nprint(xs == xs)"),
    (
        "fn f[T](v: T?) -> bool { return v == None }\n",
        "print(f(?a))",
    ),
    (
        "protocol M {\n    fn m(self) -> int { return 1 }\n}\nstruct S(M) {\n    p: P\n}\n",
        "x: M = S(a)\ny: M = S(b)\nprint(x == y)",
    ),
    (
        "struct Bx[T](Stringable) {\n    v: T\n    fn str(self) -> str { return \"box\" }\n}\n",
        "x: Stringable = Bx(a)\nprint(x)",
    ),
];

/// Runs `uses` with a `P` that lists `list`; `want` is `None` for accepted, else the texts of which
/// the error has one.
fn check(uses: &[(&str, &str)], list: &str, want: Option<&[&str]>, bad: &mut Vec<String>) {
    for decl in decls(list) {
        for (extra, stmt) in uses {
            let tail = format!("{extra}a := mk(1)\nb := mk(1)\n{stmt}\n");
            let local = format!("{IMPORTS}{decl}{tail}");
            let lib = format!("{IMPORTS}{decl}");
            let imported = format!("{IMPORTS}import P, mk from lib\n{tail}");
            for files in [
                vec![("main.chz", local.as_str())],
                vec![("lib.chz", lib.as_str()), ("main.chz", imported.as_str())],
            ] {
                let (ok, text) = chezzi("run", &files);
                let right = match want {
                    None => ok,
                    Some(ts) => {
                        !ok && ts.iter().any(|t| text.contains(t)) && text.contains("type error")
                    }
                };
                if !right {
                    bad.push(format!(
                        "P{list}: {stmt}\nwant {want:?}, got ok={ok}\n{text}"
                    ));
                }
            }
        }
    }
}

fn report(bad: Vec<String>) {
    assert!(
        bad.is_empty(),
        "{} wrong:\n{}",
        bad.len(),
        bad.join("\n---\n")
    );
}

#[test]
fn eq_needs_a_listing() {
    let mut bad = Vec::new();
    check(
        NEEDS_EQ,
        "",
        Some(&["does not list Eq", "has no method 'eq'"]),
        &mut bad,
    );
    report(bad);
}

#[test]
fn a_listed_eq_is_enough() {
    let mut bad = Vec::new();
    check(NEEDS_EQ, "(Eq)", None, &mut bad);
    report(bad);
}

#[test]
fn hashable_and_comparable_bring_eq() {
    let mut bad = Vec::new();
    check(NEEDS_EQ, "(Hashable)", None, &mut bad);
    check(NEEDS_EQ, "(Comparable)", None, &mut bad);
    report(bad);
}

#[test]
fn stringable_needs_a_listing() {
    let mut bad = Vec::new();
    check(
        NEEDS_STRINGABLE,
        "",
        Some(&["does not list Stringable", "has no method 'str'"]),
        &mut bad,
    );
    check(NEEDS_STRINGABLE, "(Stringable)", None, &mut bad);
    report(bad);
}

#[test]
fn display_and_none_and_protocol_values_are_free() {
    let mut bad = Vec::new();
    check(FREE, "", None, &mut bad);
    report(bad);
}

/// Only a method that `print` would call for a listed type warns.
#[test]
fn an_unlisted_str_warns() {
    let mut bad = Vec::new();
    for (list, method, warns) in [
        ("", "fn str(self) -> str { return \"own\" }", true),
        ("", "fn str(self): \"own\"", true),
        (
            "(Stringable)",
            "fn str(self) -> str { return \"own\" }",
            false,
        ),
        ("(Names)", "fn str(self) -> str { return \"own\" }", false),
        ("", "fn str(self, w: int) -> str { return \"own\" }", false),
        ("", "fn str(self) -> str! { return ?\"own\" }", false),
        ("", "fn str() -> str { return \"own\" }", false),
        (
            "",
            "fn eq(self, other: Self) -> bool { return true }",
            false,
        ),
    ] {
        for (head, value) in [("struct P", "P()"), ("enum P", "P.A")] {
            let body = if head.starts_with("enum") {
                "    A\n"
            } else {
                ""
            };
            let src = format!(
                "import Stringable from std.string\nprotocol Names {{\n    fn str(self) -> str\n}}\n\
                 {head}{list} {{\n{body}    {method}\n}}\nprint({value})\n_s: Stringable = 1\n"
            );
            let (ok, text) = chezzi("run", &[("main.chz", &src)]);
            let shown = if list == "(Stringable)" {
                "own"
            } else if head.starts_with("enum") {
                "A"
            } else {
                "P()"
            };
            let warned = text.matches("does not list Stringable, so print").count();
            if !ok || warned != usize::from(warns) || !text.lines().any(|l| l == shown) {
                bad.push(format!("{head}{list} {method}\nwant warns={warns}\n{text}"));
            }
        }
    }
    report(bad);
}
