//! JIT tests of `?`, tuples and values that need no heap object (`jit_virtual.rs`). A child of
//! `jit_tests.rs`, whose helpers it uses.

use super::*;

/// Small functions and methods that give a `T?` or a `T!`: `opt`, `res`, the method `one` of one struct, and
/// `two` of two structs. Each fails in one of four steps.
const CALLS: &str = "\
protocol Two {
    fn two(self, i: int) -> int!str
}

struct A(Two) {
    n: int

    fn one(self, i: int) -> int? {
        if i % 4 == self.n { return None }
        return ?i
    }

    fn two(self, i: int) -> int!str {
        if i % 4 == self.n { return !\"a\" }
        return ?(i + 1)
    }
}

struct B(Two) {
    n: int

    fn two(self, i: int) -> int!str {
        x := i * 2
        self.n += 1
        return ?x
    }
}

fn opt(i: int) -> int? {
    if i % 4 == 3 { return None }
    return ?i
}

fn res(i: int) -> int!str {
    if i % 4 == 3 { return !\"odd\" }
    return ?i
}

fn pick(i: int) -> int? {
    return match i % 3 {
        0: None
        1: ?i
        _: ?(i * 2)
    }
}
";

/// How often a frame left compiled code for the interpreter.
fn exits(src: &str) -> usize {
    let (vm, _) = both(src);
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    shared.heat.exits.load(Ordering::Relaxed)
}

/// A program whose `main` runs `body` in each of 100,000 loop steps.
fn looped(decls: &str, before: &str, body: &str) -> String {
    format!(
        "\
{decls}
fn run() -> int? {{
    t := 0
    i := 0
    {before}
    while i < 100000 {{
        {body}
        i += 1
    }}
    return ?t
}}

fn main() {{
    print(run() ?? -1)
}}

main()
"
    )
}

#[test]
fn a_try_that_succeeds_stays_in_compiled_code() {
    let src = looped("", "o: int? = ?3", "t += o?");
    let exits = exits(&src);
    assert!(exits < 10, "{exits} exits");
}

#[test]
fn a_tuple_is_built_in_compiled_code() {
    let src = looped("", "", "a, b := (i, 1)\n        t += a + b");
    let exits = exits(&src);
    assert!(exits < 10, "{exits} exits");
}

/// `?` on an `Err` or a `None`: in a plain function, in a `recover`, over a `defer`, and in a function
/// that compiled code calls directly.
#[test]
fn a_try_that_fails_matches_the_interpreter() {
    both(
        "\
fn half(n: int) -> int!str {
    if n % 2 == 1 {
        return !\"odd {n}\"
    }
    return ?(n / 2)
}

fn some(n: int) -> int? {
    if n % 3 == 0 {
        return None
    }
    return ?n
}

fn quarter(n: int) -> int!str {
    return ?(half(half(n)?)? + 100)
}

fn twice(n: int) -> int? {
    x := 1000 + some(n)? * 2
    return ?x
}

fn cleaned(n: int) -> int!str {
    defer print(\"done {n}\")
    return ?(half(n)? + 1)
}

fn caught(n: int) -> int!str {
    r := recover { half(n)? + half(n + 2)? }
    print(r)
    return ?1
}

fn main() {
    for i in 0..13 {
        print(quarter(i), twice(i), cleaned(i), caught(i))
    }
}

main()
",
    );
}

/// How often the collector ran for `src`, in every task: about once per 256 objects, so an object per step of
/// [`looped`] gives hundreds.
fn collections(src: &str) -> u32 {
    let (vm, _) = both(src);
    vm.heap.sweeps()
}

/// Each row's loop body makes no object per step.
fn makes_none(decls: &str, before: &str, bodies: &[&str]) {
    for body in bodies {
        let n = collections(&looped(decls, before, body));
        assert!(n < 5, "{n} collections: {body}");
    }
}

#[test]
fn an_option_read_at_once_is_never_allocated() {
    makes_none(
        "",
        "m := {1: 10, 2: 20}",
        &[
            "t += m.get(1) ?? 0",
            "t += m.get(i) ?? 7",
            "match m.get(i % 4) {\n            ?v { t += v }\n            None { t += 1 }\n        }",
            "v := m.get(i % 2 + 1) else { return None }\n        t += v",
            "t += m.get(1)?",
            "t = t + (m.get(1) ?? 0) * (m.get(3) ?? 2)",
            "match ?i {\n            ?v { t += v }\n            None { t += 1 }\n        }",
        ],
    );
}

/// The result of an inlined call that is read at once. An `Err` is made on the heap first, so the rows with
/// one have only good results.
#[test]
#[cfg(target_arch = "x86_64")]
fn a_carrier_of_an_inlined_call_is_never_allocated() {
    makes_none(
        CALLS,
        "a := A(3)\n    b := B(0)",
        &[
            "t += opt(i) ?? 7",
            "match opt(i) {\n            ?v { t += v }\n            None { t += 1 }\n        }",
            "v := opt(i * 4) else { return None }\n        t += v",
            "t += opt(i * 4)?",
            "t += res(i * 4) ?? 7",
            "match res(i * 4) {\n            ?v { t += v }\n            !e { t += 1 }\n        }",
            "t += a.one(i) ?? 7",
            "t += a.one(i * 4)?",
            "t += a.two(i * 4) ?? 7",
            "t += b.two(i) ?? 7",
            "t = t + (opt(i) ?? 1) * (a.one(i + 1) ?? 2)",
            "t += pick(i) ?? 5",
        ],
    );
}

/// Two receivers of one site whose results are no one carrier: the result is a real value.
#[test]
fn a_call_that_gives_another_value() {
    for (ret, value) in [("int", "k + 1"), ("int!str", "?(k + 1)"), ("int?", "None")] {
        let src = format!(
            "\
struct X {{
    n: int

    fn f(self, k: int) -> int? {{ return ?(k + self.n) }}
}}

struct Y {{
    n: int

    fn f(self, k: int) -> {ret} {{ return {value} }}
}}

fn call(x, k: int) {{
    r := x.f(k)
    return r
}}

fn passed(k: int, o) {{
    if k % 2 == 0 {{ return o }}
    return ?k
}}

fn main() {{
    i := 0
    while i < 8 {{
        print(call(X(1), i), call(Y(1), i))
        r := passed(i, i)
        q := passed(i, None)
        print(r, q)
        i += 1
    }}
}}

main()
"
        );
        both(&src);
    }
}

