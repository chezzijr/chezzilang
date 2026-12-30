//! Checker tests: the fix-it a plain value gets where a carrier is expected (no implicit wrap).

use super::*;

/// The messages `src` reports, in order.
fn messages(src: &str) -> Vec<String> {
    check_src(src).into_iter().map(|e| e.message).collect()
}

/// A plain value at a carrier slot names `?x` (`??x` for a `T??`), at every kind of slot; a
/// `?x` at a `!E` slot says the function succeeds with a bare `return`.
#[test]
fn plain_value_at_carrier_slot_names_the_fix() {
    let fix = " — write ?x (a plain value is never wrapped on its own)";
    let fix2 = " — write ??x (a plain value is never wrapped on its own)";
    let cases: &[(&str, String)] = &[
        (
            "fn f() -> int? {\n    return 5\n}\nprint(f())\n",
            format!("expected return type int?, found int{fix}"),
        ),
        (
            "x: int!str = 5\nprint(x)\n",
            format!("cannot assign int to variable of type int!str{fix}"),
        ),
        (
            "fn g(x: int?) {\n    print(x)\n}\ng(5)\n",
            format!("argument 1 of 'g': expected int?, found int{fix}"),
        ),
        (
            "xs: List[int?] = [None, 7]\nprint(xs)\n",
            format!("list element: expected int?, found int{fix}"),
        ),
        (
            "x: int?? = 5\nprint(x)\n",
            format!("cannot assign int to variable of type int??{fix2}"),
        ),
        (
            "x: int?? = ?5\nprint(x)\n",
            format!("'?' value: expected int?, found int{fix}"),
        ),
        (
            "c := true\nx: int? = if c: 5 else: None\nprint(x)\n",
            "branches have incompatible types: int and None — write ?x for the plain int (a plain \
             value is never wrapped on its own)"
                .to_string(),
        ),
        (
            "y: int? = None\nxs := [y, 7]\nprint(xs)\n",
            "list elements differ: int? vs int — write ?x for the plain int (a plain value is \
             never wrapped on its own)"
                .to_string(),
        ),
        (
            "fn s() -> !str {\n    return ?None\n}\nprint(s())\n",
            "'?' value: expected (), found None: a !E function succeeds with a bare `return`"
                .to_string(),
        ),
        (
            "fn f[T](a: T, x: T? = None) {\n    print(a)\n}\nf(\"s\", 2)\n",
            "argument to 'f' has type int, expected str?".to_string(),
        ),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(src, want)| {
            let got = messages(src);
            (got != [want.clone()]).then(|| format!("{src}\n  want: {want:?}\n  got:  {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The fix-it at the slots whose message has its own shape: a collection mutator's argument (the
/// collection hint stays), a set element, a closure whose body is the plain value at a `T?` return
/// (generic and non-generic callee), and an overloaded `from` where one overload takes `?3`. A
/// nested mismatch, which a `?` on the whole value does not fix, names no fix-it.
#[test]
fn plain_value_names_the_fix_at_every_message_shape() {
    let fix = " — write ?x (a plain value is never wrapped on its own)";
    let o2 = "import From from std.convert\nstruct O2(From[int?], From[str]) {\n    n: int\n    fn from(x: int?) -> O2 {\n        return O2(x ?? -1)\n    }\n    \
              fn from(x: str) -> O2 {\n        return O2(x.len())\n    }\n}\n";
    let clo = "struct Box[T] {\n    v: T\n}\nfn upd[T](b: Box[T], f: fn(T) -> T) {\n    b.v = f(b.v)\n}\n\
               fn take(f: fn(int?) -> int?) {\n    print(f(None))\n}\nfn h(x: int?) -> int {\n    \
               return 1\n}\n";
    let cases: &[(String, String)] = &[
        (
            "xs: List[int?] = []\nxs.push(7)\nprint(xs)\n".to_string(),
            format!(
                "argument 1 of 'push': expected int?, found int (the collection's element type is \
                 int?, fixed where the binding is declared; annotate the binding, e.g. \
                 `List[<protocol>] = []`, for a mixed/protocol collection){fix}"
            ),
        ),
        (
            "t: Set[int?] = {7}\nprint(t)\n".to_string(),
            format!("set element: expected int?, found int{fix}"),
        ),
        (
            format!("{clo}b: Box[int?] = Box(None)\nupd(b, fn(x): 7)\n"),
            format!("closure argument to 'upd' returns int, expected int?{fix}"),
        ),
        (
            format!("{clo}take(fn(x): 7)\n"),
            format!("argument 1 of 'take': expected fn(int?) -> int?, found fn(int?) -> int{fix}"),
        ),
        (
            format!("{o2}print(O2.from(3))\n"),
            format!("type O2 has no from for int (it has: int?, str){fix}"),
        ),
        // Nested mismatches: no fix-it.
        (
            format!("{clo}take(h)\n"),
            "argument 1 of 'take': expected fn(int?) -> int?, found fn(int?) -> int".to_string(),
        ),
        (
            "struct B[T] {\n    v: T\n}\nb: B[int?] = B(1)\nprint(b.v)\n".to_string(),
            "cannot assign B[int] to variable of type B[int?]".to_string(),
        ),
        (
            "t: (int?, int) = (1, 2)\nprint(t)\n".to_string(),
            "cannot assign (int, int) to variable of type (int?, int)".to_string(),
        ),
        (
            "xs := [1]\nys: List[int?] = xs\nprint(ys)\n".to_string(),
            "cannot assign List[int] to variable of type List[int?]".to_string(),
        ),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(src, want)| {
            let got = messages(src);
            (!got.contains(want)).then(|| format!("{src}\n  want: {want:?}\n  got:  {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A closure with no written return at a fn-typed slot names `?x` at a binding and an assignment,
/// not only at an argument: one note (`Checker::value_note`), three callers.
#[test]
fn a_plain_closure_at_a_fn_slot_names_the_fix_at_a_binding_and_an_assignment() {
    let fix = " — write ?x (a plain value is never wrapped on its own)";
    let cases: &[(&str, String)] = &[
        (
            "g: fn(int?) -> int? = fn(x): 3\n",
            format!("cannot assign fn(int?) -> int to variable of type fn(int?) -> int?{fix}"),
        ),
        (
            "g: fn(int?) -> int? = fn(x): ?3\ng = fn(x): 3\n",
            format!("cannot assign fn(int?) -> int to fn(int?) -> int?{fix}"),
        ),
        // A wrong PARAMETER list is not a return wrap: no `?x` note (a `?3` would not fix it).
        (
            "g: fn(int) -> int? = fn(s: str): 3\n",
            "cannot assign fn(str) -> int to variable of type fn(int) -> int?".to_string(),
        ),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(src, want)| {
            let got = messages(src);
            (got != [want.clone()]).then(|| format!("{src}\n  want: {want:?}\n  got:  {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A plain value at a defaulted `T?` parameter is rejected like every other carrier slot: the
/// optional-parameter wrap is gone. `?x` and the default still work.
#[test]
fn plain_int_at_an_optional_parameter_is_rejected() {
    let got = messages("fn f(t: int? = None) {\n    print(t)\n}\nf(5)\n");
    assert_eq!(
        got,
        [
            "argument 1 of 'f': expected int?, found int — write ?x (a plain value is never wrapped on its own)"
        ]
    );
    assert!(messages("fn f(t: int? = None) {\n    print(t)\n}\nf(?5)\nf()\n").is_empty());
}

/// A wrong-typed provider default reports once, at the parameter's default (the decl-site check),
/// never again as the synthesized provider's return.
#[test]
fn a_wrong_provider_default_reports_once() {
    let fix = " — write ?x (a plain value is never wrapped on its own)";
    let cases: &[(&str, String)] = &[
        (
            "fn g() -> int {\n    return 1\n}\nfn f(x: int? = g()) {\n    print(x)\n}\nf()\n",
            format!("default value for parameter 'x': expected int?, found int{fix}"),
        ),
        (
            "fn h() -> str {\n    return \"s\"\n}\nfn f(x: int = h()) {\n    print(x)\n}\nf()\n",
            "default value for parameter 'x': expected int, found str".to_string(),
        ),
    ];
    let wrong: Vec<String> = cases
        .iter()
        .filter_map(|(src, want)| {
            let got: Vec<String> = check_desugared(src)
                .into_iter()
                .map(|e| e.message)
                .collect();
            (got != [want.clone()]).then(|| format!("{src}\n  want: {want:?}\n  got:  {got:?}"))
        })
        .collect();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A closure's body stands at the slot's return, so the `?x` note reaches it at EVERY slot that
/// takes a value, not only at an argument, a typed binding and an assignment.
#[test]
fn a_closure_body_gets_the_wrap_note_at_every_slot() {
    let f = "fn(int?) -> int?";
    for src in [
        format!("fn g() -> {f}: fn(x): 3\n"),
        format!("fn g() -> {f} {{\n    return fn(x): 3\n}}\n"),
        format!("struct S {{\n    cb: {f} = fn(x): 3\n}}\n"),
        format!("fn g(cb: {f} = fn(x): 3) {{}}\n"),
        format!("xs: List[{f}] = [fn(x): 3]\n"),
        format!("m: Map[str, {f}] = {{\"a\": fn(x): 3}}\n"),
        format!(
            "import Iterator from std.iter\nfn g() -> Iterator[{f}] {{\n    yield fn(x): 3\n}}\n"
        ),
        format!("cb: {f} = fn(x): 3\n"),
        format!("xs: List[{f}] = []\nxs.push(fn(x): 3)\n"),
    ] {
        let errs = messages(&src);
        assert!(errs.iter().any(|e| e.contains("write ?x")), "{src}{errs:?}");
    }
}

/// `f([1])` at `List[T]?` needs a `?`, whether or not another argument has solved `T`. A list at
/// `int?` is a wrong shape, which no `?` fixes.
#[test]
fn a_plain_value_at_an_unsolved_optional_slot_gets_the_wrap_note() {
    let f = "fn f[T](xs: List[T]? = None) {}\n";
    let g = "fn g[T](a: T, x: T? = None) {}\n";
    for (src, note) in [
        (format!("{f}f([1])\n"), true),
        (format!("{f}f([])\n"), true),
        (format!("{f}f[int]([])\n"), true),
        (format!("{f}f(1)\n"), false),
        (format!("{g}g(1, [])\n"), false),
        // `?` would not fix these: one `T` cannot be int and str, and the closure gives a str.
        ("fn p[T](p: (T, T)?) {}\np((1, \"a\"))\n".to_string(), false),
        ("fn p[T](p: (T, T)?) {}\np((1, 2))\n".to_string(), true),
        (
            "fn c[T](cb: (fn(T) -> int)?) {}\nc(fn(x: int): \"s\")\n".to_string(),
            false,
        ),
        // The caller's own `T` is a fixed type: a `List[int]` is no `List[U]?`.
        (
            format!(
                "fn h[T](a: List[T]?) {{}}\nfn k[U](u: U, xs: List[int]) {{\n    h[U](xs)\n}}\n"
            ),
            false,
        ),
    ] {
        let errs = messages(&src);
        assert_eq!(errs.len(), 1, "{src}{errs:?}");
        assert_eq!(errs[0].contains("write ?x"), note, "{src}{errs:?}");
    }
}
