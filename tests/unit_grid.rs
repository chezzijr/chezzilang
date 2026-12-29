//! `()` as a value, a type and a pattern. The rows are products: every value position beside the
//! same row with a 1-tuple, every way to get a `()` × every way to use it (warning or none), and
//! every type form that holds `()` or a fn type with no `->`.
//!
//! Each row is one program and the exact stdout with the exact warnings, or a fragment of the error
//! and its line. All rows of a table run, then the test reports every wrong one at once.

#[path = "support/needed_imports.rs"]
mod needed_imports;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

enum Want {
    /// The stdout, and the warnings as (line, fragment).
    Out(String, Vec<(usize, String)>),
    /// A fragment of the message, and the 1-based line it points at. No "always returns ()" warning
    /// beside it: the error already says that the value is `()`.
    Err(String, usize),
}

struct Row {
    name: String,
    src: String,
    want: Want,
}

fn out(name: impl Into<String>, src: impl Into<String>, want: impl Into<String>) -> Row {
    warned(name, src, want, vec![])
}

fn warned(
    name: impl Into<String>,
    src: impl Into<String>,
    want: impl Into<String>,
    warnings: Vec<(usize, String)>,
) -> Row {
    Row {
        name: name.into(),
        src: src.into(),
        want: Want::Out(want.into(), warnings),
    }
}

fn err(
    name: impl Into<String>,
    src: impl Into<String>,
    message: impl Into<String>,
    line: usize,
) -> Row {
    Row {
        name: name.into(),
        src: src.into(),
        want: Want::Err(message.into(), line),
    }
}