/// A body whose check fails leaves for that call only: the frame goes back in right after it.
#[test]
fn the_frame_goes_back_in_after_an_inlined_call_that_leaves() {
    let src = looped(
        "fn at(xs: List[int], d: int) -> int? {\n    x := xs[0] + d\n    return ?(x % 10)\n}",
        "xs := [1]\n    big := [9223372036854775806, 1]",
        "t += 1 + (at(if i % 3 == 0: big else: xs, 1) ?? 0)",
    );
    let (vm, _) = both(&src);
    let (_, _, bails, back_edges) = counters(&vm);
    assert!(bails > 30_000, "{bails} deopts");
    assert!(back_edges < 10, "{back_edges} loop steps ended interpreted");
}

const TYPES: &str = "\
struct P {
    x: int
    y: int
}

struct W {
    a: int
    b: float
    c: str
    d: int
    e: bool
}

enum E {
    Zero
    One(int)
    Two(int, str)
    Five(int, int, int, int, int)
}
";

#[test]
fn a_local_struct_is_never_allocated() {
    makes_none(
        TYPES,
        "",
        &[
            "p := P(i, 1)\n        t += p.x + p.y",
            "p := P(i, 1)\n        p.x += 2\n        t += p.x",
            "p := P(i, 1)\n        q := p\n        q.x = 5\n        t += p.x",
            "w := W(i, 1.5, \"s\", 2, true)\n        if w.e { t += w.a + w.d }",
            "p := P(i, 1)\n        if i % 2 == 0 { t += p.x } else { t += p.y }",
        ],
    );
}

