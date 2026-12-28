//! JIT tests of small functions and methods whose body is lowered at the call (`jit_inline.rs`). A child
//! of `jit_tests.rs`, whose helpers it uses.

use super::*;

/// The error, its line and the stack trace of a program that faults, on each engine.
pub(super) fn fault(src: &str, jit: bool) -> (String, Vec<u8>, usize) {
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let mut vm = Vm::new(Arc::clone(&program));
    vm.jit_shared = Some(Arc::new(SharedJit::new(program, 0)));
    vm.jit_enabled = jit;
    let err = vm.run().expect_err("it faults");
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    let starts = shared.heat.starts.load(Ordering::Relaxed);
    let trace = vm.take_fault_trace();
    (format!("{err:?} {trace:?}"), vm.out, starts)
}

/// A hot loop calls a straight-line function and no compiled body starts.
#[test]
fn a_small_function_is_inlined() {
    let rows = [
        ("a + b", "a: int, b: int", "int"),
        ("a * 1 - -b", "a: int, b: int", "int"),
        ("(a | b) & 7 ^ 1", "a: int, b: int", "int"),
        ("a % 7 + (b >> 1)", "a: int, b: int", "int"),
    ];
    for (body, params, ret) in rows {
        let src = format!(
            "\
fn small({params}) -> {ret} {{
    return {body}
}}

fn main() {{
    t := 0
    i := 0
    while i < 100000 {{
        t = small(t, i) % 1000003
        i += 1
    }}
    print(t)
}}

main()
"
        );
        let (vm, _) = both(&src);
        let (_, _, bails, _) = counters(&vm);
        assert_eq!(bails, 0, "{body}");
        let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
        let starts = shared.heat.starts.load(Ordering::Relaxed);
        // `main` is the one body a compiled caller may start.
        assert!(starts <= 1, "{body}: {starts} compiled calls");
    }
}

/// A call in the middle of an expression keeps the operands below it, on the way through and when the
/// body leaves compiled code.
#[test]
fn an_inlined_call_keeps_the_operands_below_it() {
    let src = "\
fn add(a, b) {
    return a + b
}

fn div(a: int, b: int) -> int {
    return a / b
}

fn row(x: int, y: int) -> int {
    return x * 1000 + (x - add(x, add(y, 1)) * 10) + div(x * 100, add(y, 0))
}

fn main() {
    big := 4611686018427387903
    print(row(7, 2))
    print([1, add(2, 3), add(big, 1), 4])
    print([1.5, add(2.5, 3.0), add(1e300, 1.0)])
    print(add(\"a\", \"b\"))
    print(row(7, 2))
}

main()
";
    let (_, out) = both(src);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "7257\n[1, 5, 4611686018427387904, 4]\n[1.5, 5.5, 1e+300]\nab\n7257\n"
    );
}

/// A fault in an inlined body has the interpreter's message, line and trace, with the callee's name.
#[test]
fn an_inlined_fault_has_the_same_trace() {
    let rows = [
        ("fn small(a: int, b: int) -> int { return a / b }", "50 - i"),
        ("fn small(a: int, b: int) -> int { return a % b }", "50 - i"),
        (
            "fn small(a: int, b: int) -> int { return a * b }",
            "9223372036854775807 / (51 - i)",
        ),
        (
            "fn small(a: int, b: int) -> int { return a >> b }",
            "50 - i",
        ),
        (
            "fn small(a: int, b: int) -> int {\n    ok := b > 0\n    assert ok\n    return a\n}",
            "50 - i",
        ),
    ];
    for (f, arg) in rows {
        let src = format!(
            "\
{f}

fn main() {{
    t := 0
    i := 0
    while i < 100 {{
        t = small(i + 3, {arg})
        i += 1
    }}
    print(t)
}}

main()
"
        );
        let (want, out, _) = fault(&src, false);
        let (got, compiled_out, starts) = fault(&src, true);
        assert!(want.contains("small"), "{want}");
        assert_eq!((got, compiled_out), (want, out), "{f}");
        assert!(starts <= 2, "{f}: {starts} compiled calls");
    }
}