/// Run every row and panic with the list of wrong ones.
fn check(table: &str, rows: Vec<Row>) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("unit_grid_{table}"));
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
                    std::fs::write(&path, needed_imports::needed_imports(&row.src)).unwrap();
                    let run = Command::new(env!("CARGO_BIN_EXE_chezzi"))
                        .args(["run", "--threads=2"])
                        .arg(&path)
                        .output()
                        .unwrap();
                    let stdout = String::from_utf8_lossy(&run.stdout);
                    let stderr = String::from_utf8_lossy(&run.stderr);
                    let at = |line: usize| format!("r{i}.chz:{line}:");
                    let ok = match &row.want {
                        Want::Out(want, warnings) => {
                            let got: Vec<&str> =
                                stderr.lines().filter(|l| l.contains("warning (")).collect();
                            run.status.success()
                                && stdout == *want
                                && got.len() == warnings.len()
                                && got
                                    .iter()
                                    .zip(warnings)
                                    .all(|(l, (n, m))| l.contains(&at(*n)) && l.contains(m))
                        }
                        Want::Err(message, line) => {
                            !run.status.success()
                                && stderr.contains(message.as_str())
                                && stderr.contains(&at(*line))
                                && !stderr.contains("always returns ()")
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

/// (position, program, stdout). `@V` is the value, `@T` its type, `@J` its JSON text.
const POSITIONS: &[(&str, &str, &str)] = &[
    ("let", "x := @V\nprint(x)\n", "@V\n"),
    ("annotated let", "x: @T = @V\nprint(x)\n", "@V\n"),
    ("const", "X: const @T = @V\nprint(X)\n", "@V\n"),
    (
        "local let",
        "fn f() {\n    x := @V\n    print(x)\n}\nf()\n",
        "@V\n",
    ),
    (
        "reassign",
        "fn f() {\n    x := @V\n    x = @V\n    print(x)\n}\nf()\n",
        "@V\n",
    ),
    (
        "captured",
        "fn f() -> fn() -> @T {\n    x := @V\n    return fn(): x\n}\nr: @T = f()()\nprint(r)\n",
        "@V\n",
    ),
    (
        "struct field",
        "struct S {\n    a: @T\n}\ns := S(@V)\nprint(s.a, s)\n",
        "@V S(a=@V)\n",
    ),
    (
        "field default",
        "struct S {\n    a: @T = @V\n}\nprint(S().a)\n",
        "@V\n",
    ),
    (
        "variant payload",
        "enum E {\n    A(@T)\n    B\n}\nprint(E.A(@V))\n",
        "A(@V)\n",
    ),
    ("param", "fn f(x: @T) {\n    print(x)\n}\nf(@V)\n", "@V\n"),
    (
        "param default",
        "fn f(x: @T = @V) {\n    print(x)\n}\nf()\n",
        "@V\n",
    ),
    (
        "variadic param",
        "fn f(...x: @T) {\n    print(x)\n}\nf(@V, @V)\n",
        "[@V, @V]\n",
    ),
    (
        "return",
        "fn f() -> @T {\n    return @V\n}\nx: @T = f()\nprint(x)\n",
        "@V\n",
    ),
    (
        "list",
        "xs: List[@T] = [@V, @V]\nprint(xs, xs[0])\n",
        "[@V, @V] @V\n",
    ),
    (
        "list method",
        "xs := [@V]\nxs.push(@V)\nprint(xs.len(), xs.contains(@V))\n",
        "2 true\n",
    ),
    (
        "map value",
        "m: Map[str, @T] = {\"a\": @V}\nprint(m, m[\"a\"])\n",
        "{'a': @V} @V\n",
    ),
    (
        "map key",
        "m: Map[@T, int] = {@V: 1}\nprint(m, m[@V])\n",
        "{@V: 1} 1\n",
    ),
    (
        "set",
        "s: Set[@T] = {@V, @V}\nprint(s, @V in s)\n",
        "{@V} true\n",
    ),
    (
        "tuple element",
        "t: (int, @T) = (1, @V)\nprint(t, t.1)\n",
        "(1, @V) @V\n",
    ),
    ("nested", "print((@V,), [(@V, @V)])\n", "(@V,) [(@V, @V)]\n"),
    ("option", "x: @T? = ?@V\nprint(x)\n", "@V\n"),
    ("option absent", "x: @T? = None\nprint(x)\n", "None\n"),
    ("option list", "print([None, ?@V])\n", "[None, @V]\n"),
    (
        "result",
        "fn f() -> @T!str {\n    return ?@V\n}\nmatch f() {\n    ?v: print(v)\n    !e: print(e)\n}\n",
        "@V\n",
    ),
    (
        "coalesce",
        "fn f() -> @T? {\n    return None\n}\nprint(f() ?? @V)\n",
        "@V\n",
    ),
    (
        "channel",
        "c := Channel[@T](1)\nc.send(@V)\nprint(c.recv() ?? @V)\n",
        "@V\n",
    ),
    (
        "channel wait",
        "c := Channel[@T](1)\nc.send(@V)\nwait {\n    x := c.recv(): print(x == ?@V)\n}\n",
        "true\n",
    ),
    (
        "task",
        "import Executor from std.concurrency.executor\nex := Executor.new(1)\nt := ex.submit(fn(tok): @V)\nprint(t.get() == ?@V)\nex.shutdown()\n",
        "true\n",
    ),
    (
        "Shared",
        "import Shared from std.concurrency\ns := Shared(@V)\ns.set(@V)\nprint(s.get())\n",
        "@V\n",
    ),
    (
        "RwShared",
        "import RwShared from std.concurrency\ns := RwShared[@T](@V)\nprint(s.read(fn(v): v))\n",
        "@V\n",
    ),
    (
        "closure result",
        "print([1, 2].map(fn(n): @V))\n",
        "[@V, @V]\n",
    ),
    ("fold", "print([1, 2].fold(@V, fn(a, n): a))\n", "@V\n"),
    (
        "generic T",
        "fn id[T](x: T) -> T {\n    return x\n}\nprint(id(@V), id[@T](@V))\n",
        "@V @V\n",
    ),
    (
        "generic struct",
        "struct B[T] {\n    a: T\n    fn get(self) -> T {\n        return self.a\n    }\n}\nx := B(@V).get()\nprint(x, B[@T](@V))\n",
        "@V B(a=@V)\n",
    ),
    (
        "Eq bound",
        "import Eq from std.cmp\nfn same[T](a: T, b: T) -> bool where T: Eq {\n    return a == b\n}\nprint(same(@V, @V), @V.eq(@V))\n",
        "true true\n",
    ),
    ("==", "print(@V == @V, @V != @V)\n", "true false\n"),
    (
        "ordering",
        "print(@V < @V, @V <= @V, [@V, @V].sorted(), @V.compare(@V))\n",
        "false true [@V, @V] 0\n",
    ),
    ("hash", "print(@V.hash() == @V.hash())\n", "true\n"),
    (
        "text",
        "print(\"{@V}\", @V.str(), \"{[@V]}\")\n",
        "@V @V [@V]\n",
    ),
    ("Any", "fn f(x: Any) {\n    print(x)\n}\nf(@V)\n", "@V\n"),
    (
        "JSON",
        "import std.json\nprint(json.encode([@V]))\n",
        "[@J]\n",
    ),
    ("if value", "x := if true: @V else: @V\nprint(x)\n", "@V\n"),
    (
        "match value",
        "x := match 1 {\n    _: @V\n}\nprint(x)\n",
        "@V\n",
    ),
    ("comprehension", "print([@V for i in 0..2])\n", "[@V, @V]\n"),
    ("alias", "type A = @T\nx: A = @V\nprint(x)\n", "@V\n"),
    ("discard", "_ := @V\n_ = @V\nprint(1)\n", "1\n"),
    ("recover", "r := recover: @V\nprint(r == ?@V)\n", "true\n"),
];

/// Rows that are an error for both values. (position, program, line).
const REJECTED: &[(&str, &str, usize)] = &[
    ("wrong slot", "x: int = @V\n", 1),
    ("arithmetic", "print(@V + 1)\n", 1),
    ("condition", "if @V {\n    print(1)\n}\n", 1),
    ("order", "print(@V < 1)\n", 1),
    ("call", "@V()\n", 1),
    ("iterate", "for x in @V {\n    print(x)\n}\n", 1),
    ("missing method", "@V.nope()\n", 1),
    ("missing field", "print(@V.nope)\n", 1),
    ("against the other", "print(@V == 1)\n", 1),
    (
        "plain in a carrier",
        "fn f() -> @T!str {\n    return @V\n}\n",
        2,
    ),
];

#[test]
fn a_unit_is_a_value_where_a_tuple_is() {
    let mut rows = Vec::new();
    for (v, t, j) in [("()", "()", "null"), ("(1,)", "(int,)", "[1]")] {
        let put = |s: &str| s.replace("@V", v).replace("@T", t).replace("@J", j);
        for (name, src, want) in POSITIONS {
            rows.push(out(format!("{name} {v}"), put(src), put(want)));
        }
        for (name, src, line) in REJECTED {
            rows.push(err(format!("{name} {v}"), put(src), "", *line));
        }
    }
    check("values", rows);
}

/// The declarations the ways below read.
const DECLS: &str = "\
import Shared from std.concurrency
import std.fs
fn log(s: str) {
    print(s)
}
fn unit() -> () {
    print(\"a\")
}
struct L {
    f: fn(str)
    fn log(self, s: str) {
        print(s)
    }
    fn make(s: str) {
        print(s)
    }
}
protocol P {
    fn show(self, s: str)
    fn twice(self, s: str) {
        self.show(s)
    }
}
struct Q(P) {
    fn show(self, s: str) {
        print(s)
    }
}
fn id[T](x: T) -> T {
    return x
}
fn may(s: str) -> !str {
    print(s)
}
struct H[T] {
    f: fn() -> T
}
";

/// (name, setup lines, expression, stdout, callee name): the ways to get a `()`. The callee name is
/// the one the warning says; `None` is no warning, `Some(\"\")` a callee with no name.
const WAYS: &[(&str, &str, &str, &str, Option<&str>)] = &[
    ("literal", "", "()", "", None),
    ("fn", "", "log(\"a\")", "a\n", Some("log")),
    ("fn -> ()", "", "unit()", "a\n", Some("unit")),
    ("method", "l := L(log)", "l.log(\"a\")", "a\n", Some("log")),
    ("static method", "", "L.make(\"a\")", "a\n", Some("make")),
    (
        "type path method",
        "l := L(log)",
        "L.log(l, \"a\")",
        "a\n",
        Some("log"),
    ),
    (
        "protocol method",
        "p: P = Q()",
        "p.show(\"a\")",
        "a\n",
        Some("show"),
    ),
    (
        "protocol default",
        "",
        "Q().twice(\"a\")",
        "a\n",
        Some("twice"),
    ),
    (
        "protocol path",
        "",
        "P.show(Q(), \"a\")",
        "a\n",
        Some("show"),
    ),
    (
        "closure",
        "g := fn(s: str) { print(s) }",
        "g(\"a\")",
        "a\n",
        Some("g"),
    ),
    ("fn value", "g := log", "g(\"a\")", "a\n", Some("g")),
    ("fn field", "l := L(log)", "l.f(\"a\")", "a\n", Some("f")),
    (
        "called literal",
        "",
        "(fn() { print(\"a\") })()",
        "a\n",
        Some(""),
    ),
    ("indexed", "gs := [log]", "gs[0](\"a\")", "a\n", Some("")),
    (
        "native method",
        "xs := [2, 1]",
        "xs.sort()",
        "",
        Some("sort"),
    ),
    ("builtin fn", "", "print(\"a\")", "a\n", Some("print")),
    ("generic set", "s := Shared(1)", "s.set(2)", "", Some("set")),
    (
        "channel send",
        "c := Channel[int](1)",
        "c.send(2)",
        "",
        Some("send"),
    ),
    ("generic fn", "", "id(())", "", None),
    ("generic method", "s := Shared(())", "s.get()", "", None),
    ("generic field", "h := H(fn(): ())", "h.f()", "", None),
    ("`?`", "", "may(\"a\")?", "a\n", None),
    ("`??`", "", "(may(\"a\") ?? ())", "a\n", None),
    ("group", "", "(log(\"a\"))", "a\n", Some("log")),
];

#[test]
fn a_call_that_always_returns_unit_warns_where_a_value_is_needed() {
    // the setup line follows the declarations, then the program
    let first = DECLS.lines().count() + 2;
    // (use, program, stdout after the way's own, warns)
    let uses = [
        ("bind", "x := @\nprint(x)\n", "()\n", true),
        ("annotated bind", "x: () = @\nprint(x)\n", "()\n", false),
        ("`_ :=`", "_ := @\n", "", false),
        ("`_ =`", "_ = @\n", "", false),
        (
            "argument",
            "fn a[T](x: T) { print(x) }\na(@)\n",
            "()\n",
            true,
        ),
        (
            "`()` argument",
            "fn a(x: ()) { print(x) }\na(@)\n",
            "()\n",
            false,
        ),
        ("print", "print(@)\n", "()\n", true),
        ("interpolation", "print(\"{@}\")\n", "()\n", true),
        ("list", "print([@])\n", "[()]\n", true),
        ("statement", "@\n", "", false),
        (
            "closure body",
            "print([1].map(fn(n): @))\n",
            "[()]\n",
            false,
        ),
        (
            "`-> ()` body",
            "fn b() -> (): @\nr: () = b()\nprint(r)\n",
            "()\n",
            false,
        ),
    ];
    let mut rows = Vec::new();
    for (way, setup, expr, printed, callee) in WAYS {
        for (used, program, after, warns) in &uses {
            // `?` in a body needs a carrier return, and a `"` ends the string around it.
            if (expr.contains('?') && used.contains("body"))
                || (expr.contains('"') && *used == "interpolation")
            {
                continue;
            }
            let src = format!("{DECLS}{setup}\n{}", program.replace('@', expr));
            let at = first + usize::from(program.starts_with("fn a"));
            let mut warnings = Vec::new();
            if let Some(name) = callee
                && *warns
            {
                let subject = if name.is_empty() {
                    "this call".to_string()
                } else {
                    format!("'{name}'")
                };
                warnings.push((at, format!("{subject} always returns ()")));
            }
            rows.push(warned(
                format!("{way} / {used}"),
                src,
                format!("{printed}{after}"),
                warnings,
            ));
        }
    }
    check("warnings", rows);
}

/// A slot of another type gives the error alone: the warning would say the same thing twice.
#[test]
fn a_unit_call_in_a_slot_of_another_type_is_one_error() {
    let first = DECLS.lines().count() + 2;
    // (slot, program, message, line after the setup)
    let slots = [
        ("annotated bind", "x: int = @\n", "cannot assign () to", 0),
        ("optional bind", "x: ()? = @\n", "cannot assign () to", 0),
        ("reassign", "x := 0\nx = @\n", "cannot assign () to int", 1),
        ("argument", "fn a(x: int) { print(x) }\na(@)\n", "()", 1),
        ("field", "struct F {\n    n: int\n}\nprint(F(@))\n", "()", 3),
        (
            "field write",
            "struct F {\n    n: int\n}\nv := F(1)\nv.n = @\n",
            "()",
            4,
        ),
        ("list slot", "x: List[int] = [@]\n", "()", 0),
        ("push", "x := [1]\nx.push(@)\n", "()", 1),
        ("return", "fn b() -> int {\n    return @\n}\n", "()", 1),
        ("inline body", "fn b() -> int: @\n", "()", 0),
    ];
    let mut rows = Vec::new();
    for (way, setup, expr, _, callee) in WAYS {
        if callee.is_none() {
            continue;
        }
        for (slot, program, message, at) in slots {
            rows.push(err(
                format!("{way} / {slot}"),
                format!("{DECLS}{setup}\n{}", program.replace('@', expr)),
                message,
                first + at,
            ));
        }
    }
    // No slot asks for the operand's value, so nothing else says it.
    rows.push(warned(
        "an operand below a typed slot",
        format!("{DECLS}\nx: bool = log(\"a\") == ()\nprint(x)\n"),
        "a\ntrue\n",
        vec![(first, "'log' always returns ()".to_string())],
    ));
    check("wrong_slots", rows);
}

/// `u?.log()` is a `()?`, by the ordinary `?.` rule.
#[test]
fn an_optional_call_of_a_void_method_is_an_optional_unit() {
    let head = "struct L {\n    fn log(self, s: str) {\n        print(s)\n    }\n}\n";
    let mut rows = Vec::new();
    for (value, ran, text) in [("?L()", "a\n", "()"), ("None", "", "None")] {
        let l = format!("{head}u: L? = {value}\n");
        rows.push(out("statement", format!("{l}u?.log(\"a\")\n"), ran));
        rows.push(out(
            "a closure that ends in it",
            format!("{l}f := fn(): u?.log(\"a\")\nf()\n"),
            ran,
        ));
        rows.push(out(
            "bind",
            format!("{l}x: ()? = u?.log(\"a\")\nprint(x)\n"),
            format!("{ran}{text}\n"),
        ));
        rows.push(out(
            "print",
            format!("{l}print(u?.log(\"a\"))\n"),
            format!("{ran}{text}\n"),
        ));
        rows.push(out(
            "coalesce",
            format!("{l}print(u?.log(\"a\") ?? ())\n"),
            format!("{ran}()\n"),
        ));
        rows.push(out("`_ :=`", format!("{l}_ := u?.log(\"a\")\n"), ran));
        rows.push(out(
            "match",
            format!("{l}match u?.log(\"a\") {{\n    ?(): print(1)\n    None: print(0)\n}}\n"),
            if ran.is_empty() { "0\n" } else { "a\n1\n" },
        ));
    }
    rows.push(err(
        "wrong slot",
        format!("{head}u: L? = None\nx: int = u?.log(\"a\")\n"),
        "cannot assign ()? to",
        7,
    ));
    check("opt_chain", rows);
}

/// Every type form with `()` or a fn type with no `->`, as the type of a parameter that takes the
/// value; a mismatch prints the type.
#[test]
fn types_that_hold_a_unit() {
    let head = "fn log(n: int) { print(n) }\nfn void() { print(0) }\nfn bad() -> !str {\n    return !\"e\"\n}\n";
    // (type, a value, what the message prints)
    let types = [
        ("()", "()", "()"),
        ("()?", "?()", "()?"),
        ("()!str", "bad()", "!str"),
        ("!str", "bad()", "!str"),
        ("()!", "recover: void()", "!"),
        ("fn(int)", "log", "fn(int)"),
        ("fn(int) -> ()", "log", "fn(int)"),
        ("fn(n: int)", "log", "fn(int)"),
        ("fn()", "void", "fn()"),
        ("fn() -> !str", "bad", "fn() -> !str"),
        ("(fn(int))?", "?log", "(fn(int))?"),
        ("(fn(int),)", "(log,)", "(fn(int),)"),
        ("(fn(int))!str", "?log", "(fn(int))!str"),
        ("List[fn()]", "[void]", "List[fn()]"),
        ("Map[str, fn(int)]", "{\"a\": log}", "Map[str, fn(int)]"),
        ("List[()]", "[()]", "List[()]"),
        ("((), ())", "((), ())", "((), ())"),
        ("fn(fn(int)) -> int", "fn(f): 1", "fn(fn(int)) -> int"),
        ("fn(int) -> fn(int)", "fn(n): log", "fn(int) -> fn(int)"),
        ("fn(()) -> ()", "fn(x): x", "fn(())"),
        ("fn(int) -> ()?", "fn(n): ?()", "fn(int) -> ()?"),
    ];
    let mut rows = Vec::new();
    for (ty, value, shown) in types {
        rows.push(out(
            format!("{ty} param"),
            format!("{head}fn f(x: {ty}) {{ print(1) }}\nf({value})\n"),
            if ty == "()!" { "0\n1\n" } else { "1\n" },
        ));
        rows.push(out(
            format!("{ty} field"),
            format!("{head}struct S {{\n    a: {ty}\n    b: int\n}}\nprint(S({value}, 2).b)\n"),
            if ty == "()!" { "0\n2\n" } else { "2\n" },
        ));
        rows.push(out(
            format!("{ty} return"),
            format!(
                "{head}fn f() -> {ty} {{\n    return {value}\n}}\nfn g() -> {ty}: f()\nprint(2)\n"
            ),
            "2\n",
        ));
        rows.push(err(
            format!("{ty} mismatch"),
            format!("{head}fn f(y: {ty}) {{\n    x: str = y\n    print(x)\n}}\n"),
            format!("cannot assign {shown} to"),
            7,
        ));
    }
    let hint = "write `(fn(int))?`";
    for ty in ["fn(int)?", "List[fn(int)?]", "fn(int) -> fn(int)?"] {
        rows.push(err(ty, format!("fn f(x: {ty}) {{ print(1) }}\n"), hint, 1));
    }
    for ty in ["fn(int)!", "fn(int)!str"] {
        rows.push(err(
            ty,
            format!("fn f(x: {ty}) {{ print(1) }}\n"),
            "write `(fn(int))!",
            1,
        ));
    }
    check("types", rows);
}

/// What a fn that returns `()` may do, and the body forms after a return type with no arrow.
#[test]
fn returns_and_bodies() {
    check(
        "returns",
        vec![
            out(
                "return (), undeclared",
                "fn f(n: int) {\n    if n > 0 { return () }\n    print(n)\n}\nf(0)\nf(1)\n",
                "0\n",
            ),
            out(
                "return (), declared",
                "fn f() -> () {\n    return ()\n}\nf()\n",
                "",
            ),
            out(
                "return a void call",
                "fn g() { print(1) }\nfn f() {\n    return g()\n}\nf()\n",
                "1\n",
            ),
            out(
                "bare return, declared",
                "fn f() -> () {\n    return\n}\nf()\n",
                "",
            ),
            out(
                "return () in a closure",
                "f := fn() { return () }\nf()\n",
                "",
            ),
            out(
                "a !E success",
                "fn a() -> !str { return }\nfn b() -> !str { return ?() }\nfn c() -> !str {}\nprint(a() == b(), b() == c(), b())\n",
                "true true ()\n",
            ),
            out(
                "a ()? value",
                "fn a() -> ()? { return ?() }\nfn b() -> ()? { return None }\nprint(a(), b())\n",
                "() None\n",
            ),
            err(
                "return 1, undeclared",
                "fn f() {\n    return 1\n}\n",
                "add '-> int' to 'f'",
                2,
            ),
            err(
                "return 1, declared",
                "fn f() -> () {\n    return 1\n}\n",
                "expected return type (), found int",
                2,
            ),
            err(
                "inline 1, declared",
                "fn f() -> (): 1\n",
                "expected return type (), found int",
                1,
            ),
            err(
                "?1 at !E",
                "fn f() -> !str {\n    return ?1\n}\n",
                "'?' value: expected (), found int",
                2,
            ),
            err(
                "() at !E",
                "fn f() -> !str {\n    return ()\n}\n",
                "write ?x",
                2,
            ),
            err(
                "a missing method prints no arrow",
                "protocol P {\n    fn m(self, n: int)\n}\nstruct S(P) {}\n",
                "P needs `fn m(self, n: int)`",
                4,
            ),
            out(
                "returns fn(int), block",
                "fn f() -> fn(int) {\n    return fn(n) { print(n) }\n}\nf()(1)\n",
                "1\n",
            ),
            out(
                "returns fn(int), colon",
                "fn f() -> fn(int): fn(n) { print(n) }\nf()(1)\n",
                "1\n",
            ),
            out(
                "closure returns fn(int)",
                "f := fn() -> fn(int): fn(n) { print(n) }\nf()(1)\n",
                "1\n",
            ),
            out(
                "takes fn(int)",
                "fn each(f: fn(int)) { f(1) }\neach(fn(n) { print(n) })\n",
                "1\n",
            ),
        ],
    );
}

/// `()` as a pattern: it matches every value of type `()`.
#[test]
fn a_unit_pattern_is_irrefutable() {
    check(
        "patterns",
        vec![
            out("alone", "match () {\n    (): print(1)\n}\n", "1\n"),
            out("block arm", "match () {\n    () { print(1) }\n}\n", "1\n"),
            out(
                "as a value",
                "v := match () {\n    (): 2\n}\nprint(v)\n",
                "2\n",
            ),
            out(
                "in a tuple",
                "match (1, ()) {\n    (n, ()): print(n)\n}\n",
                "1\n",
            ),
            out(
                "in a result",
                "fn f(b: bool) -> !str {\n    if b { return !\"e\" }\n}\nfor b in [false, true] {\n    match f(b) {\n        ?(): print(\"ok\")\n        !e: print(e)\n    }\n}\n",
                "ok\ne\n",
            ),
            out(
                "in a variant",
                "enum E {\n    A(())\n    B\n}\nmatch E.A(()) {\n    E.A(()): print(1)\n    E.B: print(2)\n}\n",
                "1\n",
            ),
            out(
                "with a guard",
                "match () {\n    () if false: print(1)\n    _: print(2)\n}\n",
                "2\n",
            ),
            out(
                "in an or-pattern",
                "match (1, ()) {\n    (1, ()) | (2, ()): print(1)\n    _: print(2)\n}\n",
                "1\n",
            ),
            out("a name", "match () {\n    x: print(x)\n}\n", "()\n"),
            out("a wildcard", "match () {\n    _: print(1)\n}\n", "1\n"),
            err(
                "over an int",
                "match 1 {\n    (): print(1)\n    _: print(2)\n}\n",
                "cannot match a value of type int",
                2,
            ),
            err(
                "a tuple pattern over ()",
                "match () {\n    (a, b): print(a)\n}\n",
                "cannot match a value of type ()",
                2,
            ),
            err(
                "a guard alone",
                "match () {\n    () if true: print(1)\n}\n",
                "`_` is not covered",
                1,
            ),
            err(
                "the witness of a result",
                "fn f() -> !str {}\nmatch f() {\n    !e: print(e)\n}\n",
                "`?_` is not covered",
                2,
            ),
        ],
    );
}

/// `None` is a value, not a type: at every position a type can stand, the parser says what to write
/// instead.
#[test]
fn none_is_no_type() {
    const RETURN: &str = "leave out `-> None`: a fn with no `->` returns `()`";
    const BANG: &str = "leave out `None`: write `!str`";
    const BARE_BANG: &str = "leave out `None`: write `!`";
    const ELSEWHERE: &str = "`None` is a value; the type is `()`";
    // (position, program with `@` for the type, line, is the type the result of a `->`)
    let positions = [
        ("fn", "fn f() -> @ {}\n", 1, true),
        ("inline fn", "fn f() -> @: print(1)\n", 1, true),
        ("nested fn", "fn f() {\n    fn g() -> @ {}\n}\n", 2, true),
        ("method", "struct S {\n    fn m(self) -> @ {}\n}\n", 2, true),
        (
            "static method",
            "enum E {\n    A\n    fn m() -> @ {}\n}\n",
            3,
            true,
        ),
        (
            "protocol method",
            "protocol P {\n    fn m(self) -> @\n}\n",
            2,
            true,
        ),
        (
            "extern fn",
            "extern \"libc.so.6\" {\n    fn srand(n: int) -> @\n}\n",
            2,
            true,
        ),
        ("test fn", "test fn t() -> @ {}\n", 1, true),
        ("closure", "f := fn() -> @ {}\n", 1, true),
        ("inline closure", "f := fn() -> @: print(1)\n", 1, true),
        ("fn type", "fn f(g: fn(int) -> @) {}\n", 1, true),
        ("fn type in a list", "x: List[fn() -> @] = []\n", 1, true),
        (
            "fn type in a call bracket",
            "c := Channel[fn() -> @](1)\n",
            1,
            true,
        ),
        ("let", "x: @ = f()\n", 1, false),
        ("const", "X: const @ = 1\n", 1, false),
        ("local let", "fn f() {\n    x: @ = 1\n}\n", 2, false),
        ("param", "fn f(a: int, x: @) {}\n", 1, false),
        ("param default", "fn f(x: @ = 1) {}\n", 1, false),
        ("variadic param", "fn f(...x: @) {}\n", 1, false),
        ("closure param", "f := fn(x: @): 1\n", 1, false),
        ("field", "struct S {\n    a: @\n}\n", 2, false),
        ("variant payload", "enum E {\n    A(int, @)\n}\n", 2, false),
        ("alias", "type A = @\n", 1, false),
        ("list", "x: List[@] = []\n", 1, false),
        ("map value", "x: Map[str, @] = {}\n", 1, false),
        ("tuple", "x: (int, @) = 1\n", 1, false),
        ("group", "x: (@) = 1\n", 1, false),
        ("group after an arrow", "fn f() -> (@) {}\n", 1, false),
        ("fn type param", "fn f(g: fn(@)) {}\n", 1, false),
        ("fn type label", "fn f(g: fn(n: @)) {}\n", 1, false),
        ("error side", "fn f() -> int!@ {}\n", 1, false),
        ("error side, prefix", "fn f() -> !@ {}\n", 1, false),
        (
            "bound argument",
            "fn f[T: Iterator[@]](x: T) {}\n",
            1,
            false,
        ),
        ("protocol list", "struct S(Iterator[@]) {}\n", 1, false),
        ("type call", "c := Channel[@](1)\n", 1, false),
        ("nested type call", "c := Channel[List[@]](1)\n", 1, false),
        ("tuple type call", "c := Channel[(int, @)](1)\n", 1, false),
        ("two arguments", "c := Map[str, @]()\n", 1, false),
        (
            "generic call",
            "fn id[T](x: T) -> T: x\nprint(id[@](1))\n",
            2,
            false,
        ),
        (
            "fn instantiation",
            "fn id[T](x: T) -> T: x\nf := id[@]\n",
            2,
            false,
        ),
        (
            "method call",
            "struct S {\n    fn m[T](self, x: T) -> T: x\n}\nprint(S().m[@](1))\n",
            4,
            false,
        ),
        (
            "optional call",
            "struct S {\n    fn m[T](self, x: T) -> T: x\n}\nu: S? = S()\nprint(u?.m[@](1))\n",
            5,
            false,
        ),
        (
            "static call",
            "struct S[T] {\n    fn m() -> int: 1\n}\nprint(S[@].m())\n",
            4,
            false,
        ),
        (
            "variant call",
            "enum E[T] {\n    A(T)\n}\nprint(E[@].A(1))\n",
            4,
            false,
        ),
    ];
    let mut rows = Vec::new();
    for (position, program, line, result) in positions {
        let plain = if result { RETURN } else { ELSEWHERE };
        for (ty, message) in [
            ("None", plain),
            ("None?", ELSEWHERE),
            ("None!str", BANG),
            ("None!", BARE_BANG),
        ] {
            rows.push(err(
                format!("{ty} / {position}"),
                program.replace('@', ty),
                message,
                line,
            ));
        }
    }
    // a value, where a subscript is an expression
    rows.push(out(
        "None as an index",
        "import Index from std.ops\nstruct F(Index[int?, fn(int) -> int]) {\n    fn index(self, k: int?) -> fn(int) -> int: fn(n): n + (k ?? 1)\n}\nfs := F()\nprint(fs[None](1))\ng := fs[None]\nprint(g(2))\n",
        "2\n3\n",
    ));
    check("none", rows);
}

/// A fn declared `-> never` leaves its caller at run time as the checker says.
#[test]
fn never_leaves_the_caller() {
    let die = "fn die(m: str) -> never { panic(m) }\nfn pick(n: int) -> int {\n    if n > 0 { return n }\n    die(\"no\")\n}\n";
    check(
        "never",
        vec![
            out(
                "pick",
                format!(
                    "{die}print(pick(1))\nmatch recover: pick(0) {{\n    ?v: print(v)\n    !e: print(e.error())\n}}\n"
                ),
                "1\nno\n",
            ),
            out(
                "a -> never fn in a -> int slot",
                format!(
                    "{die}fn run(f: fn(str) -> int) -> int! {{ return ?f(\"x\") }}\nr := recover: run(die)\nprint(r)\n"
                ),
                "!x\n",
            ),
            out(
                "os.exit",
                "import std.os\nfn f(o: int?) -> int {\n    v := o else { os.exit(0) }\n    return v\n}\nprint(f(?1))\nprint(f(None))\n",
                "1\n",
            ),
            err(
                "a reachable end",
                "fn bad() -> never {\n    print(1)\n}\n",
                "function 'bad' has return type never but can reach its end",
                2,
            ),
            err(
                "a value",
                "x: never = 1\n",
                "'never' is only a return type",
                1,
            ),
        ],
    );
}
