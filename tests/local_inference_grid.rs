//! Local type inference: an unannotated local binding may keep open type slots across statements;
//! later uses unify them through `Ty::Var` until the binding's scope ends. Covers Acceptance 1-8:
//! the AoC bucket shape, list/map/set element inference, conflicts, scope-end errors, unbound-use
//! errors, module-global rejection, and closure capture. Error cells count exact JSON diagnostics.

#[path = "support/tmp_dir.rs"]
mod tmp_dir;

use std::path::Path;
use std::process::{Command, Output};
use tmp_dir::TmpDir;

fn check(path: &Path, json: bool) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chezzi"));
    cmd.arg("check").arg(path);
    if json {
        cmd.arg("--errors=json");
    }
    cmd.output().expect("spawn chezzi check")
}

fn run(path: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("run")
        .arg(path)
        .output()
        .expect("spawn chezzi run")
}

fn write_check_ok(t: &TmpDir, name: &str, src: &str) {
    let p = t.write(name, src);
    let out = check(&p, false);
    assert!(
        out.status.success(),
        "expected check ok for {name}:\n{}\n{}\n{src}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        String::from_utf8_lossy(&out.stdout).trim() == "ok: no type errors",
        "stdout: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

fn write_run_prints(t: &TmpDir, name: &str, src: &str, want: &str) {
    let p = t.write(name, src);
    let out = run(&p);
    assert!(
        out.status.success(),
        "expected run ok for {name}:\n{}\n{}\n{src}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim_end(),
        want,
        "run output for {name}"
    );
}

/// Errors from `--errors=json`: count, and the `(line, message)` pairs as raw JSON text checks.
fn errors_json(path: &Path) -> (String, usize) {
    let out = check(path, true);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    let text = text.trim().to_string();
    let count = text.matches("\"severity\":\"error\"").count();
    (text, count)
}

#[test]
fn acceptance_1_aoc_bucket_shape() {
    let t = TmpDir::new();
    let src = "fn main() {
    rows := 2
    cols := 2
    i := 0
    buckets := [[] for _ in 0..(rows + cols - 1)]
    for r0, c0 in buckets[i] {
        print(r0, c0)
    }
    buckets[i].push((3, 4))
    print(buckets[i].len())
}
main()
";
    write_check_ok(&t, "aoc.chz", src);
    write_run_prints(&t, "aoc_run.chz", src, "1");
}

#[test]
fn acceptance_2_list_push_twice() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    xs.push(1)
    xs.push(2)
    print(xs)
}
f()
";
    write_check_ok(&t, "list.chz", src);
    write_run_prints(&t, "list_run.chz", src, "[1, 2]");
}

#[test]
fn acceptance_3_alias_map_set() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    ys := [xs]
    ys[0].push(1)
    m := {}
    m[\"a\"] = 2
    s := Set()
    s.insert(3)
    print(xs.len(), m[\"a\"], s.len())
}
f()
";
    write_check_ok(&t, "alias.chz", src);
    write_run_prints(&t, "alias_run.chz", src, "1 2 1");
}

#[test]
fn acceptance_4_conflict_one_error_at_second_push() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    xs.push(1)
    xs.push(\"a\")
}
";
    let p = t.write("conflict.chz", src);
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one type error, got: {text}");
    assert!(
        text.contains("\"line\":4"),
        "error must be at the second push (line 4), got: {text}"
    );
    assert!(
        !text.contains("cannot infer"),
        "no cannot-infer error at the binding line, got: {text}"
    );
}

#[test]
fn acceptance_5_unresolved_local_errors_at_binding_line() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
}
";
    let p = t.write("unresolved.chz", src);
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one error, got: {text}");
    assert!(
        text.contains("\"line\":2"),
        "error must be at the binding line (line 2), got: {text}"
    );
    assert!(
        text.contains(
            "cannot infer the element type of `xs`: write `xs: List[int] = ...` or `xs := List[int]()`"
        ),
        "exact message missing, got: {text}"
    );
}

