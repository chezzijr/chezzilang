//! JIT tests of the known number types of locals (`jit_facts.rs`, `jit_plain.rs`). A child of `jit_tests.rs`,
//! whose helpers it uses. Every one also runs `Lower::trap_on_stale_slot` at each block start.

use super::super::jit_facts::{MAX_FACTS, Num, facts};
use super::*;

/// The number of tag tests in the compiled body of `name`, without those of its entries.
fn tag_tests(src: &str, name: &str) -> usize {
    let before = TAG_TESTS.with(|n| n.get());
    assert!(compiles(src, name), "{name} is not compiled");
    TAG_TESTS.with(|n| n.get()) - before
}

/// The type of a local that a loop only counts, adds or multiplies is tested on the way in, never in a step.
#[test]
fn a_known_number_is_tested_once() {
    for (file, name) in [("loop.chz", "main"), ("float.chz", "main")] {
        let path = format!("{}/../../benches/chz/{file}", env!("CARGO_MANIFEST_DIR"));
        let src = std::fs::read_to_string(&path).expect("bench source");
        assert_eq!(tag_tests(&src, name), 0, "{file}");
    }
}

/// The program of `src`, its proto `f`, and where the blocks of `f` start.
fn blocks_of(src: &str) -> (crate::base::op::Program, usize, Vec<usize>) {
    let program = crate::compiler::compile_source(src).expect("compiles");
    let pid = (program.protos.iter())
        .position(|p| p.name == "f")
        .expect("a proto named f");
    let proto = &program.protos[pid];
    let reachable = reachable_ips(proto).expect("f is eligible");
    let (starts, after_inlined) = block_starts(&program, proto, &reachable);
    let mut entries = [starts, after_inlined].concat();
    entries.sort_unstable();
    (program, pid, entries)
}

/// The fact at the loop of `f` for its first local `x`, which starts as `init` and is changed by `step`.
fn fact_of_x(src: &str) -> Option<Num> {
    let (program, pid, starts) = blocks_of(src);
    let proto = &program.protos[pid];
    let reachable = reachable_ips(proto).expect("f is eligible");
    let header = (proto.code.iter().enumerate())
        .find_map(|(ip, op)| match op {
            Op::Jump(t) if *t <= ip => Some(*t),
            _ => None,
        })
        .expect("f has a loop");
    let x = (proto.code.iter())
        .find_map(|op| match op {
            Op::SetLocal(slot) => Some(*slot),
            _ => None,
        })
        .expect("f sets a local");
    facts(proto, &reachable, &starts)
        .get(&header)
        .and_then(|known| known.iter().find(|(slot, _)| *slot == x))
        .map(|&(_, num)| num)
}

