//! Where a `{` opens a block and where it opens a map or a set. The lexer decides it from the token
//! before the `{`, so the rows are products: every block owner × every body shape, every token that
//! can end a block header, and every position of a map or set literal.
//!
//! Each row is one program and the exact stdout, or a fragment of the error and its line. All rows
//! of a table run, then the test reports every wrong one at once.

use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

enum Want {
    Out(String),
    /// A fragment of the message, and the 1-based line it points at.
    Err(&'static str, usize),
}

struct Row {
    name: String,
    src: String,
    want: Want,
}

fn out(name: impl Into<String>, src: impl Into<String>, want: impl Into<String>) -> Row {
    Row {
        name: name.into(),
        src: src.into(),
        want: Want::Out(want.into()),
    }
}

fn err(name: &str, src: &str, message: &'static str, line: usize) -> Row {
    Row {
        name: name.into(),
        src: src.into(),
        want: Want::Err(message, line),
    }
}

/// Run every row and panic with the list of wrong ones.
fn check(table: &str, rows: Vec<Row>) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("brace_grid_{table}"));
    std::fs::create_dir_all(&dir).unwrap();
    let next = AtomicUsize::new(0);
    let wrong = Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..8 {
            s.spawn(|| {
                while let Some((i, row)) = {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    rows.get(i).map(|r| (i, r))
                } {
                    let path = dir.join(format!("r{i}.chz"));
                    std::fs::write(&path, &row.src).unwrap();
                    let run = Command::new(env!("CARGO_BIN_EXE_chezzi"))
                        .args(["run", "--threads=2"])
                        .arg(&path)
                        .output()
                        .unwrap();
                    let stdout = String::from_utf8_lossy(&run.stdout);
                    let stderr = String::from_utf8_lossy(&run.stderr);
                    let ok = match &row.want {
                        Want::Out(want) => run.status.success() && stdout == *want,
                        Want::Err(message, line) => {
                            !run.status.success()
                                && stderr.contains(message)
                                && stderr.contains(&format!("r{i}.chz:{line}:"))
                        }
                    };
                    if !ok {
                        wrong.lock().unwrap().push(format!(
                            "--- {}\n{}\nstdout: {stdout}stderr: {stderr}",
                            row.name, row.src
                        ));
                    }
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(
        wrong.is_empty(),
        "{} of {} rows wrong\n{}",
        wrong.len(),
        rows.len(),
        wrong.join("\n")
    );
}

/// A statement block's owner: the program with `@B` where the `{ … }` goes. `exits` marks an owner
/// whose block must leave the function. `runs` is false when the block is never entered.
struct Owner {
    name: &'static str,
    src: &'static str,
    exits: bool,
    runs: bool,
}

const fn owner(name: &'static str, src: &'static str) -> Owner {
    Owner {
        name,
        src,
        exits: false,
        runs: true,
    }
}

const OWNERS: &[Owner] = &[
    owner("fn", "fn f() @B\nf()\n"),
    owner("fn arrow unit", "fn f() -> () @B\nf()\n"),
    owner("generic fn", "fn f[T](x: T) @B\nf(1)\n"),
    owner(
        "where fn",
        "import Eq from std.cmp\nfn f[T](x: T) where T: Eq @B\nf(1)\n",
    ),
    owner("nested fn", "fn g() {\n    fn f() @B\n    f()\n}\ng()\n"),
    owner("method", "struct S {\n    fn m(self) @B\n}\nS().m()\n"),
    owner(
        "enum method",
        "enum E {\n    A\n    fn m(self) @B\n}\nE.A.m()\n",
    ),
    owner(
        "protocol default",
        "protocol P {\n    fn m(self) @B\n}\nstruct S(P) {}\nS().m()\n",
    ),
    owner("closure let", "f := fn() -> () @B\nf()\n"),
    owner(
        "closure argument",
        "fn call(f: fn()) { f() }\ncall(fn() -> () @B)\n",
    ),
    owner(
        "closure first argument",
        "fn call(f: fn(), n: int) { f() }\ncall(fn() -> () @B, 1)\n",
    ),
    owner("closure in list", "fs := [fn() -> () @B]\nfs[0]()\n"),
    owner(
        "closure in map",
        "fs := {\"a\": fn() -> () @B, \"b\": fn() -> () {}}\nfs[\"a\"]()\n",
    ),
    owner("closure called", "(fn() -> () @B)()\n"),
    owner("if", "if true @B\n"),
    owner("elif", "if false {} elif true @B\n"),
    owner("else", "if false {} else @B\n"),
    owner("else next line", "if false {\n}\nelse @B\n"),
    owner("for", "for _ in 0..1 @B\n"),
    Owner {
        runs: false,
        ..owner("while", "while false @B\n")
    },
    owner("match arm", "match 1 {\n    1 @B\n    _ {}\n}\n"),
    owner("match last arm", "match 1 {\n    2 {}\n    _ @B\n}\n"),
    owner(
        "match guard arm",
        "match 1 {\n    n if n > 0 @B\n    _ {}\n}\n",
    ),
    owner(
        "wait recv arm",
        "c := Channel[int](1)\nc.send(1)\nwait {\n    _ := c.recv() @B\n}\n",
    ),
    owner(
        "wait send arm",
        "c := Channel[int](1)\nwait {\n    c.send(1) @B\n}\n",
    ),
    owner(
        "wait else",
        "c := Channel[int](1)\nwait {\n    _ := c.recv() {}\n    else @B\n}\n",
    ),
    Owner {
        exits: true,
        ..owner(
            "else guard",
            "fn g() -> int?: None\nfn f() {\n    x := g() else @B\n    print(x)\n}\nf()\n",
        )
    },
    Owner {
        exits: true,
        ..owner(
            "else guard name",
            "fn g() -> int!str: !\"e\"\nfn f() {\n    x := g() else _ @B\n    print(x)\n}\nf()\n",
        )
    },
    owner("recover", "_ := recover @B\n"),
    owner("parallel", "parallel @B\n"),
    owner("spawn", "parallel {\n    spawn @B\n}\n"),
    owner("defer", "fn f() {\n    defer @B\n}\nf()\n"),
];

/// Body shapes: the text between and with the braces, and what it prints.
const BODIES: &[(&str, &str, &str)] = &[
    ("empty", "{}", ""),
    ("space", "{ }", ""),
    ("empty lines", "{\n\n}", ""),
    ("comment only", "{  # c\n    # d\n}", ""),
    ("one line", "{ print(\"b\") }", "b\n"),
    (
        "lines",
        "{\n    print(\"a\")\n    print(\"b\")\n}",
        "a\nb\n",
    ),
    (
        "no indent",
        "{\nprint(\"a\")\n        print(\"b\")\n  }",
        "a\nb\n",
    ),
    (
        "close on last line",
        "{ print(\"a\")\n    print(\"b\") }",
        "a\nb\n",
    ),
    (
        "comments",
        "{  # {\n    # }\n    print(\"a\")  # }\n\n    print(\"b\")\n    # }\n}",
        "a\nb\n",
    ),
    (
        "nested",
        "{\n    if true {\n        for i in 0..2 { print(i) }\n    } else { print(\"no\") }\n    print(\"b\")\n}",
        "0\n1\nb\n",
    ),
    (
        "nested one line",
        "{ if true { if true { print(\"b\") } } }",
        "b\n",
    ),
    (
        "literals",
        "{\n    m := {\"a\": 1}\n    s := {\n        1,\n        2,\n    }\n    print(m, s.len(), {})\n    {3: 4}\n}",
        "{'a': 1} 2 {}\n",
    ),
    (
        "call over lines",
        "{\n    print(\n        \"a\",\n        \"b\"\n    )\n    print([1, 2]\n        .len())\n}",
        "a b\n2\n",
    ),
];

#[test]
fn every_owner_takes_every_body() {
    let mut rows = Vec::new();
    for o in OWNERS {
        for (shape, body, prints) in BODIES {
            let body = if o.exits {
                let open = body.trim_end().strip_suffix('}').unwrap();
                format!("{open}\n    return\n}}")
            } else {
                body.to_string()
            };
            rows.push(out(
                format!("{} × {shape}", o.name),
                o.src.replace("@B", &body),
                if o.runs { *prints } else { "" },
            ));
        }
    }
    check("owners", rows);
}

/// The last token of a header, in each header that ends in an expression. `{` after it is a block.
#[test]
fn a_block_opens_after_every_header_end() {
    let decls = "fn id(x: bool) -> bool: x\nfn opt() -> bool?: ?true\n\
        struct S { b: bool = true }\nenum E { A }\nt := true\nxs := [true]\ns := S()\ntup := (true, 1)\n";
    // each is a true `bool` expression
    let conds = [
        ("name", "t"),
        ("true", "true"),
        ("call", "id(true)"),
        ("paren", "(t)"),
        ("index", "xs[0]"),
        ("field", "s.b"),
        ("tuple element", "tup.0"),
        ("int", "0 < 1"),
        ("float", "0.5 < 1.5"),
        ("str", "\"a\" == \"a\""),
        ("raw str", "r\"a\" == r\"a\""),
        ("bytes", "b\"a\" == b\"a\""),
        ("none", "opt() != None"),
        ("set", "1 in {1, 2}"),
        ("empty map", "{1: 2} != {}"),
        ("map first", "{1: 2}.len() == 1"),
        ("set first", "{1, 2}.len() == 2"),
        ("comprehension", "1 in {x for x in [1]}"),
        ("lambda called", "(fn(v: bool) -> bool: v)(t)"),
        (
            "block lambda called",
            "(fn(v: bool) -> bool { return v })(t)",
        ),
        (
            "block lambda argument",
            "[1].map(fn(v: int) -> int { return v }).len() == 1",
        ),
        ("if value", "if t: true else: false"),
        ("not", "not false"),
        ("hole", "\"{ {1, 2}.len() }\" == \"2\""),
        ("over lines", "id(\n    true\n)"),
    ];
    let mut rows = Vec::new();
    for (name, c) in conds {
        rows.push(out(
            format!("if … {name}"),
            format!("{decls}if {c} {{ print(1) }}\n"),
            "1\n",
        ));
        rows.push(out(
            format!("elif … {name}"),
            format!("{decls}if false {{}} elif {c} {{ print(1) }}\n"),
            "1\n",
        ));
        rows.push(out(
            format!("while … {name}"),
            format!("{decls}while {c} {{\n    print(1)\n    break\n}}\n"),
            "1\n",
        ));
        rows.push(out(
            format!("match … {name}"),
            format!("{decls}match {c} {{\n    true {{ print(1) }}\n    false {{}}\n}}\n"),
            "1\n",
        ));
        rows.push(out(
            format!("value match … {name}"),
            format!("{decls}v := match {c} {{\n    true: 1\n    false: 0\n}}\nprint(v)\n"),
            "1\n",
        ));
        rows.push(out(
            format!("arm guard … {name}"),
            format!("{decls}match 5 {{\n    n if {c} {{ print(1) }}\n    _ {{}}\n}}\n"),
            "1\n",
        ));
        rows.push(out(
            format!("for … {name}"),
            format!("{decls}for v in [{c}] {{ if v {{ print(1) }} }}\n"),
            "1\n",
        ));
        rows.push(out(
            format!("no space … {name}"),
            format!("{decls}if {c}{{print(1)}}\n"),
            "1\n",
        ));
    }
    for (name, src, want) in [
        (
            "open range",
            "for i in 0.. {\n    if i > 1 { break }\n    print(i)\n}\n",
            "0\n1\n",
        ),
        (
            "full range",
            "print([1, 2][..].len())\nfor i in [1, 2][..] { print(i) }\n",
            "2\n1\n2\n",
        ),
        (
            "postfix ?",
            "fn b() -> bool?: ?true\nfn f() -> int? {\n    if b()? { print(1) }\n    return ?2\n}\n_ := f()\n",
            "1\n",
        ),
        (
            "match self",
            "enum E {\n    A\n    fn f(self) {\n        match self { E.A { print(1) } }\n    }\n}\nE.A.f()\n",
            "1\n",
        ),
        (
            "pattern call",
            "enum E {\n    A(int)\n}\nmatch E.A(1) {\n    E.A(n) { print(n) }\n}\n",
            "1\n",
        ),
        (
            "pattern qualified",
            "enum E {\n    A\n    B\n}\nmatch E.A {\n    E.A | E.B { print(1) }\n}\n",
            "1\n",
        ),
        (
            "pattern range",
            "match 1 {\n    0..5 { print(1) }\n    6..=9 {}\n    _ {}\n}\n",
            "1\n",
        ),
        (
            "pattern negative",
            "match -1 {\n    -1 { print(1) }\n    _ {}\n}\n",
            "1\n",
        ),
        (
            "pattern str",
            "match \"a\" {\n    \"a\" { print(1) }\n    _ {}\n}\n",
            "1\n",
        ),
        (
            "pattern None",
            "x: int? = None\nmatch x {\n    None { print(1) }\n    ?n { print(n) }\n}\n",
            "1\n",
        ),
        (
            "pattern tuple",
            "match (1, 2) {\n    (a, 2) { print(a) }\n    _ {}\n}\n",
            "1\n",
        ),
        (
            "pattern bool",
            "match true {\n    true { print(1) }\n    false {}\n}\n",
            "1\n",
        ),
    ] {
        rows.push(out(name, src, want));
    }
    // a return type's last token
    for (ty, value) in [
        ("int", "1"),
        ("()", ""),
        ("int?", "?1"),
        ("int!", "?1"),
        ("int!str", "?1"),
        ("!", ""),
        ("List[int]", "[1]"),
        ("Map[str, int]", "{\"a\": 1}"),
        ("(int, str)", "(1, \"a\")"),
        ("fn() -> int", "fn() -> int: 1"),
        ("fn() -> int?", "fn() -> int?: ?1"),
        ("(int?)?", "??1"),
    ] {
        rows.push(out(
            format!("fn returns {ty}"),
            format!("fn f() -> {ty} {{\n    return {value}\n}}\n_ := f\nprint(1)\n"),
            "1\n",
        ));
        rows.push(out(
            format!("closure returns {ty}"),
            format!("f := fn() -> {ty} {{ return {value} }}\n_ := f\nprint(1)\n"),
            "1\n",
        ));
    }
    check("headers", rows);
}

/// Positions of a map or set literal: the program with `@L`.
#[test]
fn a_literal_stays_a_literal_everywhere() {
    let positions = [
        ("let", "x := @L\nprint(x)\n"),
        ("typed let", "x: Map[str, int] = @L\nprint(x)\n"),
        ("assign", "x: Map[str, int] = {}\nx = @L\nprint(x)\n"),
        (
            "return",
            "fn f() -> Map[str, int] { return @L }\nprint(f())\n",
        ),
        ("inline fn", "fn f() -> Map[str, int]: @L\nprint(f())\n"),
        (
            "inline closure",
            "f := fn() -> Map[str, int]: @L\nprint(f())\n",
        ),
        ("argument", "print(@L)\n"),
        ("second argument", "print(1, @L)\n"),
        (
            "named argument",
            "fn f(m: Map[str, int]): print(m)\nf(m=@L)\n",
        ),
        ("default", "fn f(m: Map[str, int] = @L) { print(m) }\nf()\n"),
        (
            "field default",
            "struct S {\n    m: Map[str, int] = @L\n}\nprint(S().m)\n",
        ),
        ("list", "x: List[Map[str, int]] = [@L]\nprint(x[0])\n"),
        ("tuple", "x: (int, Map[str, int]) = (1, @L)\nprint(x.1)\n"),
        (
            "map value",
            "x: Map[int, Map[str, int]] = {1: @L}\nprint(x[1])\n",
        ),
        ("paren", "x: Map[str, int] = (@L)\nprint(x)\n"),
        (
            "prefix ?",
            "x: Map[str, int]? = ?@L\nprint(x ?? {\"z\": 0})\n",
        ),
        ("coalesce", "x: Map[str, int]? = None\nprint(x ?? @L)\n"),
        ("equal", "x: Map[str, int] = @L\nif x == @L { print(x) }\n"),
        (
            "not equal",
            "x: Map[str, int] = @L\nif x != @L {} else { print(x) }\n",
        ),
        (
            "match arm",
            "x: Map[str, int] = match 1 {\n    1: @L\n    _: {}\n}\nprint(x)\n",
        ),
        (
            "if value",
            "x: Map[str, int] = if true: @L else: {}\nprint(x)\n",
        ),
        (
            "else value",
            "x: Map[str, int] = if false: {} else: @L\nprint(x)\n",
        ),
        (
            "yield",
            "import Iterator from std.iter\nfn g() -> Iterator[Map[str, int]] {\n    yield @L\n}\nfor m in g() { print(m) }\n",
        ),
        (
            "inline recover",
            "x: Map[str, int]! = recover: @L\nprint(x ?? {\"z\": 0})\n",
        ),
        (
            "hole",
            "x: Map[str, int] = @L\nprint(\"{x == ( @L )}\".len() * 0, x)\n",
        ),
        (
            "in block",
            "if true {\n    x: Map[str, int] = @L\n    print(x)\n}\n",
        ),
        ("statement start", "@L\nif true {\n    @L\n}\nprint(@L)\n"),
    ];
    let literals = [
        ("empty", "{}", "{}"),
        ("one", "{\"a\": 1}", "{'a': 1}"),
        (
            "lines",
            "{\n    \"a\": 1,\n    \"b\": 2,\n}",
            "{'a': 1, 'b': 2}",
        ),
        ("comment", "{  # c\n    \"a\": 1,  # }\n}", "{'a': 1}"),
        (
            "closure block",
            "{\"a\": (fn() -> int {\n    n := 1\n    return n\n})()}",
            "{'a': 1}",
        ),
    ];
    let mut rows = Vec::new();
    for (position, src) in positions {
        for (shape, text, shown) in literals {
            // An empty literal needs a type from its position; a comment has no place in a hole.
            if shape == "empty" && matches!(position, "let" | "statement start")
                || position == "hole" && matches!(shape, "comment" | "lines" | "closure block")
            {
                continue;
            }
            let mut want = format!("{shown}\n");
            if position == "second argument" {
                want = format!("1 {want}");
            } else if position == "hole" {
                want = format!("0 {want}");
            }
            rows.push(out(
                format!("{position} × {shape}"),
                src.replace("@L", text),
                want,
            ));
        }
    }
    check("literals", rows);
}

#[test]
fn declarations_take_braces() {
    check(
        "decls",
        vec![
            out("empty struct", "struct S {}\nprint(S())\n", "S()\n"),
            out(
                "struct",
                "struct S {\n    # c\n    x: int\n    y: int = 2  # d\n\n    fn sum(self) -> int: self.x + self.y\n    fn twice(self) -> int {\n        return self.sum() * 2\n    }\n    # e\n}\nprint(S(1).twice())\n",
                "6\n",
            ),
            out(
                "struct one line",
                "struct S { x: int }\nprint(S(1).x)\n",
                "1\n",
            ),
            out(
                "struct one line with a protocol",
                "protocol M {}\nstruct S(M) { x: int }\nprint(S(1).x)\n",
                "1\n",
            ),
            out(
                "generic struct",
                "struct S[T] { x: T }\nprint(S[int](1).x)\n",
                "1\n",
            ),
            out(
                "enum",
                "enum E {\n    A\n    B(int)\n\n    fn n(self) -> int {\n        match self {\n            E.A { return 0 }\n            E.B(k) { return k }\n        }\n    }\n}\nprint(E.B(3).n())\n",
                "3\n",
            ),
            out(
                "empty protocol",
                "protocol M {}\nstruct S(M) {}\nprint(S())\n",
                "S()\n",
            ),
            out(
                "protocol",
                "protocol N {\n    fn name(self) -> str\n    fn hi(self) -> str: \"hi \" + self.name()\n    fn hey(self) -> str {\n        return \"hey \" + self.name()\n    }\n}\nstruct S(N) {\n    fn name(self) -> str: \"s\"\n}\nprint(S().hi(), S().hey())\n",
                "hi s hey s\n",
            ),
            out(
                "extern",
                "extern \"libc.so.6\" {\n    fn abs(n: int) -> int\n}\nprint(abs(-3))\n",
                "3\n",
            ),
            out(
                "quote inline",
                "import std.meta\n@macro\nfn twice(e: std.meta.Expr) -> std.meta.Expr {\n    return @quote: $e + $e\n}\nprint(@twice(2))\n",
                "4\n",
            ),
            err("enum no variant", "enum E {}\n", "variant", 1),
            err("variants one line", "enum E { A B }\n", "", 1),
            err("fields one line", "struct S { x: int y: int }\n", "", 1),
        ],
    );
}

#[test]
fn else_finds_its_owner() {
    let guard = "fn g(ok: bool) -> int? { if ok { return ?1 } else { return None } }\n";
    check(
        "else",
        vec![
            out(
                "same line",
                "if false { print(1) } else { print(2) }\n",
                "2\n",
            ),
            out(
                "next line",
                "if false {\n    print(1)\n}\nelse {\n    print(2)\n}\n",
                "2\n",
            ),
            out(
                "after blank and comment",
                "if false {\n    print(1)\n}\n\n# c\nelse {\n    print(2)\n}\n",
                "2\n",
            ),
            out(
                "elif next line",
                "if false {\n}\nelif true {\n    print(2)\n}\nelse {\n}\n",
                "2\n",
            ),
            out(
                "mixed: brace then colon",
                "if false { print(1) } else: print(2)\n",
                "2\n",
            ),
            out(
                "mixed: colon then brace",
                "if false: print(1)\nelse { print(2) }\n",
                "2\n",
            ),
            out(
                "mixed on one line",
                "if false: print(1) else { print(2) }\n",
                "2\n",
            ),
            out(
                "colon chain",
                "if false: print(1)\nelif true: print(2)\nelse: print(3)\n",
                "2\n",
            ),
            out(
                "inner if owns the near else",
                "if true {\n    if false {}\n    else { print(1) }\n}\nelse { print(2) }\n",
                "1\n",
            ),
            out(
                "guard same line",
                format!(
                    "{guard}fn f() {{\n    x := g(false) else {{ print(2)\n return }}\n    print(x)\n}}\nf()\n"
                ),
                "2\n",
            ),
            out(
                "guard after a value match, next line",
                format!(
                    "{guard}fn f() {{\n    x := match 1 {{\n        1: g(false)\n        _: g(true)\n    }}\n    else {{\n        print(2)\n        return\n    }}\n    print(x)\n}}\nf()\n"
                ),
                "2\n",
            ),
            out(
                "guard after a value match, same line",
                format!(
                    "{guard}fn f() {{\n    x := match 1 {{\n        1: g(false)\n        _: g(true)\n    }} else {{\n        print(2)\n        return\n    }}\n    print(x)\n}}\nf()\n"
                ),
                "2\n",
            ),
            out(
                "wait else after a brace arm",
                "c := Channel[int](1)\nwait {\n    v := c.recv() { print(v) }\n    else { print(2) }\n}\n",
                "2\n",
            ),
            out(
                "wait else after a colon arm",
                "c := Channel[int](1)\nwait {\n    v := c.recv(): print(v)\n    else: print(2)\n}\n",
                "2\n",
            ),
            out(
                "wait else after an arm that ends in a match",
                "c := Channel[int](1)\nwait {\n    v := c.recv(): match v ?? 0 {\n        1: print(1)\n        _: print(0)\n    }\n    else { print(2) }\n}\n",
                "2\n",
            ),
            out(
                "wait else after an if in the arm",
                "c := Channel[int](1)\nc.send(1)\nwait {\n    _ := c.recv() {\n        if false {}\n        else { print(1) }\n    }\n    else { print(2) }\n}\n",
                "1\n",
            ),
            err("else alone", "else { print(1) }\n", "else", 1),
        ],
    );
}

#[test]
fn a_colon_takes_one_expression() {
    const STMT: &str = "a statement needs a block";
    check(
        "colon",
        vec![
            out("fn", "fn f(n: int) -> int: n * 2\nprint(f(2))\n", "4\n"),
            out(
                "fn match",
                "fn f(n: int) -> int: match n {\n    1: 10\n    _: 20\n}\nprint(f(1))\n",
                "10\n",
            ),
            out("if call", "if true: print(1)\n", "1\n"),
            out("for", "for i in 0..2: print(i)\n", "0\n1\n"),
            out(
                "spawn, defer, parallel",
                "fn f() {\n    defer: print(3)\n    parallel: print(1)\n    parallel { spawn: print(2) }\n}\nf()\n",
                "1\n2\n3\n",
            ),
            out(
                "arms mix",
                "match 2 {\n    1: print(1)\n    2 {\n        x := 2\n        print(x)\n    }\n    _: print(3)\n}\n",
                "2\n",
            ),
            out(
                "arm value is a recover block",
                "r: int! = match 1 {\n    1: recover: 1\n    _: ?0\n}\nprint(r ?? 9)\n",
                "1\n",
            ),
            err(
                "return",
                "fn f(b: bool) -> int {\n    if b: return 1\n    return 0\n}\n",
                STMT,
                2,
            ),
            err("assign", "x := 1\nif true: x = 2\n", STMT, 2),
            err("let", "if true: x := 2\n", STMT, 1),
            err("break", "for i in 0..2: break\n", STMT, 1),
            err("continue", "for i in 0..2: continue\n", STMT, 1),
            err("assert", "if true: assert true\n", STMT, 1),
            err("spawn call", "parallel: spawn print(1)\n", STMT, 1),
            err(
                "nested for",
                "if true: for i in 0..2 { print(i) }\n",
                STMT,
                1,
            ),
            err("fn return", "fn f() -> int: return 1\n", STMT, 1),
            err(
                "arm return",
                "fn f() -> int {\n    match 1 {\n        1: return 1\n        _: return 2\n    }\n}\n",
                STMT,
                3,
            ),
            err(
                "value arm with a block",
                "x := match 1 {\n    1 { 5 }\n    _: 0\n}\n",
                "a value `match` arm",
                2,
            ),
        ],
    );
}

/// A closure is an ordinary value, so a `,` may follow the `}` of its body. Only a bare `match` or
/// `recover` block is a whole value that ends its line.
#[test]
fn a_comma_follows_a_closure_that_ends_in_a_block() {
    let mut rows = Vec::new();
    for (name, closure) in [
        ("block", "fn() -> int { return 1 }"),
        ("lines", "fn() -> int {\n    return 1\n}"),
        ("match body", "fn(): match 1 {\n    1: 1\n    _: 0\n}"),
        ("recover body", "fn(): recover {\n    panic(\"x\")\n}"),
        ("empty", "fn() {}"),
    ] {
        for (place, src) in [
            ("tuple, first", format!("t := ({closure}, 2)\nprint(t.1)\n")),
            (
                "tuple, middle",
                format!("t := (0, {closure}, 2)\nprint(t.2)\n"),
            ),
            (
                "tuple, trailing comma",
                format!("t := (2, {closure},)\nprint(t.0)\n"),
            ),
            (
                "value list",
                format!("f, n := {closure}, 2\nprint(n)\n_ := f\n"),
            ),
            (
                "value list, middle",
                format!("a, f, n := 0, {closure}, 2\nprint(n)\n_ := (a, f)\n"),
            ),
            (
                "return list",
                format!("fn g() -> (Any, int) {{\n    return {closure}, 2\n}}\nprint(g().1)\n"),
            ),
            (
                "list",
                format!("fs := [{closure}, {closure}]\nprint(fs.len())\n"),
            ),
            (
                "argument",
                format!("fn g(f: Any, n: int) {{ print(n) }}\ng({closure}, 2)\n"),
            ),
        ] {
            rows.push(out(&format!("{name}, {place}"), &src, "2\n"));
        }
    }
    for (name, block) in [
        ("match", "match 1 {\n    1: 1\n    _: 0\n}"),
        ("recover", "recover {\n    panic(\"x\")\n}"),
    ] {
        rows.push(err(
            &format!("bare {name}"),
            &format!("a, b := {block}, 2\n"),
            "expected end of line, found ','",
            if name == "match" { 4 } else { 3 },
        ));
    }
    check("comma", rows);
}

#[test]
fn an_unclosed_bracket_is_named_when_code_follows_it() {
    const BRACE: &str = "'{' was never closed";
    let tail = "fn main() {\n    print(1)\n}\nmain()\n";
    let mut rows = Vec::new();
    for (name, open) in [
        ("fn", "fn f() {\n    print(1)\n"),
        ("if", "if true {\n    print(1)\n"),
        ("else", "if true {\n    print(1)\n} else {\n    print(2)\n"),
        ("for", "for i in 0..2 {\n    print(i)\n"),
        ("while", "while false {\n    print(1)\n"),
        ("match", "match 1 {\n    1: print(1)\n    _: print(2)\n"),
        ("recover", "r := recover {\n    print(1)\n"),
        ("spawn", "spawn {\n    print(1)\n"),
        ("defer", "defer {\n    print(1)\n"),
        ("parallel", "parallel {\n    spawn print(1)\n"),
        ("struct", "struct P {\n    x: int\n"),
        (
            "method",
            "struct P {\n    x: int\n    fn m(self) {\n        print(1)\n}\n",
        ),
        ("enum", "enum E {\n    A\n"),
        ("protocol", "protocol Q {\n    fn q(self) -> int\n"),
        ("map", "m := {\"a\": 1\n"),
    ] {
        // The innermost opener that nothing closes; a method's `}` at column 1 closes the method.
        let line = if name == "else" { 3 } else { 1 };
        for (end, after) in [
            ("end", ""),
            ("fn after", tail),
            ("call after", "print(1)\n"),
        ] {
            rows.push(err(
                &format!("{name}, {end}"),
                &format!("{open}{after}"),
                BRACE,
                line,
            ));
        }
    }
    for (name, src, message, line) in [
        (
            "match in a fn",
            "fn f(x: int) {\n    match x {\n        1: print(1)\n        _: print(2)\n\n    print(3)\n}\nf(1)\n",
            BRACE,
            1,
        ),
        (
            "map in a fn",
            "fn a() {\n    m := {\"a\": 1\n    print(m)\n}\na()\n",
            BRACE,
            1,
        ),
        (
            "paren in a fn",
            "fn a() {\n    print(1\n}\na()\n",
            "'(' was never closed",
            2,
        ),
        (
            "paren in a list",
            "xs := [1, (2, 3]\nprint(xs)\n",
            "'(' was never closed",
            1,
        ),
        (
            "closed, wrong inside",
            "fn a() {\n    print(1 2)\n}\n",
            "expected ')'",
            2,
        ),
        (
            "stray brace in a call",
            "fn a() {\n    print(1 } )\n}\n",
            "expected ')', found '}'",
            2,
        ),
        (
            "stray brace in a nested list",
            "fn a() {\n    print([1, [2 } ]])\n}\n",
            "expected ']', found '}'",
            2,
        ),
        (
            "unclosed after the error",
            "x := 1 2\nfn a() {\n",
            "integer 2",
            1,
        ),
    ] {
        rows.push(err(name, src, message, line));
    }
    check("unclosed", rows);
}

/// `if c: {` mixes the two body forms. After a `:` a `{` is a map or a set, so a body of statements
/// there is an error at the `:`; a map, an empty literal and a set on the `:` line stay values.
#[test]
fn a_colon_before_a_block_is_the_error() {
    const EXTRA: &str = "remove the ':' before the '{'";
    let mut rows = Vec::new();
    for (owner, head, tail) in [
        ("fn", "fn f(): ", ""),
        ("fn with a type", "fn f() -> int: ", ""),
        ("if", "if true: ", ""),
        ("for", "for i in 0..2: ", ""),
        ("while", "while true: ", ""),
        ("closure", "f := fn(): ", ""),
        ("else", "if true {\n} else: ", ""),
        ("elif", "if true {\n} elif false: ", ""),
        ("spawn", "spawn: ", ""),
        ("defer", "defer: ", ""),
        ("parallel", "parallel: ", ""),
        ("recover", "r := recover: ", ""),
        ("match arm", "match 1 {\n    _: ", "\n}"),
        ("else guard", "x := g() else: ", ""),
    ] {
        let line = 1 + head.matches('\n').count();
        for (body, src) in [
            ("a call", "{\n    print(1)\n}"),
            ("a set", "{\n    1, 2\n}"),
            ("a comment first", "{ # why\n    # more\n    print(1)\n}"),
            ("a let", "{\n    y := 2\n    print(y)\n}"),
            ("a typed let", "{\n    y: int = 2\n    print(y)\n}"),
            ("an assignment", "{\n    y = 2\n}"),
            ("a nested if", "{\n    if true { print(1) }\n}"),
            (
                "a recover first",
                "{\n    recover: print(1)\n    print(2)\n}",
            ),
            (
                "a call, then a one-line if",
                "{\n    print(1)\n    if true: print(2)\n}",
            ),
            ("return on the line", "{ return 1 }"),
            ("a let on the line", "{ y := 2 }"),
        ] {
            rows.push(err(
                &format!("{owner}, {body}"),
                &format!("{head}{src}{tail}\n"),
                EXTRA,
                line,
            ));
        }
    }
    // The body of a test is a block, never `:` and an expression.
    rows.push(err(
        "test",
        "test \"t\": {\n    print(1)\n}\n",
        "a block is written `{ … }`, not `:`",
        1,
    ));
    for (name, value, want) in [
        ("empty", "{}", "{}"),
        ("empty on two lines", "{\n}", "{}"),
        (
            "map",
            "{\n    \"a\": 1,\n    \"b\": 2,\n}",
            "{'a': 1, 'b': 2}",
        ),
        ("map on the line", "{\"a\": 1}", "{'a': 1}"),
        ("map with a call as key", "{\n    chr(97): 1\n}", "{'a': 1}"),
        (
            "key that ends its line in an operator",
            "{\n    \"a\" +\n        \"b\": 1\n}",
            "{'ab': 1}",
        ),
        (
            "key with an operator on the next line",
            "{\n    \"a\"\n        + \"b\": 1\n}",
            "{'ab': 1}",
        ),
        (
            "key with a method on the next line",
            "{\n    \"a\"\n        .upper(): 1\n}",
            "{'A': 1}",
        ),
        (
            "key with its dot on the line before",
            "{\n    \"a\".\n        upper(): 1\n}",
            "{'A': 1}",
        ),
        (
            "key with an index on the next line",
            "{\n    [\"a\"]\n        [0]: 1\n}",
            "{'a': 1}",
        ),
        (
            "key with its colon on the next line",
            "{\n    \"a\"\n        : 1\n}",
            "{'a': 1}",
        ),
        (
            "map comprehension",
            "{\n    chr(97 + i): i for i in 0..1\n}",
            "{'a': 0}",
        ),
    ] {
        rows.push(out(
            name,
            &format!("fn f() -> Map[str, int]: {value}\nprint(f())\n"),
            &format!("{want}\n"),
        ));
    }
    for (name, value, want) in [
        ("set on the line", "{1, 2}", "{1, 2}"),
        ("set that starts on the line", "{1,\n    2}", "{1, 2}"),
        ("set in parentheses", "({\n    1, 2\n})", "{1, 2}"),
    ] {
        rows.push(out(
            name,
            &format!("fn f() -> Set[int]: {value}\nprint(f())\n"),
            &format!("{want}\n"),
        ));
    }
    rows.push(err(
        "a mistake in a map stays its own error",
        "fn f() -> Map[str, int]: {\n    \"a\": 1\n    \"b\": 2\n}\n",
        "expected '}'",
        3,
    ));
    // Without the `:` a value arm is an error too, so the message there must not say to remove it.
    for (name, body) in [
        ("a set below", "{\n        \"a\", \"b\"\n    }"),
        ("a return", "{ return 1 }"),
    ] {
        rows.push(err(
            &format!("value match arm, {name}"),
            &format!("x := match 1 {{\n    1: {body}\n    _: 0\n}}\n"),
            "a value `match` arm takes `:` and one expression, not a block",
            2,
        ));
    }
    check("extra_colon", rows);
}

#[test]
fn broken_and_old_forms_say_what_to_write() {
    const OLD: &str = "a block is written `{ … }`";
    check(
        "errors",
        vec![
            err("old if", "if true:\n    print(1)\n", OLD, 1),
            err("old fn", "fn f():\n    print(1)\nf()\n", OLD, 1),
            err("old struct", "struct S:\n    x: int\n", OLD, 1),
            err("old match", "match 1:\n    1: print(1)\n", OLD, 1),
            err("old else", "if true {\n}\nelse:\n    print(1)\n", OLD, 3),
            err("old recover", "r := recover:\n    print(1)\n", OLD, 1),
            err(
                "old closure argument",
                "print([1].map(fn(x: int) -> int:\n    return x\n))\n",
                OLD,
                1,
            ),
            err(
                "unclosed block",
                "fn f() {\n    print(1)\n\nprint(2)\n",
                "never closed",
                1,
            ),
            err(
                "unclosed inner block",
                "fn f() {\n    if true {\n        print(1)\n}\n",
                "never closed",
                1,
            ),
            err(
                "a comment line hides the end of a hole",
                "s := \"{fn() -> int {\n    # c }}\"\n",
                "'#' starts a comment inside an interpolation hole",
                2,
            ),
            err("extra closer", "if true { print(1) } }\n", "}", 1),
            err("closer of the wrong kind", "if true { print(1) )\n", ")", 1),
            err("semicolon", "x := 1; y := 2\n", ";", 1),
            err(
                "two statements on a line",
                "if true { print(1) print(2) }\n",
                "",
                1,
            ),
            err(
                "block on the next line",
                "if true\n{\n    print(1)\n}\n",
                "",
                1,
            ),
            err(
                "map entries in a closure block",
                "f := fn() -> Map[str, int] { \"a\": 1 }\n",
                "",
                1,
            ),
            out("pass is a name", "pass := 3\nprint(pass)\n", "3\n"),
            out(
                "crlf",
                "if true {\r\n    print(1)\r\n} else {\r\n    print(2)\r\n}\r\n",
                "1\n",
            ),
            out("no final newline", "if true { print(1) }", "1\n"),
            out(
                "method chain in a block",
                "if true {\n    print([1, 2]\n        .map(fn(x: int) -> int { return x * 2 })\n        .len())\n    n := [1, 2]\n        .len()\n    print(n)\n}\n",
                "2\n2\n",
            ),
            out(
                "newlines come back after a bracket",
                "if true {\n    xs := [\n        1,\n    ]\n    print(xs)\n}\n",
                "[1]\n",
            ),
            out(
                "block in a hole",
                "print(\"{[1, 2].map(fn(x: int) -> int { return x * 2 })}\")\n",
                "[2, 4]\n",
            ),
            out(
                "format spec after a block in a hole",
                "print(\"{(fn() -> int { return 7 })():>3}\")\n",
                "  7\n",
            ),
            out(
                "doubled braces are text",
                "if true { print(\"{{ {1} }}\") }\n",
                "{ {1} }\n",
            ),
        ],
    );
}
