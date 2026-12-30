//! Nominal protocol conformance grid (plan Task 4).
//!
//! One generated program per cell of
//! `owner {struct, enum, gstruct, builtin}` x `listed {yes, no}` x
//! `protocol {user, Stringable, Eq, Iterable, Add, bundle alias, supertrait,
//! parameterized From[int], Error, marker}` x `use {bound [T: P], value x: P,
//! hook (print / == / for / +)}`.
//!
//! The expected verdict and output of every cell is written out literally in
//! `want` below; the test runs each program through the real `chezzi` binary and
//! compares. Before the nominal switch a user type satisfies a user/hook/Error
//! protocol structurally, so the "no list" cells that expect a rejection accept
//! (and a `print` hook runs the unlisted `str`), which is this test's failure.

use std::process::Command;

#[derive(Clone, Copy)]
enum Want {
    /// Runs clean and prints exactly this on stdout.
    Ok(&'static str),
    /// Fails (at check or run) with this text somewhere in its output.
    Err(&'static str),
}

fn chezzi(src: &str, tag: &str) -> (bool, String, String) {
    let dir = std::env::temp_dir().join(format!("chezzi-nominal-grid-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.chz"));
    std::fs::write(&path, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("run chezzi");
    let _ = std::fs::remove_file(&path);
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let text = format!("{stdout}{}", String::from_utf8_lossy(&out.stderr));
    (out.status.success(), stdout, text)
}

fn run_cell(bad: &mut Vec<String>, tag: &str, src: &str, want: Want) {
    let (ok, stdout, text) = chezzi(src, tag);
    match want {
        Want::Ok(want) if !ok || stdout != want => {
            bad.push(format!(
                "[{tag}] want Ok({want:?}), got ok={ok} stdout={stdout:?}\n{text}\n--- src ---\n{src}"
            ));
        }
        Want::Err(needle) if ok || !text.contains(needle) => {
            bad.push(format!(
                "[{tag}] want Err containing {needle:?}, got ok={ok}\n{text}\n--- src ---\n{src}"
            ));
        }
        Want::Ok(_) | Want::Err(_) => {}
    }
}

const OWNERS: [&str; 3] = ["struct", "enum", "gstruct"];

/// The owner declaration with an optional protocol list and its methods.
fn owner(kind: &str, list: Option<&str>, methods: &str) -> String {
    let list = list.map(|p| format!("({p})")).unwrap_or_default();
    match kind {
        "struct" => format!("struct X{list} {{\n    v: int\n{methods}}}\n"),
        "enum" => format!("enum X{list} {{\n    A(int)\n{methods}}}\n"),
        "gstruct" => format!("struct X[T]{list} {{\n    v: T\n{methods}}}\n"),
        other => panic!("no owner {other}"),
    }
}

/// The value the cell binds to `x` (`y` is the same shape with `2`).
fn value(kind: &str) -> &'static str {
    match kind {
        "struct" | "gstruct" => "X(1)",
        "enum" => "X.A(1)",
        other => panic!("no value {other}"),
    }
}

/// The default display of the value (no hook).
fn default_display(kind: &str) -> &'static str {
    match kind {
        "struct" | "gstruct" => "X(v=1)\n",
        "enum" => "A(1)\n",
        other => panic!("no display {other}"),
    }
}

/// The field name-free value `y` (same shape, a different payload for `Eq`).
fn value_two(kind: &str) -> &'static str {
    match kind {
        "struct" | "gstruct" => "X(2)",
        "enum" => "X.A(2)",
        other => panic!("no value {other}"),
    }
}

fn bindings(kind: &str) -> String {
    format!("x := {}\ny := {}\n", value(kind), value_two(kind))
}

/// The three uses of one protocol: a `[T: P]` bound, a value slot `x: P`, and a
/// hook program.
fn bound_use(import: &str, decl: &str, proto: &str, value: &str) -> String {
    format!("{import}{decl}fn f[T: {proto}](v: T) {{}}\nf({value})\n")
}