/// Each way to write a local, the fact it leaves at the loop, and the interpreter's output. A result whose
/// type the ops do not prove (`n * 2`: `n` can be a float) must give no fact, or the entry test fails at
/// every step.
#[test]
fn facts_grid() {
    let int = Some(Num::Int);
    let float = Some(Num::Float);
    let rows = [
        ("1", "x = 5", int),
        ("1", "x += 1", int),
        ("1", "x = x * 3 % 1000", int),
        ("1", "x = -x", int),
        ("1", "x = (x & 7) | 8 ^ 1", int),
        ("1", "x = (x + 9) >> 1", int),
        ("1", "x = x / 2 + 40", int),
        ("1", "x += ints[i % 2]", int),
        ("1", "x = i", int),
        ("1", "x = x + ints[0] - ints[0]", int),
        ("1", "x = ints[i % 2]", None),
        ("1", "x = small(x)", None),
        ("1", "x = big + i", None),
        ("1", "x = big - i * 2", None),
        ("1", "x = 4611686018427387903 + i % 2", int),
        ("1.5", "x = 2.5", float),
        ("1.5", "x = x * 0.5 + 1.0", float),
        ("1.5", "x = -x", float),
        ("1.5", "x += floats[i % 2]", float),
        ("1.5", "x = x / 3.0 - 7.25", float),
        ("1.5", "x = 1e300", float),
        ("1.5", "x = x * 1e200 * 1e-200", float),
        ("1.5", "x = 0.0 * -1.0", float),
        ("1.5", "x = floats[i % 2]", None),
        ("1.5", "x = y * 2", None),
        ("1.5", "x = y * 0.5", None),
        ("1.5", "x += y * 2", float),
        ("1.5", "x += 1", float),
        ("1.5", "x = x * 2 - 1", float),
        ("1.5", "z := y * 2\n        x += z", float),
        ("1.5", "z := i * 2\n        x = z / x + i", float),
        ("1", "z := y * 2\n        x += i * 2", int),
        ("1.5", "x = i * 0.5", float),
        ("\"a\"", "x = \"b{i}\"", None),
        ("[1]", "x = [i]", None),
        ("P(1)", "x = 2 * 3 > 1 and i > 1 ? P(i) : x", None),
        ("true", "x = i > 50", None),
        (
            "1",
            "x = match e {\n            E.A(n): n\n            E.B(n, _): n\n        }",
            None,
        ),
    ];
    for (init, step, want) in rows {
        let step = match step.split_once(" ? ") {
            Some((_, arms)) => {
                let (yes, _) = arms.split_once(" : ").expect("two arms");
                format!("if i > 1 {{ x = {yes} }}")
            }
            None => step.to_string(),
        };
        let src = format!(
            "\
enum E {{
    A(int)
    B(int, int)
}}

struct P {{
    a: int
}}

fn small(a: int) -> int {{
    return a % 1000 + 1
}}

fn f(big: int, y: float, e: E, ints: List[int], floats: List[float]) {{
    x := {init}
    i := 0
    while i < 100 {{
        {step}
        i += 1
        if i % 25 == 0 {{ print(x) }}
    }}
    print(x, i)
}}

f(4611686018427387903, 2.5, E.B(4, 5), [3, 4], [0.25, 1e300])
f(7, -0.0, E.A(4), [4611686018427387904, -4611686018427387905], [-0.0, 1.0])
"
        );
        assert_eq!(fact_of_x(&src), want, "{init}: {step}");
        assert!(compiles(&src, "f"), "f is not compiled: {step}");
        both(&src);
    }
}

/// Leave a loop in each way at step 200, go on, and print each kind of local.
#[test]
fn every_exit_sees_current_locals() {
    let exits = [
        ("a failed int check", "z = f * two"),
        (
            "an overflow",
            "r := recover { n = 9223372036854775807 + n * n + 1 }\n            print(\"{r}\")",
        ),
        (
            "an int that needs a box",
            "n = 4611686018427387900 + n % 1000",
        ),
        (
            "a helper fault",
            "r := recover { n = l[99] }\n            print(\"{r}\")",
        ),
        (
            "a callee's fault",
            "r := recover { n = div(n, 0) }\n            print(\"{r}\")",
        ),
        ("a call", "n = div(n, 3)"),
        ("a call with a loop", "n = spin(n)"),
        (
            "an op of the interpreter",
            "t := (n, f)\n            n = t.0 + 1",
        ),
        ("a print", "print(n, f, s)"),
        ("a break", "break"),
        ("a continue", "i += 1\n            continue"),
        ("a return", "return show(n, f, big, wide, s, l, z)"),
        ("a new str", "s = \"{s}{n}\""),
    ];
    for (name, exit) in exits {
        for when in ["i == 200", "i % 3 == 0"] {
            let src = format!(
                "\
fn div(a: int, b: int) -> int {{
    t := 0
    for k in 0..2 {{ t += a / b }}
    return t
}}

fn spin(a: int) -> int {{
    t := a
    g := 0.5
    k := 0
    while k < 50 {{
        t += k
        g = g * 1.5 - g
        k += 1
    }}
    if g > 1.0 {{ return -1 }}
    return t
}}

fn show(n: int, f: float, big: int, wide: float, s: str, l: List[int], z: float) -> int {{
    print(n, f, big, wide, s, l, z)
    return n
}}

fn work(two: int) -> int {{
    n := 0
    f := 1.0
    z := 0.0
    big := 4611686018427387904
    wide := 1e300
    s := \"a\"
    l := [0]
    i := 0
    while i < 220 {{
        n += i
        f = f * 0.999 + 0.25
        big += 1
        wide = wide * 1.001
        l[0] = n
        if {when} {{
            {exit}
        }}
        n -= 3
        f -= 0.125
        i += 1
    }}
    print(i)
    return show(n, f, big, wide, s, l, z)
}}

print(work(2))
print(work(2))
"
            );
            assert!(compiles(&src, "work"), "work is not compiled: {name}");
            let (_, out) = both(&src);
            // One runner spends its budget, so the loops yield and enter again in their middle.
            assert_eq!(run_one(&src, true).0, out, "{name}, {when}, one runner");
        }
    }
}