#[test]
fn acceptance_6_unbound_use_reports_at_use() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    xs[0].push(1)
}
";
    let p = t.write("unbound_use.chz", src);
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one error, got: {text}");
    assert!(
        text.contains("is not known here") && text.contains("annotate"),
        "unbound-use error must say the type is not known and to annotate, got: {text}"
    );
    assert!(
        text.contains("\"line\":3"),
        "error must be at the use line (line 3), got: {text}"
    );
    assert!(
        !text.contains("cannot infer"),
        "no duplicate scope-end error, got: {text}"
    );

    let ok = "fn f() {
    xs := []
    xs.push([])
    xs[0].push(1)
    print(xs)
}
f()
";
    write_check_ok(&t, "nested_push.chz", ok);
    write_run_prints(&t, "nested_push_run.chz", ok, "[[1]]");
}

#[test]
fn acceptance_7_module_global_stays_closed() {
    let t = TmpDir::new();
    let p = t.write("global.chz", "xs := []\n");
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one error, got: {text}");
    assert!(
        text.contains("\"line\":1") && text.contains("cannot infer the element type of `xs`"),
        "global error must be at its own line, got: {text}"
    );
    write_check_ok(&t, "typed_global.chz", "xs: List[int] = []\n");
}

#[test]
fn acceptance_8_closure_capture() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    g := fn(): xs.push(7)
    g()
    print(xs)
}
f()
";
    write_check_ok(&t, "closure.chz", src);
    write_run_prints(&t, "closure_run.chz", src, "[7]");
}

// A binding form x resolving-use grid: each cell must check and run, or reject once at the
// stated span.
#[test]
fn occurs_cycle_reports_one_error_at_the_use() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    xs.push(xs)
}
";
    let p = t.write("occurs.chz", src);
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one cycle error, got: {text}");
    assert!(
        text.contains("cyclic type") && text.contains("\"line\":3"),
        "cycle error must be at the use (line 3), got: {text}"
    );
}

// Task 3 high-severity review findings: an inner scope must not judge an outer binding's carrier
// early; optional destructuring rejects at check; open element/key vars skip early Hashable checks.
#[test]
fn nested_carrier_alias_defers_to_outer_scope() {
    let t = TmpDir::new();
    let present = "fn f() -> int! {
    w := ?5
    if true {
        h := ?6
        w = h
    }
    return w
}
";
    write_check_ok(&t, "nested_present.chz", present);
    let err = "fn f() -> int!str {
    w := !\"a\"
    if true {
        h := !\"b\"
        w = h
    }
    return w
}
";
    write_check_ok(&t, "nested_error.chz", err);
}

#[test]
fn optional_tuple_destructure_rejects_at_check() {
    let t = TmpDir::new();
    let p = t.write(
        "opt_destructure.chz",
        "fn f() {
    z := ?5
    a, b := z
    print(a, b)
}
f()
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one destructure error, got: {text}");
    assert!(
        text.contains("\"line\":3")
            && text.contains("tuple pattern cannot match a value of type int?"),
        "expected tuple-pattern error at line 3, got: {text}"
    );
    assert!(!text.contains("cannot infer"), "got: {text}");
}

#[test]
fn open_set_element_insert_resolved_later_accepts() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    s := Set()
    s.insert(xs[0])
    xs.push(1)
}
";
    write_check_ok(&t, "set_open_insert.chz", src);
}

#[test]
fn open_map_key_assign_resolved_later_accepts() {
    let t = TmpDir::new();
    let src = "fn f() {
    xs := []
    m := {}
    m[xs[0]] = 1
    xs.push(1)
}
";
    write_check_ok(&t, "map_open_key.chz", src);
}