/// The checks of a real call stay in an inlined one: the depth limit, the one-runner budget and the
/// heap cap of a recursion that has no loop, and GC stress.
#[test]
fn depth_budget_and_cap_hold_in_an_inlined_call() {
    let deep = "\
fn small(a: int, b: int) -> int {
    return a + b
}

fn down(n: int) -> int {
    if n == 0 { return small(n, 1) }
    return down(n - 1)
}

fn main() {
    print(down(STEPS))
}

main()
";
    // `main` and 9999 `down` fill the limit of 10,000, so only `small` is over it.
    let last = deep.replace("STEPS", "9998");
    let (want, out, _) = fault(&last, false);
    assert!(want.contains("maximum call depth"), "{want}");
    let (got, compiled_out, _) = fault(&last, true);
    assert_eq!((got, compiled_out), (want, out));
    let (_, out) = both(&deep.replace("STEPS", "9997"));
    assert_eq!(out, b"1\n");

    let calls = "small(".repeat(20) + "n" + &", 1)".repeat(20);
    let src = format!(
        "\
fn small(a: int, b: int) -> int {{
    return a + b
}}

fn main() {{
    t := 0
    n := 0
    while n < 5000 {{
        t += {calls}
        n += 1
    }}
    print(t)
}}

main()
"
    );
    let want = b"12597500\n";
    let (interpreted, _, _) = run_one(&src, false);
    let (compiled, runs, _) = run_one(&src, true);
    assert_eq!((&interpreted[..], &compiled[..]), (&want[..], &want[..]));
    assert!(runs > 0);

    let program = Arc::new(crate::compiler::compile_source(&src.replace("5000", "50")).unwrap());
    let mut vm = Vm::new(program);
    vm.gc_stress = true;
    vm.jit_enabled = true;
    vm.run().expect("it runs");
    assert_eq!(vm.out, b"2225\n");
}

/// The compiled bodies that a run started, with the deopts, after both engines gave `want`.
fn starts_and_bails(src: &str, want: &str) -> (usize, usize) {
    let (vm, out) = both(src);
    assert_eq!(String::from_utf8(out).unwrap(), want, "{src}");
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    let starts = shared.heat.starts.load(Ordering::Relaxed);
    (starts, vm.jit_bails.load(Ordering::Relaxed))
}

/// An `if`, an early return, `and`, a local, a `match` and a final field write, in functions and in
/// methods: no compiled body starts and nothing leaves compiled code.
#[test]
fn a_branching_function_is_inlined() {
    let types = "\
enum E {
    A(int)
    B(int, int)
    C

    fn weight(self) -> int {
        return match self {
            E.A(n): n
            E.B(n, m): n * m
            E.C: 7
        }
    }
}

struct P {
    n: int
    m: int

    fn up(self, k: int) {
        self.n += k
    }

    fn top(self) -> int {
        if self.n > self.m { return self.n }
        return self.m
    }
}
";
    let rows = [
        (
            "fn f(a: int, b: int) -> int {\n    if a > b { return a }\n    return b\n}",
            "f(i, 5)",
            "4965",
        ),
        (
            "fn f(a: int) -> int {\n    if a < 10 { return 0 }\n    if a < 20 { return 1 }\n    return 2\n}",
            "f(i)",
            "170",
        ),
        (
            "fn f(a: int) -> int {\n    twice := a * 2\n    a += twice\n    return a + twice\n}",
            "f(i)",
            "24750",
        ),
        (
            "fn f(a: int, b: int) -> bool { return a > 3 and b > 3 or a == b }",
            "1 + g(f(i, 100 - i))",
            "193",
        ),
        (
            "fn f(e: E) -> int {\n    return match e {\n        E.A(n): n\n        E.B(n, m): n * m\n        E.C: 7\n    }\n}",
            "f(es[i % 3])",
            "597",
        ),
        ("", "es[i % 3].weight()", "597"),
        (
            "fn f(p: P, k: int) {\n    p.n = p.n + k\n}",
            "h(f(p, i), p)",
            "0",
        ),
        ("", "h(p.up(i), p)", "0"),
        ("", "p.top()", "200"),
        (
            "fn f(p: P, k: int) {\n    if k > 50 {\n        p.n = k\n    } else {\n        p.m = k\n    }\n}",
            "h(f(p, i), p)",
            "0",
        ),
    ];
    for (f, call, want) in rows {
        // A call that gives nothing is a statement.
        let step = match call.strip_prefix("h(").and_then(|c| c.strip_suffix(", p)")) {
            Some(call) => call.to_string(),
            None => format!("t += {call}"),
        };
        let src = format!(
            "\
{types}
{f}

fn g(b: bool) -> int {{
    if b {{ return 1 }}
    return 0
}}

fn main() {{
    es := [E.A(3), E.B(2, 4), E.C]
    p := P(1, 2)
    t := 0
    i := 0
    while i < 100 {{
        {step}
        i += 1
    }}
    print(t)
}}

main()
"
        );
        let (starts, bails) = starts_and_bails(&src, &format!("{want}\n"));
        assert!(starts <= 1, "{f}\n{call}: {starts} compiled calls");
        assert_eq!(bails, 0, "{f}\n{call}");
    }
}