/// [`every_exit_sees_current_locals`] for a collection at each safepoint.
#[test]
fn a_collection_keeps_the_locals_beside_known_numbers() {
    let src = "\
fn work() {
    n := 0
    f := 1.0
    wide := 1e300
    keep := [\"x\"]
    i := 0
    while i < 60 {
        n += i
        f = f * 0.5 + 1.0
        wide = wide * 1.5
        keep = [\"{n}\", \"{f}\"]
        i += 1
    }
    print(n, f, wide, keep)
}

work()
";
    let (interpreted, _, _) = run(src, false);
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let mut vm = Vm::new(Arc::clone(&program));
    vm.jit_shared = Some(Arc::new(SharedJit::new(program, 0)));
    vm.gc_stress = true;
    vm.jit_enabled = true;
    vm.run().expect("it runs");
    assert_eq!(vm.out, interpreted);
}

/// A loop over a boxed float goes back into compiled code after a yield, for its entry reads the box.
#[test]
fn a_boxed_float_does_not_keep_a_loop_out_of_compiled_code() {
    let src = "\
fn f(n: int) -> float {
    far := 1e300
    near := 1e-90
    i := 0
    while i < n {
        near = near + 1e-90
        if far < near { far = near }
        i += 1
    }
    return far + near
}

print(f(20000))
";
    let (interpreted, _, _) = run_one(src, false);
    let (compiled, _, bails) = run_one(src, true);
    assert_eq!(compiled, interpreted);
    assert_eq!(bails, 0);
}

/// One compiled function is entered with an int, a boxed int, a float and a boxed float.
#[test]
fn a_local_that_changes_type_at_entry() {
    let src = "\
fn go(x, k) {
    t := x
    i := 0
    while i < 3000 {
        t = t + k
        if t > k { i += 1 } else { i += 2 }
    }
    print(t, i)
}

go(1, 2)
go(4611686018427387900, 1)
go(4611686018427387904, 1)
go(1.5, 0.25)
go(1e300, 1e290)
go(-0.0, 0.0)
go(3, 4)
";
    assert!(compiles(src, "go"), "go is not compiled");
    let (_, out) = both(src);
    assert_eq!(run_one(src, true).0, out);
}

/// A boxed int is a known int: a loop beside one stays in compiled code, also after a yield.
#[test]
fn a_boxed_int_does_not_keep_a_loop_out_of_compiled_code() {
    let src = "\
fn f(n: int) -> int {
    big := 4611686018427387903
    big += 1
    low := 0 - big
    low -= 1
    t := 0
    i := 0
    while i < n {
        if low < i { t += i % 7 }
        i += 1
    }
    return t + big / 2 + low % 10
}

print(f(20000))
";
    let (interpreted, _, _) = run_one(src, false);
    let (compiled, _, bails) = run_one(src, true);
    assert_eq!(compiled, interpreted);
    // Only the step that makes the first box.
    assert_eq!(bails, 1);
}