// Task 4 medium-severity review findings: no `_`/`_?` placeholder in messages, no duplicate
// generic-not-determined error after an owner use error, carrier iterate diagnostic, named-arg
// false positive on an unbound receiver.
#[test]
fn placeholder_filled_with_example_type() {
    let t = TmpDir::new();
    let p = t.write(
        "placeholder.chz",
        "fn f() {
    xs := []
    xs.push(xs)
}
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one cyclic error, got: {text}");
    assert!(
        text.contains("List[int]") && text.contains("expected int"),
        "unresolved vars must fill with the example type, got: {text}"
    );
    assert!(
        !text.contains("List[_]") && !text.contains("expected _"),
        "placeholder leaked into message: {text}"
    );
}

#[test]
fn failed_generic_owner_suppresses_duplicate() {
    let t = TmpDir::new();
    let p = t.write(
        "dup_generic.chz",
        "fn id[T](x: T) -> T {
    return x
}
fn f() {
    g := id
    print(g + 1)
}
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one use error, got: {text}");
    assert!(
        text.contains("cannot apply +") && !text.contains("not determined here"),
        "duplicate generic-not-determined error was not suppressed: {text}"
    );
}

#[test]
fn iterate_pending_present_uses_carrier_diagnostic() {
    let t = TmpDir::new();
    let p = t.write(
        "iterate_present.chz",
        "fn f() {
    z := ?5
    for a in z {
        print(a)
    }
}
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one iterate error, got: {text}");
    assert!(
        text.contains("\"line\":3")
            && text.contains("cannot iterate over int?")
            && !text.contains("not known here"),
        "expected carrier iterate diagnostic at line 3, got: {text}"
    );
}

#[test]
fn unbound_receiver_named_arg_no_false_error() {
    let t = TmpDir::new();
    let p = t.write(
        "named_unbound.chz",
        "fn f() {
    xs := []
    xs[0].contains(x=1)
}
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one unbound-use error, got: {text}");
    assert!(
        text.contains("not known here") && !text.contains("named arguments are only supported"),
        "false named-argument error on unbound receiver: {text}"
    );
}

// Re-review findings: deferred Hashable checks on open map key / set element, nested tuple
// destructure shape, and unrelated statement errors not suppressing an open binding's verdict.
#[test]
fn map_open_key_later_float_rejected() {
    let t = TmpDir::new();
    let p = t.write(
        "map_open_key_float.chz",
        "fn f() {
    xs := []
    m := {}
    m[xs[0]] = 1
    xs.push(1.5)
}
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one map key error, got: {text}");
    assert!(
        text.contains("map key type") && text.contains("found float"),
        "expected deferred map key Hashable error, got: {text}"
    );
}

#[test]
fn set_open_elem_later_float_rejected() {
    let t = TmpDir::new();
    let p = t.write(
        "set_open_elem_float.chz",
        "fn f() {
    xs := []
    s := Set()
    s.insert(xs[0])
    xs.push(1.5)
}
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "expected one set element error, got: {text}");
    assert!(
        text.contains("set element type") && text.contains("found float"),
        "expected deferred set element Hashable error, got: {text}"
    );
}

#[test]
fn nested_tuple_destructure_open_var_accepts() {
    let t = TmpDir::new();
    let open = "fn f() {
    xs := []
    a, (b, c) := xs[0]
    xs.push((1, (2, 3)))
}
";
    write_check_ok(&t, "nested_tuple_open.chz", open);
    let run_src = "fn f() {
    xs := [(1, (2, 3))]
    a, (b, c) := xs[0]
    print(a, b, c)
}
f()
";
    write_check_ok(&t, "nested_tuple.chz", run_src);
    write_run_prints(&t, "nested_tuple_run.chz", run_src, "1 2 3");
}

#[test]
fn unrelated_stmt_error_keeps_open_binding_verdict() {
    let t = TmpDir::new();
    let p = t.write(
        "unrelated_error.chz",
        "fn f() {
    y := 0
    xs := []
    print(xs, y + \"a\")
}
",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(
        n, 2,
        "expected operator error plus open-binding error, got: {text}"
    );
    assert!(
        text.contains("cannot apply +") && text.contains("cannot infer the element type of `xs`"),
        "unrelated error suppressed xs verdict: {text}"
    );
}