/// After a write no op may fail, for the interpreter runs the whole call again: such a body is called.
#[test]
fn a_write_then_a_possible_fault_is_not_inlined() {
    let rows = [
        "p.n = k\n    p.m = k + 1",
        "p.n = k\n    p.m = k",
        "p.n = k\n    if k > 1 { p.m = 0 }",
    ];
    for body in rows {
        let src = format!(
            "\
struct P {{
    n: int
    m: int
}}

fn f(p: P, k: int) {{
    {body}
}}

fn main() {{
    p := P(0, 0)
    i := 0
    while i < 100 {{
        f(p, i)
        i += 1
    }}
    print(p.n)
}}

main()
"
        );
        let (starts, _) = starts_and_bails(&src, "99\n");
        assert!(starts >= 100, "{body}: {starts} compiled calls");
    }
}

/// Each op of a body fails once, on each path, with the object printed after it. A write that ran twice,
/// or an argument that kept the body's own change to it, shows in the output.
#[test]
fn a_failed_check_runs_the_whole_call_again_once() {
    let bodies = [
        "p.n = p.n + a",
        "p.n = p.n / a",
        "p.n += a % b",
        "a = a + 1\n    p.n = p.n + a * b",
        "a += b\n    a += b\n    p.n = a",
        "if a > b {\n        p.n += a\n    } else {\n        p.n -= b\n    }",
        "if a > b { return }\n    a = -a\n    p.n = p.n * a",
        "x := a * b\n    y := x - p.n\n    if x < y and y != 3 {\n        p.n = y\n    }",
        "p.n = match p.e {\n        E.A(k): k / a\n        E.B(k, m): k * m + a\n        E.C: b\n    }",
        "p.n = a | b",
        "p.n = p.n >> b",
    ];
    let wide = "4611686018427387903";
    let args = ["1", "0", "-3", "70", wide, "9223372036854775807"];
    for body in bodies {
        let mut calls = String::new();
        for a in args {
            for b in args {
                for e in ["E.A(9)", "E.B(4, 5)", "E.C"] {
                    calls += &format!("    show({a}, {b}, {e})\n");
                }
            }
        }
        let method = body.replace("p.", "self.");
        let src = format!(
            "\
enum E {{
    A(int)
    B(int, int)
    C
}}

struct P {{
    n: int
    e: E

    fn act(self, a: int, b: int) {{
    {method}
    }}
}}

fn f(p: P, a: int, b: int) {{
    {body}
}}

fn show(a: int, b: int, e: E) {{
    p := P(6, e)
    r := recover {{ f(p, a, b) }}
    print(\"{{r}} {{p.n}} {{a}} {{b}}\")
    q := P(6, e)
    s := recover {{ q.act(a, b) }}
    print(\"{{s}} {{q.n}} {{a}} {{b}}\")
}}

fn main() {{
{calls}}}

main()
"
        );
        both(&src);
    }
}