/// Each op on a known int that needs a box, at the ends of the inline range and of `i64`.
#[test]
fn wide_ints_grid() {
    let ops = [
        "x + k",
        "x - k",
        "x * k",
        "x / k",
        "x % k",
        "x & k",
        "x | k",
        "x ^ k",
        "x >> 1",
        "x >> 0",
        "-x + k",
        "k - x",
        "k / x",
        "k % x",
        "m[x] + k",
        "l[x % 2] + k",
    ];
    let values = [
        "4611686018427387903",
        "4611686018427387904",
        "-4611686018427387904",
        "-4611686018427387905",
        "9223372036854775807",
        "-9223372036854775807 - 1",
    ];
    for op in ops {
        let mut src = format!(
            "\
fn f(start: int, by: int) {{
    m := {{4611686018427387904: 5, 1: 6}}
    l := [3, 4]
    x := 0
    x += start
    k := 0
    k += by
    y := 0
    less := 0
    i := 0
    while i < 6 {{
        r := recover {{
            y = {op}
        }}
        if i == 5 {{ print(\"{{r}} {{x < k}} {{x == k}} {{x * 0.5}} {{x}} {{y}}\") }}
        if x < y {{ less += 1 }}
        i += 1
    }}
    print(less)
}}

"
        );
        for x in values {
            for k in ["1", "-1", "2", "0", "4611686018427387904"] {
                src.push_str(&format!("f({x}, {k})\n"));
            }
        }
        assert!(compiles(&src, "f"), "f is not compiled: {op}");
        both(&src);
    }
}

/// `f` of `src` has some facts, not more than the limit, and the interpreter's output.
fn assert_limited(src: &str) {
    let (program, pid, starts) = blocks_of(src);
    let proto = &program.protos[pid];
    let reachable = reachable_ips(proto).expect("f is eligible");
    let known = facts(proto, &reachable, &starts);
    let count: usize = known.values().map(Vec::len).sum();
    assert!(count > 0 && count <= MAX_FACTS, "{count} facts");
    both(src);
}

/// Compile time grows with the number of facts, so a function with many locals and many blocks keeps only
/// the ones that its loops read most.
#[test]
fn the_facts_of_a_big_function_are_limited() {
    let mut src = String::from("fn f(n: int) {\n    i := 0\n");
    for v in 0..60 {
        src.push_str(&format!("    v{v} := {v}\n"));
    }
    src.push_str("    while i < n {\n        i += 1\n");
    for k in 0..300 {
        src.push_str(&format!(
            "        if i % {} == 0 {{ v{} += 1 }}\n",
            k + 2,
            k % 60
        ));
    }
    src.push_str("    }\n    print(i");
    for v in 0..60 {
        src.push_str(&format!(", v{v}"));
    }
    src.push_str(")\n}\n\nf(50)\n");
    assert_limited(&src);
}

/// A local that is over the limit alone does not take the facts of the others.
#[test]
fn a_local_over_the_limit_leaves_the_others_their_facts() {
    let mut src = String::from(
        "\
fn f(n: int) {
    s := 0
    i := 0
    while i < n {
        x := 0.0
        j := 0
        while j < 10 {
            x += 0.5
            j += 1
        }
        s += j
",
    );
    for k in 0..MAX_FACTS {
        src.push_str(&format!("        if i == {k} {{ print(x) }}\n"));
    }
    src.push_str("        i += 1\n    }\n    print(s)\n}\n\nf(5)\n");
    assert_limited(&src);
}

/// A worker catches a panic and goes on, so a compile that panics in the middle of a body must leave nothing
/// behind for the next one.
#[test]
fn a_compile_that_panics_does_not_break_the_next_one() {
    let src = "\
fn bad(n: int) -> int {
    i := 0
    while i < n { i += 1 }
    return i
}

fn good(n: int) -> int {
    i := 0
    while i < n { i += 1 }
    return i
}

print(bad(3), good(3))
";
    let mut program = crate::compiler::compile_source(src).expect("compiles");
    let pid = |name: &str| (program.protos.iter().position(|p| p.name == name)).expect("a proto");
    let (bad, good) = (pid("bad"), pid("good"));
    // A bug of the compiler: an op that names a local the frame does not have.
    for op in &mut program.protos[bad].code {
        if let Op::GetLocal(slot) = op {
            *slot = 1000;
        }
    }
    let mut jit = standalone(&Arc::new(program));
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| jit.entry(bad)));
    assert!(panicked.is_err(), "the broken body compiled");
    assert!(jit.entry(good).is_some(), "good is not compiled");
}