#[test]
fn grid_resolving_uses_accept() {
    let t = TmpDir::new();
    let cells: [(&str, &str, &str); 6] = [
        (
            "list_alias",
            "fn f() {\n    xs := []\n    ys := xs\n    ys.push(1)\n    print(xs)\n}\nf()\n",
            "[1]",
        ),
        (
            "map_assign",
            "fn f() {\n    m := {}\n    m[\"a\"] = 2\n    m[\"b\"] = 3\n    print(m[\"a\"], m[\"b\"])\n}\nf()\n",
            "2 3",
        ),
        (
            "set_insert",
            "fn f() {\n    s := Set()\n    s.insert(1)\n    print(s.len())\n}\nf()\n",
            "1",
        ),
        (
            "branch_join",
            "fn f(c: bool) {\n    xs := if c: [] else: [1]\n    xs.push(2)\n    print(xs)\n}\nf(false)\n",
            "[1, 2]",
        ),
        (
            "generic_fn_value",
            "fn id[T](x: T) -> T {\n    return x\n}\nfn f() {\n    g := id\n    print(g(5))\n}\nf()\n",
            "5",
        ),
        (
            "comprehension",
            "fn f() {\n    xs := [[] for _ in 0..2]\n    xs[0].push(1)\n    print(xs)\n}\nf()\n",
            "[[1], []]",
        ),
    ];
    for (name, src, want) in cells {
        write_check_ok(&t, &format!("{name}.chz"), src);
        write_run_prints(&t, &format!("{name}_run.chz"), src, want);
    }
}

/// A use whose slot takes one type: `(name, element literal, body reading the open value x)`. The
/// body of each cell runs before the binding's element type is known.
const ONE_TYPE_USES: &[(&str, &str, &str)] = &[
    (
        "open_list_search",
        "1",
        "s := []\nprint(s.contains(x), x in s)\ns.push(x)",
    ),
    (
        "open_set_search",
        "1",
        "s := Set()\nprint(s.contains(x), x in s)\ns.insert(x)",
    ),
    (
        "open_map_search",
        "1",
        "s := {}\nprint((x, 1) in s)\ns[(x, 1)] = 1",
    ),
    (
        "any_in_then_index",
        "1",
        "l: List[Any] = [1]\nprint(x in l, l.contains(x), [1, 2][x])",
    ),
    (
        "any_equal_then_index",
        "1",
        "a: Any = 1\nprint(x == a, a != x, [1, 2][x])",
    ),
    ("user_contains", "1", "s := Holder(1)\nprint(s.contains(x))"),
    ("list_index", "1", "print([1, 2][x])"),
    ("str_index", "1", "print(\"ab\"[x])"),
    ("index_assign", "1", "l := [1, 2]\nl[x] = 5\nprint(l)"),
    ("index_compound", "1", "l := [1, 2]\nl[x] += 5\nprint(l)"),
    ("range_end", "1", "for i in 0..x { print(i) }"),
    ("range_start", "1", "for i in x..3 { print(i) }"),
    ("slice", "1", "print([1, 2][x..])"),
    ("channel_capacity", "1", "ch := Channel[int](x)\nch.close()"),
    ("format_width", "1", "print(\"{1:{x}}\")"),
    ("if", "true", "if x { print(1) }"),
    ("if_expression", "true", "print(if x: 1 else: 2)"),
    ("while", "true", "while x { break }"),
    ("assert", "true", "assert x"),
    ("assert_message", "\"m\"", "assert true, x"),
    (
        "match_guard",
        "true",
        "match 1 {\nn if x: print(n)\n_: print(0)\n}",
    ),
    (
        "comprehension_guard",
        "true",
        "print([1 for _ in 0..2 if x])",
    ),
    ("not", "true", "print(not x)"),
    ("and", "true", "print(x and true)"),
    ("or", "true", "print(false or x)"),
    ("less", "1", "print(x < 1)"),
    ("equal", "1", "print(1 == x)"),
    ("compare_chain", "1", "print(0 < x < 5)"),
    ("shift", "1", "print(1 << x)"),
    ("bit_and", "1", "print(x & 1)"),
    ("str_concat", "\"a\"", "print(\"s\" + x)"),
    ("in_list", "1", "print(x in [1])"),
    ("in_set", "1", "print(x in {1})"),
    ("in_map", "1", "print(x in {1: 2})"),
    ("in_str", "\"a\"", "print(x in \"abc\")"),
    ("list_contains", "1", "print([1].contains(x))"),
    ("set_contains", "1", "print({1}.contains(x))"),
    ("map_read", "1", "print({1: 2}[x])"),
    ("map_assign", "1", "m := {1: 2}\nm[x] = 3\nprint(m)"),
    ("map_compound", "1", "m := {1: 2}\nm[x] += 3\nprint(m)"),
    ("map_literal_key", "1", "print({x: 1})"),
    ("set_literal", "1", "print({1, x})"),
    (
        "match_literal",
        "1",
        "match x {\n1: print(1)\n_: print(0)\n}",
    ),
    (
        "match_range",
        "1",
        "match x {\n0..5: print(1)\n_: print(0)\n}",
    ),
    (
        "match_tuple",
        "(1, 2)",
        "match x {\n(1, b): print([1, 2, 3][b])\n_: print(0)\n}",
    ),
    (
        "nested_literal",
        "1",
        "match (x, 1) {\n(1, _): print(1)\n_: print(0)\n}",
    ),
    ("any_slot_then_index", "1", "print(x)\nprint([1, 2][x])"),
    (
        "any_param_then_index",
        "1",
        "show(None ?? x)\nprint([1, 2][x])",
    ),
    ("any_let_then_index", "1", "a: Any = x\nprint(a, [1, 2][x])"),
    (
        "tuple_parts",
        "(1, 0)",
        "a, b := x\nprint([1, 2][a], [1, 2][b])",
    ),
];