#[test]
fn a_tuple_that_is_taken_apart_is_never_allocated() {
    makes_none(
        "",
        "x := 1\n    y := 2",
        &[
            "a, b := (i, 1)\n        t += a + b",
            "x, y = y, x\n        t += x",
            "p := (i, 1, 2)\n        t += p.0 + p.2",
        ],
    );
}

/// Every way to make an object, each read, and each way out of compiled code while it is alive. The run at
/// each row's loop goes in and out at every step, so a slot or an operand that is not built shows.
#[test]
fn the_virtual_grid() {
    let big = "4611686018427387903";
    // A statement that leaves compiled code in the middle of a block, or `t += 1`.
    let outs = [
        "t += 1".to_string(),
        format!("t += ({big} + i) - {big}"),
        "t += r0(i)".to_string(),
        "if (i as_any) == 1 { t += 1 }".replace("(i as_any)", "any(i)"),
        "t += len2(l, i)".to_string(),
    ];
    let rows: &[(&str, &str)] = &[
        ("o := ?i", "match o {\n ?v { t += v }\n None { t += 1 }\n }"),
        (
            "o := m.get(i)",
            "match o {\n ?v { t += v }\n None { t += 1 }\n }",
        ),
        ("o := m.get(i)", "t += o ?? 5"),
        ("o := s.get(\"k{i % 3}\")", "t += o ?? 5"),
        ("o := m.get(i % 2)", "t += o?"),
        (
            "e := E.One(i)",
            "match e {\n E.Zero { t += 1 }\n E.One(v) { t += v }\n E.Two(a, b) { t += a }\n E.Five(a, b, c, d, f) { t += f }\n }",
        ),
        (
            "e := E.Two(i, \"b\")",
            "match e {\n E.Two(a, b) { t += a + b.len() }\n _ { t += 1 }\n }",
        ),
        (
            "e := E.Five(i, 2, 3, 4, 5)",
            "match e {\n E.Five(a, b, c, d, f) { t += a * f }\n _ { t += 1 }\n }",
        ),
        (
            "e := E.Zero",
            "match e {\n E.Zero { t += 1 }\n _ { t += 2 }\n }",
        ),
        ("o := opt(i)", "t += o ?? 5"),
        (
            "o := a.one(i)",
            "match o {\n ?v { t += v }\n None { t += 1 }\n }",
        ),
        ("o := opt(i * 4)", "t += o?"),
        ("o := opt(i)", "t += o?"),
        ("o := a.one(i)", "t += o?"),
        ("o := pick(i)", "t += o ?? 5"),
        ("o := opt(i)", "t += show(o)"),
        (
            "o := res(i)",
            "match o {\n ?v { t += v }\n !e { t += e.len() }\n }",
        ),
        ("o := res(i)", "t += o ?? 5"),
        ("o := a.two(i)", "t += o ?? 5"),
        ("o := r2(a, i)", "t += o + r2(b, i) + b.n"),
        ("o := a.two(i)", "t += show(o)"),
        ("o := opt(i * 461168601842738790)", "t += (o ?? 5) % 7"),
        ("p := P(i, 2)", "t += p.x * p.y"),
        ("p := P(i, 2)\n q := p", "q.x += 3\n t += p.x"),
        ("p := P(i, 2)\n q := p\n q.y = 9", "t += p.y + q.x"),
        (
            "w := W(i, 0.5, \"cc\", 4, true)",
            "t += w.a + w.d + w.c.len()",
        ),
        (
            "w := W(i, 0.5, \"cc\", 4, true)",
            "if w.e and w.b < 1.0 { t += w.a }",
        ),
        ("p := (i, 2)", "t += p.0 - p.1"),
        ("a, b := (i, 2)", "t += a - b"),
        ("p := (i, \"x\", 1, 2, 3)", "t += p.0 + p.4 + p.1.len()"),
    ];
    for (make, read) in rows {
        for out in &outs {
            let src = format!(
                "\
{TYPES}
{CALLS}
fn any(x) {{
    return x
}}

fn r2(x: Two, i: int) -> int {{
    t := 100 + (x.two(i) ?? 5)
    match x.two(i) {{
        ?v {{ t += v }}
        !e {{ t += 7 }}
    }}
    return t
}}

fn show(o) -> int {{
    print(o)
    return 1
}}

fn r0(x: int) -> int {{
    r := recover: x / (x - 3)
    return r ?? 0
}}

fn len2(l: List[int], i: int) -> int {{
    return l[i % 2]
}}

fn go(n: int) -> int? {{
    m := {{0: 7, 1: 8, 5: 9}}
    s := {{\"k0\": 1, \"k1\": 2}}
    l := [3, 4]
    a := A(3)
    b := B(0)
    t := 0
    i := 0
    while i < n {{
        {make}
        {out}
        {read}
        i += 1
    }}
    return ?t
}}

fn main() {{
    print(go(12) ?? -1)
}}

main()
"
            );
            both(&src);
        }
    }
}

/// A fault right after an object is made has the interpreter's error, line and trace.
#[test]
fn a_fault_beside_a_virtual_object_is_the_same() {
    let rows = [
        "p := P(i, 1)\n    print(p.x)\n    return p.x / (i - i)",
        "o := ?i\n    x := 9223372036854775807 + i\n    return (o ?? 1) + x",
        "e := E.One(i)\n    y := i / 0\n    return match e {\n        E.One(v): v + y\n        _: 0\n    }",
        "a, b := (i, 0)\n    return a / b",
        "e := E.Two(i, \"q\")\n    r := recover: i / 0\n    match e {\n        E.Two(a, b) { print(a, b) }\n        _ {}\n    }\n    return i / 0",
    ];
    for body in rows {
        let src = format!(
            "{TYPES}\nfn f(i: int) -> int {{\n    {body}\n}}\n\nfn main() {{\n    print(f(3))\n}}\n\nmain()\n"
        );
        let (compiled, interpreted) = (
            inline_tests::fault(&src, true),
            inline_tests::fault(&src, false),
        );
        assert_eq!(
            (compiled.0, compiled.1),
            (interpreted.0, interpreted.1),
            "{body}"
        );
    }
}

#[test]
fn an_object_that_leaves_is_real() {
    let src = format!(
        "\
{TYPES}
fn show(p: P) -> int {{
    print(p)
    return p.x
}}

fn give(i: int) -> P {{
    p := P(i, i)
    return p
}}

fn one_branch(p: P, c: bool) -> int {{
    if c {{
        p = P(100, 1)
    }}
    return p.x
}}

fn two(c: bool) -> int {{
    p := P(1, 1)
    if c {{
        p = P(2, 2)
    }}
    return p.x + p.y
}}

fn over_a_loop(n: int) -> int {{
    p := P(0, 0)
    i := 0
    while i < n {{
        p.x += i
        i += 1
    }}
    return p.x
}}

fn swapped(n: int) -> int {{
    p := P(1, 0)
    q := P(2, 0)
    i := 0
    while i < n {{
        p, q = q, p
        p.y += i
        i += 1
    }}
    return p.x * 1000 + p.y * 10 + q.y
}}

fn after_a_recover(z: int) -> int {{
    p := P(1, 1)
    r := recover {{
        p = P(5, 6)
        a := 10 / z
        p = P(7, a)
        p.y
    }}
    return p.x * 100 + p.y
}}

fn main() {{
    xs: List[P] = []
    i := 0
    while i < 5 {{
        p := P(i, 2)
        xs.push(p)
        p.x += 10
        q := P(i, 3)
        t := show(q)
        q.y += t
        print(q, q == P(i, 3 + i), \"{{q}}\")
        f := fn() -> int: q.x + 1
        print(f(), give(i), one_branch(P(1, 2), i % 2 == 0), two(i > 2))
        o := ?P(i, i)
        print(o)
        print((i, P(i, 1)), [?i], over_a_loop(i), swapped(i), after_a_recover(i))
        i += 1
    }}
    print(xs)
}}

main()
"
    );
    both(&src);
}

/// The site of `b.get(k)` is chosen by the method's name, so a user's `get` runs there too.
#[test]
fn a_user_get_can_give_anything() {
    for (ret, value, read) in [
        ("P", "P(k, 5)", "t += r.x + r.y"),
        ("int", "k + 1", "t += r"),
        (
            "E",
            "E.Two(k, \"s\")",
            "match r {\n E.Two(a, b) { t += a }\n _ { t += 1 }\n }",
        ),
        ("int?", "if k % 2 == 0: ?k else: None", "t += r ?? 3"),
        ("int!str", "if k % 2 == 0: ?k else: !\"odd\"", "t += r ?? 4"),
        ("(int, int)", "(k, 2)", "t += r.0 * r.1"),
    ] {
        let src = format!(
            "\
{TYPES}
struct B {{
    a: int
    fn get(self, k: int) -> {ret} {{
        print(\"get\")
        return {value}
    }}
}}

fn go(b: B, m: Map[int, int]) -> int {{
    t := 0
    i := 0
    while i < 8 {{
        r := b.get(i)
        {read}
        t += m.get(i) ?? 1
        i += 1
    }}
    return t
}}

fn main() {{
    print(go(B(1), {{1: 5}}))
}}

main()
"
        );
        both(&src);
    }
}

/// A key whose type has its own `hash` leaves at the call, and the frame comes back right after it.
#[test]
fn the_frame_goes_back_in_after_a_get_that_leaves() {
    let src = looped(
        "import Eq, Hashable from std.cmp\nstruct K(Eq, Hashable) {\n    a: int\n    fn hash(self) -> int { return self.a }\n    fn eq(self, o: K) -> bool { return self.a == o.a }\n}",
        "m := {K(1): 5}\n    k := K(1)",
        "t += 1 + (m.get(k) ?? 0)",
    );
    let (vm, _) = both(&src);
    let (_, _, _, back_edges) = counters(&vm);
    assert!(back_edges < 10, "{back_edges} loop steps ended interpreted");
}

/// The compiler ends an exhaustive `match` with a trap, and the code after it is compiled too.
#[test]
fn an_object_in_code_that_never_runs_is_real() {
    let src = format!(
        "\
{TYPES}
fn f(e: E) -> E? {{
    match e {{
        E.Zero {{ return None }}
        _ {{ return ?e }}
    }}
    return ?E.Zero
}}

fn main() {{
    print(f(E.Zero), f(E.One(2)))
}}

main()
"
    );
    both(&src);
}

/// Each op can have a way out that builds the object, so one that is alive over many ops is real, or the code of a
/// long function is several times bigger.
#[test]
fn an_object_that_is_alive_for_long_is_real() {
    let body = format!(
        "p := P(i, 1)\n{}        t += p.x",
        "        t = t + i - p.y\n".repeat(20)
    );
    let n = collections(&looped(TYPES, "", &body));
    assert!(n > 100, "{n} collections");
}

/// 80 tuples, each alive over a few ops that can leave: a way out must not take native stack of its own.
#[test]
fn ways_out_share_native_stack() {
    let mut body = String::new();
    for k in 0..80 {
        body += &format!(
            "    t{k} := (a, n, a, n, a, n, a, {k})\n    s = s + n - a + n - a\n    s = s + t{k}.0 + t{k}.7\n"
        );
    }
    let src = format!(
        "\
fn rec(n: int, a: int) -> int {{
    s := a
{body}    if n == 0 {{
        return s
    }}
    return s % 7 + rec(n - 1, a)
}}

fn main() {{
    print(rec(300, 1))
}}

main()
"
    );
    let (out, _, _) = run(&src, false);
    let compiled = crate::vm::run_capture_on_stack(&src, 8 << 20).unwrap();
    assert_eq!(compiled, String::from_utf8(out).unwrap());
}

/// The same for 80 inlined calls that give a carrier: their ways out and their helpers take no native stack
/// each.
#[test]
fn inlined_carriers_share_native_stack() {
    let mut body = String::new();
    for k in 0..80 {
        body += &format!("    s = s + (opt(a, {k}) ?? n) + (res(xs, a) ?? n)\n");
    }
    let src = format!(
        "\
fn opt(a: int, k: int) -> int? {{
    if a == k {{ return None }}
    return ?k
}}

fn res(xs: List[int], a: int) -> int!str {{
    if a >= xs.len() {{ return !\"end\" }}
    return ?xs[a]
}}

fn rec(n: int, a: int, xs: List[int]) -> int {{
    s := a
{body}    if n == 0 {{
        return s
    }}
    return s % 7 + rec(n - 1, a, xs)
}}

fn main() {{
    print(rec(300, 1, [4, 5]))
}}

main()
"
    );
    let (out, _, _) = run(&src, false);
    let compiled = crate::vm::run_capture_on_stack(&src, 8 << 20).unwrap();
    assert_eq!(compiled, String::from_utf8(out).unwrap());
}

/// `cargo test -p chezzi-vm --features jit the_virtual_table -- --ignored --nocapture`: how many places in
/// the repo's own programs make a virtual object, and why the others make a real one.
#[test]
#[ignore = "prints a table"]
fn the_virtual_table() {
    let mut seen = HashSet::new();
    let mut table: std::collections::BTreeMap<(&str, &str, String), usize> = Default::default();
    inline::report::each_repo_program(|program, place| {
        for (pid, proto) in program.protos.iter().enumerate() {
            let Some(reachable) = reachable_ips(proto) else {
                continue;
            };
            let (owner, path) = place(pid);
            let (starts, _) = block_starts(program, proto, &reachable);
            let found = virtual_objects(program, proto, &reachable, &starts);
            for (ip, op) in proto.code.iter().enumerate() {
                let kind = match op {
                    Op::NewEnum { .. } => "enum",
                    Op::NewStruct(..) => "struct",
                    Op::NewTuple(_) => "tuple",
                    op if read_at_once(program, op, proto.code.get(ip + 1)).is_some() => {
                        if is_inlined(program, op) {
                            "call"
                        } else {
                            "get"
                        }
                    }
                    _ => continue,
                };
                let line = proto.lines[ip];
                if !seen.insert((path.clone(), proto.name.clone(), line.line, line.col, ip)) {
                    continue;
                }
                let verdict = match (found.sites.contains_key(&ip), found.refused.get(&ip)) {
                    (true, _) => "virtual".to_string(),
                    (false, Some(why)) => format!("{why:?}"),
                    (false, None) => "never taken".to_string(),
                };
                *table.entry((owner, kind, verdict)).or_default() += 1;
            }
        }
    });
    for ((dir, kind, verdict), n) in table {
        println!("TABLE\t{dir}\t{kind}\t{verdict}\t{n}");
    }
}

/// A loop pushes a `str` literal by a plain load: only its first push calls the helper.
#[test]
fn a_literal_in_a_loop_calls_no_helper() {
    let src = |n: usize| {
        format!(
            "\
fn f(n: int) -> int {{
    last := \"\"
    i := 0
    while i < n {{
        last = \"ab\"
        i += 1
    }}
    return last.len()
}}

print(f({n}))
"
        )
    };
    assert_eq!(access_calls(&src(1000)), access_calls(&src(100_000)));
}