/// A value of a type the checks do not take: floats, strings with `+`, and a bool the callee returns.
#[test]
fn a_site_of_a_branching_function_takes_any_type() {
    let src = "\
fn most(a, b) {
    if a > b { return a }
    return b
}

fn main() {
    print(most(1, 2))
    print(most(2.5, 1.5))
    print(most(\"a\", \"b\"))
    print(most(4611686018427387905, 4611686018427387904))
    print(1 + most(1, 2) * most(3, 2))
}

main()
";
    let (_, out) = both(src);
    assert_eq!(
        String::from_utf8(out).unwrap(),
        "2\n2.5\nb\n4611686018427387905\n7\n"
    );
}

/// A `match`, a `??` and an `and` in the middle of an expression keep the operands below them, on the
/// path of each arm.
#[test]
fn a_branch_in_an_expression_keeps_the_operands_below_it() {
    let bodies = [
        "a - (o ?? 7)",
        "a == (o ?? 7)",
        "a != (o ?? 3) and (q ?? 5) == a",
        "a * 100 - (o ?? 7) * (q ?? 3)",
        "a * 100 - (a - (o ?? (q ?? 9)))",
    ];
    for body in bodies {
        let ret = if body.contains("= ") { "bool" } else { "int" };
        let src = format!(
            "\
struct S {{
    n: int

    fn m(self, a: int, o: int?, q: int?) -> {ret} {{
        return {body}
    }}
}}

fn f(a: int, o: int?, q: int?) -> {ret} {{
    return {body}
}}

fn main() {{
    s := S(1)
    os: List[int?] = [None, ?5]
    i := 0
    while i < 8 {{
        print(1000, f(i, os[i % 2], os[i / 2 % 2]))
        print(1000, s.m(i, os[i % 2], os[i / 2 % 2]))
        i += 1
    }}
}}

main()
"
        );
        let (vm, _) = both(&src);
        let (_, _, bails, _) = counters(&vm);
        assert_eq!(bails, 0, "{body}");
    }
}

/// A site whose check fails each time leaves compiled code for the call only: the frame goes back in right
/// after it, with the operands below the call, and each loop step ends compiled.
#[test]
fn a_failed_check_leaves_compiled_code_for_the_call_only() {
    let rows = [
        ("n := join(\"a\", \"b\").len()", "2000"),
        ("n := i - (i - join(\"a\", \"b\").len())", "2000"),
        ("n := s.join(\"b\").len()", "2000"),
        ("n := 1 + s.pick(2, \"b\").len()", "2000"),
    ];
    for (step, want) in rows {
        let src = format!(
            "\
struct S {{
    t: str

    fn join(self, o: str) -> str {{ return self.t + o }}

    fn pick(self, a: int, o: str) -> str {{
        if self.t + o == o {{ return self.t }}
        return o
    }}
}}

fn join(a: str, b: str) -> str {{ return a + b }}

fn main() {{
    s := S(\"a\")
    t := 0
    i := 0
    while i < 1000 {{
        {step}
        t += n
        i += 1
    }}
    print(t)
}}

main()
"
        );
        let (vm, out) = both(&src);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            format!("{want}\n"),
            "{step}"
        );
        let (_, _, bails, back_edges) = counters(&vm);
        assert!(bails >= 1000, "{step}: {bails} deopts");
        assert!(back_edges <= 1, "{step}: {back_edges} interpreted steps");
    }
}

/// A literal too wide for a value word leaves compiled code, and the frame goes back in right after it:
/// an inlined call later in the same line of code still compiles.
#[test]
fn a_wide_literal_before_an_inlined_call_compiles() {
    let src = "\
fn sq(a: int) -> int { return a * a }

fn main() {
    best := 9223372036854775807
    first := sq(7)
    t := 0
    i := 0
    while i < 1000 {
        t += sq(i) % 10
        if i == 500 { t += (5000000000000000000 - sq(i)) % 7 }
        i += 1
    }
    print(best, first, t)
}

main()
";
    let (vm, _) = both(src);
    let (_, _, _, back_edges) = counters(&vm);
    assert!(back_edges <= 1, "{back_edges} interpreted steps");
}