/// Ways an open binding hands out its element: `(name, binding, loop head, fixing statement)`.
const OPEN_SOURCES: [(&str, &str, &str, &str); 5] = [
    ("list", "b := []", "for x in b", "b.push(E)"),
    (
        "nested_list",
        "b := [[] for _ in 0..2]",
        "for x in b[0]",
        "b[0].push(E)",
    ),
    ("set", "b := Set()", "for x in b", "b.insert(E)"),
    ("map_key", "b := {}", "for x, _ in b", "b[E] = 1"),
    ("map_value", "b := {}", "for _, x in b", "b[1] = E"),
];

/// Every use x every source is one function of one program: the uses run on the second round, after
/// the element type was fixed, so the output shows that the checker's answer holds at run time.
#[test]
fn a_one_type_slot_fixes_an_open_value_before_its_binding_does() {
    let t = TmpDir::new();
    let mut src = String::from(
        "fn show(a: Any) { print(a) }\nstruct Holder {\nv: int\nfn contains(self, x: int) -> bool { return x == self.v }\n}\n",
    );
    for (use_name, elem, body) in ONE_TYPE_USES {
        for (source, binding, head, fix) in OPEN_SOURCES {
            let fix = fix.replace('E', elem);
            src.push_str(&format!(
                "fn {use_name}_via_{source}() {{\n{binding}\nfor _ in 0..2 {{\n{head} {{\n{body}\n}}\n{fix}\n}}\n}}\n{use_name}_via_{source}()\n"
            ));
        }
    }
    let p = t.write("one_type_slots.chz", &src);
    let out = run(&p);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The type a slot fixes is the binding's type: another one is a mismatch at the later use.
#[test]
fn a_one_type_slot_conflicts_with_a_later_type() {
    let t = TmpDir::new();
    for (name, use_x, later) in [
        ("index", "print([1, 2][x])", "\"s\""),
        ("condition", "if x { print(1) }", "1"),
        ("not", "print(not x)", "1"),
        ("membership", "print(x in \"abc\")", "1"),
        ("chain", "print(0 < x < 5)", "\"s\""),
        ("literal", "match x {\n1: print(1)\n_: print(0)\n}", "\"s\""),
    ] {
        let src = format!("fn f() {{\nb := []\nfor x in b {{ {use_x} }}\nb.push({later})\n}}\n");
        let p = t.write(&format!("conflict_{name}.chz"), &src);
        let (text, n) = errors_json(&p);
        let line = src.lines().position(|l| l.starts_with("b.push")).unwrap() + 1;
        assert_eq!(n, 1, "{name}: {text}");
        assert!(text.contains(&format!("\"line\":{line}")), "{name}: {text}");
    }
}

/// `print` decides nothing, so a list that is only printed never gets an element type.
#[test]
fn an_any_slot_leaves_the_binding_unresolved() {
    let t = TmpDir::new();
    let p = t.write(
        "only_any.chz",
        "fn f() {\nb := []\nfor x in b { print(x) }\n}\n",
    );
    let (text, n) = errors_json(&p);
    assert_eq!(n, 1, "{text}");
    assert!(
        text.contains("\"line\":2") && text.contains("cannot infer the element type of `b`"),
        "{text}"
    );
}

/// A slot that takes several types fixes none, and an unhashable key is still found.
#[test]
fn an_ambiguous_use_says_the_type_is_not_known() {
    let t = TmpDir::new();
    let unknown = "type is not known here";
    for (name, use_x, later, want) in [
        ("add_int", "print(x + 1)", "1", unknown),
        ("negate", "print(-x)", "1", unknown),
        ("in_bytes", "print(x in b\"ab\")", "1", unknown),
        ("method", "print(x.len())", "[1]", unknown),
        ("chain", "print(x < x < x)", "1", unknown),
        (
            "nested_variant",
            "match x {\n(Some(a), 1): print(a)\n_: print(0)\n}",
            "(?1, 1)",
            unknown,
        ),
        ("index_assign", "x[0] = 1", "[1]", unknown),
        (
            "map_key",
            "print({x: 1})",
            "1.5",
            "map key type must implement Hashable",
        ),
        (
            "set_elem",
            "print({x})",
            "1.5",
            "set element type must implement Hashable",
        ),
    ] {
        let src = format!("fn f() {{\nb := []\nfor x in b {{ {use_x} }}\nb.push({later})\n}}\n");
        let p = t.write(&format!("ambiguous_{name}.chz"), &src);
        let (text, n) = errors_json(&p);
        assert_eq!(n, 1, "{name}: {text}");
        assert!(text.contains(want), "{name}: {text}");
    }
}

/// A search accepted while the element type is open still asks the element's conditional `eq`.
#[test]
fn an_open_list_search_asks_eq_once_the_type_is_known() {
    let t = TmpDir::new();
    let prelude = "import Eq, Comparable from std.cmp\nstruct Tag { n: int }\nstruct Cond[T](Eq) {\nv: T\nfn eq(self, other: Cond[T]) -> bool where T: Comparable { return true }\n}\n";
    for (name, search) in [("method", "s.contains(x)"), ("operator", "x in s")] {
        for (elem, want) in [("Cond(Tag(1))", 1), ("Cond(1)", 0)] {
            let src = format!(
                "{prelude}fn f() {{\nb := []\ns := []\nfor x in b {{ print({search}) }}\nb.push({elem})\ns.push({elem})\n}}\n"
            );
            let (text, n) = errors_json(&t.write(&format!("open_eq_{name}_{want}.chz"), &src));
            assert_eq!(n, want, "{name} {elem}: {text}");
            assert_eq!(
                text.contains("cannot search this list"),
                want == 1,
                "{name} {elem}: {text}"
            );
        }
    }
}