fn value_use(import: &str, decl: &str, proto: &str, value: &str) -> String {
    format!("{import}{decl}fn g(v: {proto}) {{}}\ng({value})\n")
}

fn hook_use(import: &str, decl: &str, bind: &str, hook: &str) -> String {
    format!("{import}{decl}{bind}{hook}")
}

const STRINGABLE_METHOD: &str = "    fn str(self) -> str {\n        return \"HOOK\"\n    }\n";
const EQ_METHOD: &str = "    fn eq(self, other: Self) -> bool {\n        print(\"EQHOOK\")\n        return true\n    }\n";
const ITER_METHOD: &str =
    "    fn iter(self) -> Iterator[int] {\n        return [7].iter()\n    }\n";
const ADD_METHOD: &str = "    fn add(self, other: Self) -> Self {\n        return self\n    }\n";
const SHAPE_METHOD: &str = "    fn area(self) -> float {\n        return 1.0\n    }\n";

#[test]
fn user_protocol_is_satisfied_only_when_listed() {
    let mut bad = Vec::new();
    let protos = "protocol Shape {\n    fn area(self) -> float\n}\n";
    for kind in OWNERS {
        for listed in [true, false] {
            let list = listed.then_some("Shape");
            let decl = owner(kind, list, SHAPE_METHOD);
            let tag = format!("user_{kind}_listed{listed}");
            let want_bound = if listed {
                Want::Ok("")
            } else {
                Want::Err("does not satisfy Shape")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_bound"),
                &bound_use(protos, &decl, "Shape", value(kind)),
                want_bound,
            );
            run_cell(
                &mut bad,
                &format!("{tag}_value"),
                &value_use(protos, &decl, "Shape", value(kind)),
                want_bound,
            );
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn stringable_needs_the_list_and_the_hook_needs_it_too() {
    let mut bad = Vec::new();
    let import = "import Stringable from std.string\n";
    for kind in OWNERS {
        for listed in [true, false] {
            let list = listed.then_some("Stringable");
            let decl = owner(kind, list, STRINGABLE_METHOD);
            let tag = format!("stringable_{kind}_listed{listed}");
            let want_bound = if listed {
                Want::Ok("")
            } else {
                Want::Err("does not satisfy Stringable")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_bound"),
                &bound_use(import, &decl, "Stringable", value(kind)),
                want_bound,
            );
            run_cell(
                &mut bad,
                &format!("{tag}_value"),
                &value_use(import, &decl, "Stringable", value(kind)),
                want_bound,
            );
            // `print` shows every value, by the hook only when the type lists the protocol.
            let want_hook = if listed {
                "HOOK\n"
            } else {
                default_display(kind)
            };
            run_cell(
                &mut bad,
                &format!("{tag}_print"),
                &hook_use(import, &decl, &bindings(kind), "print(x)\n"),
                Want::Ok(want_hook),
            );
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn eq_needs_the_list_and_the_hook_needs_it_too() {
    let mut bad = Vec::new();
    let import = "import Eq from std.cmp\n";
    for kind in OWNERS {
        for listed in [true, false] {
            let list = listed.then_some("Eq");
            let decl = owner(kind, list, EQ_METHOD);
            let tag = format!("eq_{kind}_listed{listed}");
            let want_bound = if listed {
                Want::Ok("")
            } else {
                Want::Err("does not satisfy Eq")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_bound"),
                &bound_use(import, &decl, "Eq", value(kind)),
                want_bound,
            );
            run_cell(
                &mut bad,
                &format!("{tag}_value"),
                &value_use(import, &decl, "Eq", value(kind)),
                want_bound,
            );
            // `x` and `y` carry different fields; the `eq` of a listing type prints and answers true.
            let want_hook = if listed {
                Want::Ok("EQHOOK\ntrue\n")
            } else {
                Want::Err("does not list Eq")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_eq"),
                &hook_use(import, &decl, &bindings(kind), "print(x == y)\n"),
                want_hook,
            );
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn iterable_needs_the_list_and_the_hook_needs_it_too() {
    let mut bad = Vec::new();
    let import = "import Iterable, Iterator from std.iter\n";
    for kind in OWNERS {
        for listed in [true, false] {
            let list = listed.then_some("Iterable[int]");
            let decl = owner(kind, list, ITER_METHOD);
            let tag = format!("iterable_{kind}_listed{listed}");
            let want_bound = if listed {
                Want::Ok("")
            } else {
                Want::Err("does not satisfy Iterable")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_bound"),
                &bound_use(import, &decl, "Iterable[int]", value(kind)),
                want_bound,
            );
            run_cell(
                &mut bad,
                &format!("{tag}_value"),
                &value_use(import, &decl, "Iterable[int]", value(kind)),
                want_bound,
            );
            let want_hook = if listed {
                Want::Ok("7\n")
            } else {
                Want::Err("iter")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_for"),
                &hook_use(
                    import,
                    &decl,
                    &bindings(kind),
                    "for q in x {\n    print(q)\n}\n",
                ),
                want_hook,
            );
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn add_needs_the_list_and_the_operator_needs_it_too() {
    let mut bad = Vec::new();
    let import = "import Add from std.ops\n";
    for kind in OWNERS {
        for listed in [true, false] {
            let list = listed.then_some("Add");
            let decl = owner(kind, list, ADD_METHOD);
            let tag = format!("add_{kind}_listed{listed}");
            let want_bound = if listed {
                Want::Ok("")
            } else {
                Want::Err("does not satisfy Add")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_bound"),
                &bound_use(import, &decl, "Add", value(kind)),
                want_bound,
            );
            run_cell(
                &mut bad,
                &format!("{tag}_value"),
                &value_use(import, &decl, "Add", value(kind)),
                want_bound,
            );
            let want_hook = if listed {
                Want::Ok(default_display(kind))
            } else {
                Want::Err("cannot apply +")
            };
            run_cell(
                &mut bad,
                &format!("{tag}_plus"),
                &hook_use(import, &decl, &bindings(kind), "print(x + y)\n"),
                want_hook,
            );
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn builtins_meet_std_protocols_but_never_a_user_one() {
    let mut bad = Vec::new();
    let list = "[1, 2]";
    // A user protocol: a built-in never matches it, however many methods it has.
    let shape = "protocol Shape {\n    fn area(self) -> float\n}\n";
    run_cell(
        &mut bad,
        "builtin_user_bound",
        &format!("{shape}fn f[T: Shape](v: T) {{}}\nf({list})\n"),
        Want::Err("does not satisfy Shape"),
    );
    run_cell(
        &mut bad,
        "builtin_user_value",
        &format!("{shape}fn g(v: Shape) {{}}\ng({list})\n"),
        Want::Err("does not satisfy Shape"),
    );
    // The std protocols the built-in's declaration lists.
    for (tag, import, proto, bound_want, value_want, hook, hook_want) in [
        (
            "stringable",
            "import Stringable from std.string\n",
            "Stringable",
            Want::Ok(""),
            Want::Ok(""),
            "print({x})\n",
            Want::Ok("[1, 2]\n"),
        ),
        (
            "eq",
            "import Eq from std.cmp\n",
            "Eq",
            Want::Ok(""),
            Want::Ok(""),
            "print({x} == {x})\n",
            Want::Ok("true\n"),
        ),
        (
            "iterable",
            "import Iterable from std.iter\n",
            "Iterable[int]",
            Want::Ok(""),
            Want::Ok(""),
            "for q in {x} {\n    print(q)\n}\n",
            Want::Ok("1\n2\n"),
        ),
        (
            "add",
            "import Add from std.ops\n",
            "Add",
            Want::Ok(""),
            Want::Ok(""),
            "print({x} + {x})\n",
            Want::Ok("[1, 2, 1, 2]\n"),
        ),
    ] {
        let tag = format!("builtin_{tag}");
        let bound_src = format!("{import}fn f[T: {proto}](v: T) {{}}\nf({list})\n");
        run_cell(&mut bad, &format!("{tag}_bound"), &bound_src, bound_want);
        let value_src = format!("{import}fn g(v: {proto}) {{}}\ng({list})\n");
        run_cell(&mut bad, &format!("{tag}_value"), &value_src, value_want);
        let hook_src = format!("{import}{}", hook.replace("{x}", list));
        run_cell(&mut bad, &format!("{tag}_hook"), &hook_src, hook_want);
    }
    // A marker is not a built-in's protocol either.
    run_cell(
        &mut bad,
        "builtin_marker",
        &format!("protocol Marker {{}}\nfn f[T: Marker](v: T) {{}}\nf({list})\n"),
        Want::Err("does not satisfy Marker"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_bundle_alias_is_satisfied_by_its_parts_and_never_listed() {
    let mut bad = Vec::new();
    let imports = "import Add, Sub, Mul, Div, Arithmetic from std.ops\n";
    let methods = "    fn add(self, other: Self) -> Self {\n        return self\n    }\n\
                   \x20   fn sub(self, other: Self) -> Self {\n        return self\n    }\n\
                   \x20   fn mul(self, other: Self) -> Self {\n        return self\n    }\n\
                   \x20   fn div(self, other: Self) -> Self {\n        return self\n    }\n";
    let parts = owner("struct", Some("Add, Sub, Mul, Div"), methods);
    run_cell(
        &mut bad,
        "bundle_parts_bound",
        &format!(
            "{imports}{parts}fn twice[T: Arithmetic](v: T) {{\n    print(\"ok\")\n}}\ntwice(X(1))\n"
        ),
        Want::Ok("ok\n"),
    );
    run_cell(
        &mut bad,
        "bundle_parts_value",
        &format!("{imports}{parts}fn take(v: Arithmetic) {{\n    print(\"ok\")\n}}\ntake(X(1))\n"),
        Want::Ok("ok\n"),
    );
    // A type that has every method but lists none does not meet the bundle.
    let none = owner("struct", None, methods);
    run_cell(
        &mut bad,
        "bundle_none",
        &format!("{imports}{none}fn twice[T: Arithmetic](v: T) {{}}\ntwice(X(1))\n"),
        Want::Err("does not satisfy"),
    );
    // Listing an alias is a declaration error.
    run_cell(
        &mut bad,
        "bundle_listed",
        &format!("{imports}struct W(Arithmetic) {{\n    n: int\n}}\n"),
        Want::Err("is a bundle"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn listing_a_child_needs_its_parent_listed_too() {
    let mut bad = Vec::new();
    let protos = "protocol Named {\n    fn name(self) -> str\n}\n\
                  protocol Greeter(Named) {\n    fn greet(self) -> str\n}\n";
    let both = format!(
        "{protos}struct G(Named, Greeter) {{\n    n: str\n\
         \x20   fn name(self) -> str {{\n        return self.n\n    }}\n\
         \x20   fn greet(self) -> str {{\n        return \"hi \" + self.name()\n    }}\n}}\n"
    );
    run_cell(
        &mut bad,
        "supertrait_both_bound",
        &format!("{both}fn hello(g: Greeter) {{\n    print(g.greet())\n}}\nhello(G(\"ada\"))\n"),
        Want::Ok("hi ada\n"),
    );
    run_cell(
        &mut bad,
        "supertrait_both_value",
        &format!("{both}fn take(g: Greeter) {{}}\ntake(G(\"ada\"))\n"),
        Want::Ok(""),
    );
    // Only the child: the declaration error names the missing parent.
    run_cell(
        &mut bad,
        "supertrait_child_only",
        &format!(
            "{protos}struct G(Greeter) {{\n    n: str\n\
             \x20   fn greet(self) -> str {{\n        return \"hi\"\n    }}\n}}\n"
        ),
        Want::Err("Greeter, which needs Named"),
    );
    // Only the parent: not the child.
    let named_only = format!(
        "{protos}struct V(Named) {{\n    n: str\n\
         \x20   fn name(self) -> str {{\n        return self.n\n    }}\n}}\n"
    );
    run_cell(
        &mut bad,
        "supertrait_parent_only",
        &format!("{named_only}fn hello(g: Greeter) {{}}\nhello(V(\"ada\"))\n"),
        Want::Err("does not satisfy Greeter"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn from_overloads_are_keyed_by_the_declared_list() {
    let mut bad = Vec::new();
    let import = "import From from std.convert\n";
    let listed = "struct Rat(From[int]) {\n    n: int\n\
                  \x20   fn from(x: int) -> Rat {\n        return Rat(x)\n    }\n}\n";
    // `From` has a static requirement, so it is a bound only, never a value type.
    run_cell(
        &mut bad,
        "from_listed_bound",
        &format!(
            "{import}{listed}fn make[T: From[int]](x: T) {{\n    print(\"ok\")\n}}\nmake(Rat(1))\n"
        ),
        Want::Ok("ok\n"),
    );
    run_cell(
        &mut bad,
        "from_listed_direct",
        &format!("{import}{listed}print(Rat.from(3).n)\n"),
        Want::Ok("3\n"),
    );
    let unlisted = "struct Rat2 {\n    n: int\n\
                    \x20   fn from(x: int) -> Rat2 {\n        return Rat2(x)\n    }\n}\n";
    run_cell(
        &mut bad,
        "from_unlisted_bound",
        &format!(
            "{import}{unlisted}fn make[T: From[int]](x: T) {{\n    print(\"ok\")\n}}\nmake(Rat2(1))\n"
        ),
        Want::Err("does not satisfy From"),
    );
    // The direct call is an ordinary method, whatever the list says.
    run_cell(
        &mut bad,
        "from_unlisted_direct",
        &format!("{import}{unlisted}print(Rat2.from(3).n)\n"),
        Want::Ok("3\n"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn an_error_type_must_list_error_but_str_already_does() {
    let mut bad = Vec::new();
    let method = "    fn error(self) -> str {\n        return \"err\"\n    }\n";
    let listed = format!("struct E(Error) {{\n    n: int\n{method}}}\n");
    run_cell(
        &mut bad,
        "error_listed",
        &format!("{listed}fn f() -> int!E {{\n    return ?1\n}}\nprint(f())\n"),
        Want::Ok("1\n"),
    );
    let unlisted = format!("struct E2 {{\n    n: int\n{method}}}\n");
    run_cell(
        &mut bad,
        "error_unlisted",
        &format!("{unlisted}fn f() -> int!E2 {{\n    return ?1\n}}\n"),
        Want::Err("does not satisfy Error"),
    );
    run_cell(
        &mut bad,
        "error_str",
        "fn g() -> int! {\n    return !\"bad\"\n}\nfn h() -> int! {\n    return ?1\n}\nprint(h())\n",
        Want::Ok("1\n"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_marker_must_be_listed() {
    let mut bad = Vec::new();
    let protos = "protocol Marker {}\n";
    for listed in [true, false] {
        let list = listed.then_some("Marker");
        let decl = owner("struct", list, "");
        let tag = format!("marker_listed{listed}");
        let want = if listed {
            Want::Ok("")
        } else {
            Want::Err("does not satisfy Marker")
        };
        run_cell(
            &mut bad,
            &format!("{tag}_bound"),
            &format!("{protos}{decl}fn f[T: Marker](v: T) {{}}\nf(X(1))\n"),
            want,
        );
        run_cell(
            &mut bad,
            &format!("{tag}_value"),
            &format!("{protos}{decl}fn g(v: Marker) {{}}\ng(X(1))\n"),
            want,
        );
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// A field-backed `native struct` (`Match`, `FileInfo`) is a built-in, and `ProcResult` a std struct, but
/// has no `iter`/`next`: it must not fall to the coarse `RecvKind::Struct` hand rows that grant
/// `Iterable`/`Iterator`. Each value is produced by its native constructor; `check` only (nothing
/// runs), and the bound must reject.
#[test]
fn a_field_backed_native_struct_is_not_iterable() {
    let mut bad = Vec::new();
    // (tag, the imports, a statement yielding the value as `v`)
    let producers = [
        (
            "match",
            "import std.regex\n",
            "ms := regex.find_all(\"a\", \"a\")?\n    v := ms[0]\n",
        ),
        ("fileinfo", "import std.fs\n", "v := fs.stat(\".\")?\n"),
        (
            "procresult",
            "import std.process\n",
            "v := process.run(\"true\")?\n",
        ),
    ];
    for (tag, import, body) in producers {
        for proto in ["Iterable[int]", "Iterator[int]"] {
            let op = if proto.starts_with("Iterable") {
                "Iterable"
            } else {
                "Iterator"
            };
            let src = format!(
                "import {op} from std.iter\n{import}fn first[S: {proto}](x: S) -> int {{\n    for q in x {{\n        return q\n    }}\n    return 0\n}}\nfn probe() -> int! {{\n    {body}    return first(v)\n}}\n"
            );
            let needle = if op == "Iterable" {
                "does not satisfy Iterable"
            } else {
                "does not satisfy Iterator"
            };
            run_cell(
                &mut bad,
                &format!("native_{tag}_{op}"),
                &src,
                Want::Err(needle),
            );
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// A protocol VALUE satisfies another protocol only when its own protocol provides it (an embed),
/// never by accidentally having a same-shaped method.
#[test]
fn a_protocol_value_witnesses_a_shape_only_by_embedding_it() {
    let mut bad = Vec::new();
    let same_shape = "protocol Shape {\n    fn area(self) -> float\n}\nprotocol A {\n    fn area(self) -> float\n}\nfn g(a: A) -> Shape {\n    return a\n}\n";
    run_cell(
        &mut bad,
        "protocol_same_shape",
        same_shape,
        Want::Err("type A does not satisfy Shape (A does not list it)"),
    );
    let embedded = "protocol Shape {\n    fn area(self) -> float\n}\nprotocol A(Shape) {\n    fn tag(self) -> int\n}\nfn g(a: A) -> Shape {\n    return a\n}\nprint(\"ok\")\n";
    run_cell(&mut bad, "protocol_embed", embedded, Want::Ok("ok\n"));
    let args_mismatch =
        "protocol A[T] {\n    fn get(self) -> T\n}\nfn g(a: A[int]) -> A[str] {\n    return a\n}\n";
    run_cell(
        &mut bad,
        "protocol_arg_mismatch",
        args_mismatch,
        Want::Err("type A[int] does not satisfy A[str]"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// A field-backed native struct is a struct: `Eq`/`Stringable` are free with nothing listed, as
/// for a user struct. Its empty list must not revoke the hand row that the runtime's structural
/// `==` backs.
#[test]
fn a_field_backed_native_struct_is_free_eq() {
    let mut bad = Vec::new();
    let src = "import Match from std.regex\nimport Eq from std.cmp\nfn eqg[T: Eq](x: T) -> bool {\n    return x == x\n}\nfn f(m: Match) -> bool {\n    return eqg(m)\n}\n";
    run_cell(&mut bad, "native_struct_free_eq", src, Want::Ok(""));
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// `Channel[T]` compares by identity, like `Shared[T]`: it is `Eq` without `T: Eq`. Only the
/// element-derived `Eq` walk (`List`, `Set`, `Map`, tuple, `T?`, `T!E`) needs the element.
#[test]
fn a_channel_is_eq_without_its_element_being_eq() {
    let mut bad = Vec::new();
    let src = "import Eq from std.cmp\nimport Shared from std.concurrency\nfn eqg[C: Eq](c: C) -> bool {\n    return true\n}\nfn f[T](ch: Channel[T], sh: Shared[T]) -> bool {\n    return eqg(ch) and eqg(sh)\n}\n";
    run_cell(&mut bad, "channel_eq", src, Want::Ok(""));
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}
