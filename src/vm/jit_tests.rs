//! JIT tests (extracted from `jit.rs`; `super` is the `jit` module).
//! The shared-module test and every lowering/parity case stay next to the engine they pin.

use super::*;

/// A `Jit` over its own shared state: a compile-only test does not need a run's `Vm`.
fn standalone(program: &Arc<Program>) -> Jit {
    Jit::new(Arc::new(SharedJit::new(Arc::clone(program), 0)))
}

fn run_vm(src: &str, jit: bool) -> Vm {
    run_vm_at(src, jit, 0)
}

/// [`run_vm`] at a given heat threshold (`0` compiles on the first entry).
fn run_vm_at(src: &str, jit: bool, hot: u32) -> Vm {
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let mut vm = Vm::new(Arc::clone(&program));
    vm.jit_shared = Some(Arc::new(SharedJit::new(program, hot)));
    // The `jit` feature turns the engine on; this test needs the interpreter too, so it flips
    // the one bit directly (a child module of `vm` may read its private field).
    vm.jit_enabled = jit;
    let result = vm.run();
    assert!(result.is_ok(), "run failed: {:?}", result.err());
    vm
}

fn run(src: &str, jit: bool) -> (Vec<u8>, usize, usize) {
    let vm = run_vm(src, jit);
    let runs = vm.jit_runs.load(std::sync::atomic::Ordering::Relaxed);
    let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
    (vm.out, runs, bails)
}

/// One-runner run (`Vm::run_one_worker`): the JIT reduction charge is armed whatever the host's
/// core count, so budget slices fire deterministically.
fn run_one(src: &str, jit: bool) -> (Vec<u8>, usize, usize) {
    let program = crate::compiler::compile_source(src).expect("compiles");
    let mut vm = Vm::new(Arc::new(program));
    vm.jit_enabled = jit;
    let result = vm.run_one_worker();
    assert!(result.is_ok(), "run failed: {:?}", result.err());
    let runs = vm.jit_runs.load(std::sync::atomic::Ordering::Relaxed);
    let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
    (vm.out, runs, bails)
}

/// A compiled run plus the run's method-table resolution count.
fn run_counted(src: &str) -> (Vec<u8>, usize, usize, u32) {
    let vm = run_vm(src, true);
    let runs = vm.jit_runs.load(std::sync::atomic::Ordering::Relaxed);
    let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
    let calls = vm
        .method_entry_calls
        .load(std::sync::atomic::Ordering::Relaxed) as u32;
    (vm.out, runs, bails, calls)
}

/// A compiled run plus the run's inlined-method-call count.
fn run_inline(src: &str) -> (Vec<u8>, usize, usize, u32) {
    let vm = run_vm(src, true);
    let runs = vm.jit_runs.load(std::sync::atomic::Ordering::Relaxed);
    let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
    let inlined = vm
        .inline_method_calls
        .load(std::sync::atomic::Ordering::Relaxed) as u32;
    (vm.out, runs, bails, inlined)
}

/// Run and return the fault instead of asserting success. The compiled helper's failure is a
/// deopt, so the interpreter must raise the same `(message, span)` it raises alone.
fn run_err(src: &str, jit: bool) -> (Option<(String, crate::lexer::Span)>, usize) {
    let program = crate::compiler::compile_source(src).expect("compiles");
    let mut vm = Vm::new(Arc::new(program));
    vm.jit_enabled = jit;
    let err = vm.run().err().map(|e| (e.message, e.span));
    let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
    (err, bails)
}

/// Whether the named proto is eligible (a refused op would make it ineligible).
fn compiles(src: &str, name: &str) -> bool {
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let pid = program
        .protos
        .iter()
        .position(|p| p.name == name)
        .unwrap_or_else(|| panic!("no proto named {name}"));
    let mut jit = standalone(&program);
    jit.entry(pid).is_some()
}

#[test]
fn fib_is_byte_identical_to_the_interpreter() {
    let src = "\
fn fib(n: int) -> int {
    if n < 2 {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}

print(fib(20))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the JIT did not run fib");
    // At ONE runner (`worker_count() == 1`) the call tick charges the reduction budget and a
    // spent budget yields the chain in place (`CALL_YIELD`, Task 3's one-runner test owns
    // that); elsewhere a deopt is a bug.
    if super::worker_count() > 1 {
        assert_eq!(bails, 0, "fib deopted; the compiled body must run");
    }
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "6765\n");
}

/// The lean fast check in `run_compiled` must never skip the depth guard's refusal: a compiled
/// call chain raises the one depth error, with the interpreter's message and span.
#[test]
fn a_compiled_call_chain_raises_the_same_depth_error() {
    let src = "\
fn down(n: int) -> int {
    return down(n + 1)
}

print(down(0))
";
    let (interpreted, _) = run_err(src, false);
    let (compiled, _) = run_err(src, true);
    let interpreted = interpreted.expect("the interpreter must hit the depth cap");
    assert!(
        interpreted.0.contains("maximum call depth"),
        "{}",
        interpreted.0
    );
    assert_eq!(
        compiled.expect("the compiled chain must hit the depth cap"),
        interpreted
    );
}

/// Every lowered op family is reachable from a compiled proto. The named helper must be
/// eligible (a refused op would make it ineligible), the program must match the interpreter
/// byte for byte, and compiled code must actually run.
#[test]
fn every_lowered_op_family_compiles_and_matches() {
    for (family, src) in [
        (
            "add/sub/mul",
            "fn op(a: int, b: int) -> int {\n    return a + b * 2 - 1\n}\nprint(op(3, 4))\n",
        ),
        (
            "div",
            "fn op(a: int, b: int) -> int {\n    return a / b\n}\nprint(op(-7, 2))\n",
        ),
        (
            "mod",
            "fn op(a: int, b: int) -> int {\n    return a % b\n}\nprint(op(-7, 2))\n",
        ),
        (
            "lt",
            "fn op(a: int, b: int) -> bool {\n    return a < b\n}\nprint(op(3, 5))\n",
        ),
        (
            "lte",
            "fn op(a: int, b: int) -> bool {\n    return a <= b\n}\nprint(op(5, 5))\n",
        ),
        (
            "gt",
            "fn op(a: int, b: int) -> bool {\n    return a > b\n}\nprint(op(5, 3))\n",
        ),
        (
            "gte",
            "fn op(a: int, b: int) -> bool {\n    return a >= b\n}\nprint(op(5, 5))\n",
        ),
        (
            "eq",
            "fn op(a: int, b: int) -> bool {\n    return a == b\n}\nprint(op(4, 4))\n",
        ),
        (
            "as_bool/inc_local/back-edge",
            "fn op(n: int) -> int {\n    i := 0\n    while i < n {\n        i += 1\n    }\n    return i\n}\nprint(op(7))\n",
        ),
        (
            "set_local/true/false/jump_if_false",
            "fn op(a: int) -> bool {\n    x := a > 0\n    if x {\n        return true\n    }\n    return false\n}\nprint(op(1))\nprint(op(-1))\n",
        ),
        (
            "call_print/pop",
            "fn op(a: int) {\n    print(a)\n}\nop(9)\n",
        ),
        (
            "list push/len",
            "fn op(n: int) -> int {\n    xs: List[int] = []\n    i := 0\n    while i < n {\n        xs.push(i)\n        i += 1\n    }\n    return xs.len()\n}\n_m := {1: 2}\nprint(op(5))\n",
        ),
        (
            "list for",
            "fn op(xs: List[int]) -> int {\n    total := 0\n    for x in xs {\n        total += x\n    }\n    return total\n}\n_m := {1: 2}\nprint(op([1, 2, 3]))\n",
        ),
        (
            "interpolation",
            "fn op(i: int) -> int {\n    s := \"item-{i}\"\n    return s.len()\n}\n_m := {1: 2}\nprint(op(7))\n",
        ),
        (
            "cross-proto call",
            "fn inc(a: int) -> int {\n    return a + 1\n}\nfn op() -> int {\n    return inc(41)\n}\nprint(op())\n",
        ),
        (
            "as_int/range for",
            "fn op(n: int) -> int {\n    t := 0\n    for i in 0..n {\n        t += i\n    }\n    return t\n}\nprint(op(9))\n",
        ),
        (
            "not",
            "fn op(a: bool) -> bool {\n    return not a\n}\nprint(op(true))\nprint(op(false))\n",
        ),
        (
            "neg",
            "fn op(a: int) -> int {\n    return -a\n}\nprint(op(7))\nprint(op(-7))\nprint(op(0))\n",
        ),
        (
            "bit and/or/xor",
            "fn op(a: int, b: int) -> int {\n    return (a & b) * 10000 + (a | b) * 100 + (a ^ b)\n}\nprint(op(12, 10))\nprint(op(-12, 10))\n",
        ),
        (
            "shr",
            "fn op(a: int, b: int) -> int {\n    return a >> b\n}\nprint(op(1000, 3))\nprint(op(-1000, 3))\nprint(op(-1, 63))\n",
        ),
        (
            "and/or",
            "fn op(a: int, b: int) -> bool {\n    return (a > 0 and b > 0) or a == b\n}\nprint(op(1, 1))\nprint(op(1, -1))\nprint(op(-1, -1))\nprint(op(-1, 1))\n",
        ),
        (
            "dup2 (item +=)",
            "fn op(xs: List[int]) -> int {\n    xs[1] += 5\n    xs[0] -= 1\n    return xs[0] * 100 + xs[1]\n}\nfn main() {\n    print(op([1, 2]))\n}\n_m := {1: 2}\nmain()\n",
        ),
        (
            "dup (field +=)",
            "struct C {\n    a: int\n}\nfn op(c: C) -> int {\n    c.a += 5\n    return c.a\n}\n_m := {1: 2}\nprint(op(C(3)))\n",
        ),
        (
            "global write",
            "g := 1\nfn op(n: int) -> int {\n    i := 0\n    while i < n {\n        g += i\n        i += 1\n    }\n    return g\n}\n_m := {1: 2}\nprint(op(5))\nprint(g)\n",
        ),
        (
            "const float",
            "fn op(a: int) -> float {\n    if a > 0 {\n        return 1.5\n    }\n    return -2.25\n}\nprint(op(1))\nprint(op(0))\n",
        ),
        (
            "eq on str/bool/None/float",
            "fn op(a: str, b: bool, c: int?, e: int?, d: float) -> int {\n    n := 0\n    if a == \"x\" {\n        n += 1\n    }\n    if b != true {\n        n += 10\n    }\n    if c == e {\n        n += 100\n    }\n    if d == 0.5 {\n        n += 1000\n    }\n    return n\n}\nprint(op(\"x\", false, None, None, 0.5))\nprint(op(\"y\", true, 3, None, 0.25))\n",
        ),
    ] {
        let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
        let pid = program
            .protos
            .iter()
            .position(|p| p.name == "op")
            .unwrap_or_else(|| panic!("{family}: no proto named op"));
        let mut jit = standalone(&program);
        assert!(jit.entry(pid).is_some(), "{family}: op is not compiled");
        let (interpreted, _, _) = run(src, false);
        let (compiled, runs, bails) = run(src, true);
        assert!(runs > 0, "{family}: compiled code never ran");
        assert_eq!(bails, 0, "{family}: a deopt; the compiled body must run");
        assert_eq!(compiled, interpreted, "{family}: output differs");
    }
}

/// A native method resolves once per call and the site keeps the entry. `host_method` used to
/// match the `MethodEntry::Native` arm and then pass only `(recv, method)` to
/// `jit_native_method`, which resolved the same entry again: every `push`/`len`/`join` paid two
/// table reads. Five pushes at one site and one `len` of a map now resolve twice in total.
#[test]
fn a_native_method_resolves_once_per_call() {
    let src = "\
fn op(n: int, m: Map[int, int]) -> int {
    xs: List[int] = []
    i := 0
    while i < n {
        xs.push(i)
        i += 1
    }
    return m.len()
}
print(op(5, {1: 2}))
";
    let (out, runs, bails, calls) = run_counted(src);
    assert!(runs > 0, "compiled code never ran");
    assert_eq!(
        bails, 0,
        "a deopt would re-run the calls in the interpreter"
    );
    assert_eq!(out, b"1\n");
    assert_eq!(
        calls, 2,
        "one push site + one len site, one resolution each"
    );
}

/// A `CallMethod` site keeps one resolved entry per receiver shape, the way the interpreter's
/// method IC keeps its ways. The compiled path used to resolve on every call (`method_entry` plus
/// the entry lookup and effects read).
#[test]
fn a_megamorphic_method_site_resolves_once_per_shape() {
    let src = "\
protocol Shape {
    fn area(self) -> int
}

struct Sq(Shape) {
    s: int

    fn area(self) -> int {
        return self.s * self.s
    }
}

struct Rect(Shape) {
    w: int
    h: int

    fn area(self) -> int {
        return self.w * self.h
    }
}

fn pair(a: Shape, b: Shape) -> int {
    return a.area() + b.area()
}

fn op() -> int {
    a: Shape = Sq(3)
    b: Shape = Rect(2, 4)
    return pair(a, b) + pair(b, a)
}

print(op())
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails, calls) = run_counted(src);
    assert!(runs > 0, "compiled code never ran");
    assert_eq!(
        bails, 0,
        "a deopt would re-run the calls in the interpreter"
    );
    assert_eq!(compiled, interpreted);
    assert_eq!(compiled, b"34\n");
    // The swapped second call makes EACH `area()` site see both shapes: a cache keyed by the method
    // alone would run the wrong body and change the sum. Two shapes at two sites resolve four times.
    assert_eq!(calls, 4, "one resolution per (site, shape)");
}

/// C1 — a callee that writes a parameter leaves the changed word in its slot. After a deopt the
/// interpreter goes on with that word; it does not run the write again.
#[test]
fn a_callee_that_mutates_a_parameter_goes_on_after_a_deopt() {
    let src = "\
fn bump(a: int) -> int {
    a += 100
    return 4611686018427387904 + a
}

fn caller() -> int {
    return bump(5)
}

print(caller())
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the call chain never entered compiled code");
    assert!(bails > 0, "the wide add must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "4611686018427388009\n"
    );
}

/// C3 — a callee that prints and then deopts keeps its frame: the interpreter goes on at the op
/// that deopted, so the output appears once.
#[test]
fn a_printing_callee_that_deopts_prints_once() {
    let src = "\
fn g(a: int) -> int {
    print(1)
    return 4611686018427387904 + a
}

fn h() -> int {
    return g(5)
}

print(h())
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the call chain never entered compiled code");
    assert!(bails > 0, "the wide add must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "1\n4611686018427387909\n"
    );
}

#[test]
fn a_non_int_argument_deopts_at_the_op() {
    let src = "\
fn add_one(x) -> int {
    return x + 1
}

print(add_one([1.5][0]))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, bails) = run(src, true);
    assert!(bails > 0, "the float add must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "2.5\n");
}

/// Task 2 — a float, a string, `None` and a boxed int all cross a compiled call. Each `id*`
/// proto only reads a slot and returns it, so no call leaves compiled code.
#[test]
fn non_int_arguments_flow_through_compiled_code() {
    let src = "\
big := 4611686018427387904
fn idf(x: float) -> float {
    return x
}
fn ids(x: str) -> str {
    return x
}
fn idn(x: int?) -> int? {
    return x
}
fn idi(x: int) -> int {
    return x
}

fn calls() -> (float, str, int?, int) {
    return (idf(1.5), ids(\"hi\"), idn(None), idi(big))
}

f, s, n, i := calls()
print(f)
print(s)
print(n)
print(i)
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "compiled code never ran");
    assert_eq!(
        bails, 0,
        "a call with a non-int argument left compiled code"
    );
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "1.5\nhi\nNone\n4611686018427387904\n"
    );
}

/// A `defer` drain runs on the VM's own trampoline frame (`DRAIN_PROTO`, which is above every
/// `Program::protos` index) and starts at `ip == 0`. The JIT must refuse that id, not index
/// `funcs` with it.
#[test]
fn the_defer_drain_trampoline_is_refused() {
    let src = "\
fn f() {
    defer print(\"d\")
    print(\"b\")
}

f()
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, _bails) = run(src, true);
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "b\nd\n");
}

/// The root `Vm` makes the run's one table, `spawn_worker` clones it, and every `Jit` over that
/// table shares one eligibility scan and one compiled entry. Deleting either production site
/// (`Vm::new`'s creation or the worker clone) fails this test: the JIT would build its own table
/// and compile its own copy. `Vm::new` makes the table unconditionally, so `CHEZZI_JIT=0` only
/// leaves it empty and unused.
#[test]
fn one_module_serves_every_vm_of_the_run() {
    let src = "\
fn fib(n: int) -> int {
    if n < 2 {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}

fn generates() -> Iterator[int] {
    yield 1
}

print(fib(10))
";
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let pid = program
        .protos
        .iter()
        .position(|p| p.name == "fib")
        .expect("fib proto");
    let ineligible = program
        .protos
        .iter()
        .position(|p| p.name == "generates")
        .expect("generator proto");
    let root = Vm::new(Arc::clone(&program));
    let shared = Arc::clone(
        root.jit_shared
            .as_ref()
            .expect("the root makes the run's JIT table"),
    );
    let worker = root.spawn_worker();
    let worker_shared = worker
        .jit_shared
        .as_ref()
        .expect("a worker shares the run's JIT table");
    assert!(
        Arc::ptr_eq(&shared, worker_shared),
        "a worker built its own JIT table"
    );
    let mut a = Jit::new(Arc::clone(&shared));
    let mut b = Jit::new(Arc::clone(&shared));
    let first = a.entry(pid).expect("fib is compiled");
    let second = b.entry(pid).expect("fib is compiled");
    assert_eq!(
        first, second,
        "the second JIT compiled its own copy instead of sharing the run's entry"
    );
    assert!(a.entry(ineligible).is_none(), "a generator refuses");
    assert!(
        b.entry(ineligible).is_none(),
        "the shared refusal is reused"
    );
    assert_eq!(
        shared.scans.load(Ordering::Relaxed),
        2,
        "the run scanned a proto more than once"
    );
}

/// Two threads ask one run's table for the same proto at once: the mutex scans and compiles it
/// once and both get that one entry. Also exercises the `Send`/`Sync` promise the sharing makes.
#[test]
fn two_threads_compile_one_proto_once() {
    let src = "\
fn fib(n: int) -> int {
    if n < 2 {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}

print(fib(10))
";
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let pid = program
        .protos
        .iter()
        .position(|p| p.name == "fib")
        .expect("fib proto");
    let shared = Arc::new(SharedJit::new(Arc::clone(&program), 0));
    let a = Jit::new(Arc::clone(&shared));
    let b = Jit::new(Arc::clone(&shared));
    let (first, second) = std::thread::scope(|s| {
        let t1 = s.spawn(move || {
            let mut jit = a;
            jit.entry(pid).map(|ptr| ptr as usize)
        });
        let t2 = s.spawn(move || {
            let mut jit = b;
            jit.entry(pid).map(|ptr| ptr as usize)
        });
        (t1.join().expect("thread 1"), t2.join().expect("thread 2"))
    });
    assert!(first.is_some(), "fib is compiled");
    assert_eq!(first, second, "the threads got different entries");
    assert_eq!(
        shared.scans.load(Ordering::Relaxed),
        1,
        "the proto was scanned twice"
    );
}

/// Task 2: a map loop (`NewMap`, `SetIndex`, map `GetIndex`) compiles as one body and never
/// deopts. The loop writes then reads the same keys, so a lost store or a wrong probe shows up.
#[test]
fn a_map_loop_compiles_with_zero_bails() {
    let src = "\
fn fill(n: int) -> int {
    m: Map[int, int] = {}
    i := 0
    while i < n {
        m[i] = i * 2
        i += 1
    }
    total := 0
    j := 0
    while j < n {
        total += m[j]
        j += 1
    }
    return total + m[0]
}

print(fill(1000))
";
    assert!(compiles(src, "fill"), "the map loop is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the map loop did not reach the JIT");
    // At ONE runner the back-edge tick can spend the reduction budget and yield (the
    // interpreter's own fairness rule); elsewhere a deopt is a bug.
    if super::worker_count() > 1 {
        assert_eq!(bails, 0, "the map loop deopted; it must run compiled");
    }
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "999000\n");
}

/// A missing map key faults through the helper's deopt: the interpreter must raise the identical
/// `(message, span)` it raises with the JIT off.
#[test]
fn a_missing_map_key_deopts_to_the_same_fault() {
    let src = "\
fn lookup(m: Map[int, int], k: int) -> int {
    return m[k]
}

print(lookup({1: 2}, 9))
";
    let (interpreted, _) = run_err(src, false);
    assert!(interpreted.is_some(), "a missing map key must fault");
    let (compiled, _) = run_err(src, true);
    assert_eq!(compiled, interpreted);
}

/// A string-keyed map read and write run compiled and match the interpreter, and a missing string
/// key faults identically. The compiled get takes a direct map path (no generic index dispatch).
#[test]
fn a_string_key_map_runs_compiled_and_matches() {
    let src = "\
fn op(n: int) -> int {
    m: Map[str, int] = {}
    i := 0
    while i < n {
        m[\"k{i}\"] = i
        i += 1
    }
    total := 0
    j := 0
    while j < n {
        total += m[\"k{j}\"]
        j += 1
    }
    return total
}
print(op(6))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, _bails) = run(src, true);
    assert!(runs > 0, "the map loop did not reach the JIT");
    assert_eq!(compiled, interpreted);
    assert_eq!(compiled, b"15\n");

    let miss = "\
fn op() -> int {
    m: Map[str, int] = {}
    m[\"a\"] = 1
    return m[\"b\"]
}
print(op())
";
    let (interpreted, _) = run_err(miss, false);
    assert!(interpreted.is_some(), "a missing string key must fault");
    let (compiled, _) = run_err(miss, true);
    assert_eq!(compiled, interpreted);
}

/// A callee that builds a map literal is direct-called: the caller's `Call` does not deopt.
#[test]
fn a_map_literal_callee_is_direct_called() {
    let src = "\
fn build(k: int, v: int) -> Map[int, int] {
    return {k: v}
}

fn use() -> int {
    m := build(7, 9)
    return m[7]
}

print(use())
";
    assert!(compiles(src, "build"), "the map builder is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the call chain never entered compiled code");
    assert_eq!(bails, 0, "a map-building callee must be direct-called");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "9\n");
}

/// Task 3: a megamorphic protocol call site (`CallHook` -> user `area` methods across several
/// struct layouts) compiles as one body and never deopts.
#[test]
fn poly_method_compiles_with_zero_bails() {
    let src = "\
protocol Shape {
    fn area(self) -> int
}

struct Sq(Shape) {
    s: int

    fn area(self) -> int {
        return self.s * self.s
    }
}

struct Rect(Shape) {
    w: int
    h: int

    fn area(self) -> int {
        return self.w * self.h
    }
}

fn total_area(shapes: List[Shape]) -> int {
    acc := 0
    for s in shapes {
        acc = acc + s.area()
    }
    return acc
}

fn main() {
    shapes: List[Shape] = []
    shapes.push(Sq(3))
    shapes.push(Rect(2, 4))
    total := 0
    i := 0
    while i < 10000 {
        total = total + total_area(shapes)
        i += 1
    }
    print(total)
}

main()
";
    assert!(
        compiles(src, "total_area"),
        "the method loop is not compiled"
    );
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the method loop did not reach the JIT");
    // The nested back-edge budget rung yields in place since 2026-12-09 (`jit_back_edge`), so
    // any deopt here means a method call is deopting on every loop.
    assert_eq!(
        bails, 0,
        "the method loop deopted {bails} times; it must run compiled"
    );
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "170000\n");
}

/// Task 2 — a small pure method body is lowered into the caller behind the site's pid compare.
/// Four protocol implementors at one site inline, the loop never deopts, and the test-only
/// `inline_method_calls` counter proves the bodies ran inline (it is 0 before the change).
#[test]
fn a_pure_method_site_inlines_with_zero_deopts() {
    let src = "\
protocol Shape {
    fn area(self) -> int
}

struct Sq(Shape) {
    s: int

    fn area(self) -> int {
        return self.s * self.s
    }
}

struct Rect(Shape) {
    w: int
    h: int

    fn area(self) -> int {
        return self.w * self.h
    }
}

struct Tri(Shape) {
    b: int
    hh: int

    fn area(self) -> int {
        return self.b * self.hh / 2
    }
}

struct Circ(Shape) {
    r: int

    fn area(self) -> int {
        return self.r + self.r + 1
    }
}

fn total_area(shapes: List[Shape]) -> int {
    acc := 0
    for s in shapes {
        acc = acc + s.area()
    }
    return acc
}

fn main() {
    shapes: List[Shape] = []
    shapes.push(Sq(3))
    shapes.push(Rect(2, 4))
    shapes.push(Tri(4, 5))
    shapes.push(Circ(3))
    total := 0
    i := 0
    while i < 2000 {
        total = total + total_area(shapes)
        i += 1
    }
    print(total)
}

main()
";
    assert!(
        compiles(src, "total_area"),
        "the method loop is not compiled"
    );
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails, inlined) = run_inline(src);
    assert!(runs > 0, "the method loop did not reach the JIT");
    assert_eq!(
        bails, 0,
        "the inlined method loop deopted {bails} times; it must run compiled"
    );
    assert!(
        inlined > 0,
        "no method body was inlined at the call site (counter 0)"
    );
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "68000\n");
}

/// Task 4 — a `!=` body inlines: `NotEq` is admitted by `inline_body` and, since Task 4, by
/// `op_class` too, so the standalone compile the dispatch cache needs succeeds. Before that
/// every call deopted at dispatch (counter 0). Now the loop never deopts and matches the
/// interpreter.
#[test]
fn a_not_equal_body_inlines_with_zero_deopts() {
    let src = "\
struct P {
    n: int

    fn differ(self, k: int) -> bool {
        return self.n != k
    }
}

fn count(p: P, limit: int) -> int {
    total := 0
    i := 0
    while i < limit {
        if p.differ(i) {
            total += 1
        }
        i += 1
    }
    return total
}

print(count(P(500), 1000))
";
    assert!(
        compiles(src, "count"),
        "the loop calling differ is not compiled"
    );
    assert!(compiles(src, "differ"), "the != body is not eligible");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails, inlined) = run_inline(src);
    assert!(runs > 0, "the loop did not reach the JIT");
    assert_eq!(bails, 0, "the != body deopted {bails} times");
    assert!(
        inlined > 0,
        "the != body was not inlined at the call site (counter 0)"
    );
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "999\n");
}

/// Task 2 — a faulting op inside an inlined body deopts to the *call* op: the operand stack is
/// truncated back to `[recv, args…]` and the interpreter re-runs the call, raising the identical
/// `(message, span)` it raises with the JIT off. A division by zero is the in-body fault (the
/// protocol-default-missing-field source is rejected by the checker).
#[test]
fn a_faulting_field_in_an_inlined_body_deopts_to_the_call() {
    let src = "\
struct D {
    n: int

    fn div(self, k: int) -> int {
        return self.n / k
    }
}

fn call(d: D, k: int) -> int {
    return d.div(k)
}

fn main() {
    print(call(D(6), 2))
    print(call(D(6), 0))
}

main()
";
    assert!(
        compiles(src, "call"),
        "the method call site is not compiled"
    );
    let (interpreted, interpreted_bails) = run_err(src, false);
    assert!(interpreted.is_some(), "dividing by zero must fault");
    assert_eq!(interpreted_bails, 0, "the interpreter never deopts");
    let (compiled, compiled_bails) = run_err(src, true);
    assert!(
        compiled_bails > 0,
        "the inlined body must deopt at the call"
    );
    assert_eq!(compiled, interpreted);
}

/// Task 4 — a builtin receiver at the same method id keeps the site on the generic helper path:
/// `len` resolves to a native on the `str` row, so `MethodTable::implementors` returns `None` (a
/// row outside the implementor set resolves the method) and neither the `Box` nor the `str` site
/// inlines. Both run through `host_method` (a compiled struct body, the native seam for `str`),
/// the inline counter stays 0, no site deopts, and the output matches the interpreter.
#[test]
fn a_shape_outside_the_inline_set_bails_and_matches() {
    let src = "\
struct Box {
    n: int

    fn len(self) -> int {
        return self.n
    }
}

fn box_len(b: Box) -> int {
    return b.len()
}

fn str_len(s: str) -> int {
    return s.len()
}

fn main() {
    total := 0
    i := 0
    while i < 100 {
        total = total + box_len(Box(2))
        i += 1
    }
    print(total)
    print(str_len(\"abc\"))
}

main()
";
    assert!(
        compiles(src, "box_len"),
        "the struct len site is not compiled"
    );
    assert!(compiles(src, "str_len"), "the str len site is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails, inlined) = run_inline(src);
    assert!(runs > 0, "the method sites did not reach the JIT");
    assert_eq!(
        inlined, 0,
        "a method id with a native row must keep the generic helper path"
    );
    assert_eq!(bails, 0, "both len sites must run without a deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "200\n3\n");
}

/// Task 2 — at one runner the dispatch helper's budget charge runs out at an inlined call. The
/// frame must park at the call and re-enter compiled on the next slice, so `bails` stays 0 and
/// the loop terminates with the interpreter's result.
#[test]
fn a_spent_budget_yields_at_an_inlined_call() {
    let src = "\
struct C {
    n: int

    fn plus(self, k: int) -> int {
        return self.n + k
    }
}

fn main() {
    c := C(1)
    total := 0
    i := 0
    while i < 50000 {
        total = total + c.plus(2)
        i += 1
    }
    print(total)
}

main()
";
    assert!(
        compiles(src, "main"),
        "the loop calling plus is not compiled"
    );
    let (interpreted, _, _) = run_one(src, false);
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let mut vm = Vm::new(program);
    vm.jit_enabled = true;
    vm.run_one_worker().expect("run succeeds");
    let compiled = vm.out;
    let runs = vm.jit_runs.load(std::sync::atomic::Ordering::Relaxed);
    let bails = vm.jit_bails.load(std::sync::atomic::Ordering::Relaxed);
    let inlined = vm
        .inline_method_calls
        .load(std::sync::atomic::Ordering::Relaxed);
    assert!(runs > 0, "the compiled loop never re-entered");
    assert!(inlined > 0, "the plus body was not inlined");
    assert_eq!(
        bails, 0,
        "a spent budget deopted {bails} times (runs={runs}); it must yield and re-enter"
    );
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "150000\n");
}

/// Task 2 — a method body that contains a call is never inlined; a deep recursion through it
/// still raises the one maximum-depth error at the same point under both engines.
#[test]
fn deep_recursion_through_a_method_still_errors() {
    let src = "\
struct Node {
    n: int

    fn down(self, k: int) -> int {
        return self.down(k + 1)
    }
}

fn main() {
    print(Node(0).down(0))
}

main()
";
    let (interpreted, _) = run_err(src, false);
    let interpreted = interpreted.expect("the interpreter must hit the depth cap");
    assert!(
        interpreted.0.contains("maximum call depth"),
        "{}",
        interpreted.0
    );
    let (compiled, _) = run_err(src, true);
    assert_eq!(
        compiled.expect("the compiled chain must hit the depth cap"),
        interpreted
    );
}

/// Task 4 — an inlined method call still charges the depth guard. `rec` is deliberately ineligible
/// for the JIT (unary `not`), so the recursion runs as interpreter frames; `call_probe` is entered
/// compiled at the cap and its pure `probe` body is inlined. At `call_depth == MAX_CALL_DEPTH` the
/// dispatch helper must refuse and deopt, so the interpreter raises the one `maximum call depth`
/// error at the same point. Before the guard the compiled inline dispatch skipped the check and
/// printed the value.
#[test]
fn a_pure_method_at_the_depth_cap_matches_the_interpreter() {
    let src = "\
struct D {
    n: int

    fn probe(self) -> int {
        return self.n
    }
}

fn call_probe(d: D) -> int {
    return d.probe()
}

fn rec(k: int) -> int {
    if not (k > 0) {
        return call_probe(D(7))
    }
    return rec(k - 1)
}

print(rec(9998))
";
    assert!(
        compiles(src, "call_probe"),
        "the helper with the inlined method site is not compiled"
    );
    let (interpreted, _) = run_err(src, false);
    let interpreted = interpreted.expect("the interpreter must hit the depth cap");
    assert!(
        interpreted.0.contains("maximum call depth"),
        "{}",
        interpreted.0
    );
    let (compiled, _) = run_err(src, true);
    assert_eq!(
        compiled.expect("the compiled inline dispatch must hit the depth cap"),
        interpreted
    );
}

/// A method that prints a string deopts at the print, before it writes. The interpreter goes on in
/// the method's own frame, so each call prints once.
#[test]
fn a_printing_method_deopts_and_prints_once() {
    let src = "\
struct P {
    n: int

    fn show(self) -> int {
        print(\"show {self.n}\")
        return self.n
    }
}

fn run(p: P, n: int) -> int {
    total := 0
    i := 0
    while i < n {
        total += p.show()
        i += 1
    }
    return total
}

print(run(P(3), 2))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, bails) = run(src, true);
    assert!(bails > 0, "the print of a string must deopt");
    assert_eq!(compiled, interpreted);
    let out = String::from_utf8(compiled).unwrap();
    assert_eq!(out.matches("show 3").count(), 2, "output replayed: {out}");
}

/// A method that faults is direct-called; its fault deopts at the method op, and the
/// interpreter raises the identical `(message, span)` it raises with the JIT off.
#[test]
fn a_struct_method_fault_deopts_and_matches_the_interpreter() {
    let src = "\
struct D {
    n: int

    fn div(self, k: int) -> int {
        return self.n / k
    }
}

fn call(d: D, k: int) -> int {
    return d.div(k)
}

print(call(D(1), 0))
";
    let (interpreted, _) = run_err(src, false);
    assert!(interpreted.is_some(), "dividing by zero must fault");
    let (compiled, _) = run_err(src, true);
    assert_eq!(compiled, interpreted);
}

/// Task 4: one `Call` site alternates two callees. A cache keyed on the site alone, or a stale
/// callee word, would call the wrong function, so every iteration must return its own callee's
/// value.
#[test]
fn a_call_site_with_two_callees_calls_the_right_one() {
    let src = "\
fn inc(x: int) -> int {
    return x + 1
}

fn dec(x: int) -> int {
    return x - 1
}

fn apply(f: fn(int) -> int, x: int) -> int {
    return f(x)
}

fn main() {
    total := 0
    i := 0
    while i < 10000 {
        total += apply(inc, i)
        total += apply(dec, i)
        i += 1
    }
    print(total)
}

main()
";
    assert!(
        compiles(src, "apply"),
        "the alternating call site is not compiled"
    );
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the call site did not reach the JIT");
    // At ONE runner the call tick charges the reduction budget and deopts at a spent budget (the
    // interpreter's own fairness rule); elsewhere a deopt is a bug.
    if super::worker_count() > 1 {
        assert_eq!(bails, 0, "the alternating call site deopted");
    }
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "99990000\n");
}

/// Task 6's acceptance: `benches/chz/loop.chz` and `primes.chz` compile (loop's `main`, the
/// whole `primes` inner loop). Compile-only; the parity gate runs the two benches on both
/// engines, and the debug build makes 20M interpreted iterations a slow unit test.
#[test]
fn the_hot_benches_compile() {
    for (file, names) in [
        ("loop.chz", &["main"][..]),
        ("list.chz", &["main"][..]),
        ("primes.chz", &["is_prime", "main"][..]),
        ("struct.chz", &["main"][..]),
        ("str.chz", &["main"][..]),
        ("map.chz", &["main"][..]),
        ("map_str.chz", &["main"][..]),
        ("poly_method.chz", &["total_area", "main"][..]),
    ] {
        let path = format!("{}/../../benches/chz/{file}", env!("CARGO_MANIFEST_DIR"));
        let src = std::fs::read_to_string(&path).expect("bench source");
        let program = Arc::new(crate::compiler::compile_source(&src).expect("bench compiles"));
        let mut jit = standalone(&program);
        for name in names {
            let pid = program
                .protos
                .iter()
                .position(|p| p.name == *name)
                .unwrap_or_else(|| panic!("{file}: no proto named {name}"));
            assert!(jit.entry(pid).is_some(), "{file}: {name} is not compiled");
        }
    }
}

/// Wave 1a: a struct constructor, field reads and field writes compile as one body. The loop
/// writes a field that the next iteration reads back, so a lost store shows up in the result.
#[test]
fn struct_fields_run_compiled_and_match() {
    let src = "\
struct Point {
    x: int
    y: int
}

fn shift(n: int) -> int {
    p := Point(1, 2)
    total := 0
    i := 0
    while i < n {
        total = total + p.x + p.y
        p.x = p.y
        p.y = total % 7
        i += 1
    }
    return total
}

fn diff(a: Point, b: Point) -> int {
    return a.x - b.x
}

# The two helpers below are the subject: `shift` and `diff` must compile as whole bodies. The
# top-level proto's own eligibility is not what this test pins.
tag := \"jit\"
print(tag.len())
_m := {1: 2}
print(shift(1000))
print(diff(Point(3, 2), Point(1, 9)))
";
    assert!(compiles(src, "shift"), "the struct loop is not compiled");
    assert!(compiles(src, "diff"), "the two-field read is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the struct loop did not reach the JIT");
    assert_eq!(bails, 0, "the struct loop deopted; it must run compiled");
    assert_eq!(compiled, interpreted);
    // `diff` is the regression shape: a second `GetField` runs while the first one's value
    // is still pending in SSA, so a result delivered through `vm.stack` would be popped in
    // the wrong order (it once returned -2 here).
    assert_eq!(String::from_utf8(compiled).unwrap(), "3\n6990\n2\n");
}

/// A direct call that deopts must not replay a heap write it already performed. The callee
/// writes `c.n`, then its wide add deopts; the interpreter goes on at that add, in the callee's own
/// frame. The counter is 1.
#[test]
fn a_direct_called_callee_that_wrote_a_field_does_not_replay() {
    let src = "\
struct Counter {
    n: int
}

fn bump(c: Counter, step: int) -> int {
    c.n = c.n + 1
    return c.n + step
}

fn outer(c: Counter, step: int) -> int {
    return bump(c, step)
}

fn main() {
    c := Counter(0)
    print(outer(c, 4611686018427387903))
    print(c.n)
}

main()
";
    assert!(compiles(src, "bump"), "bump is not compiled");
    assert!(compiles(src, "outer"), "outer is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, bails) = run(src, true);
    assert!(bails > 0, "the wide add must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "4611686018427387904\n1\n"
    );
}

/// A field write that the interpreter rejects (an `int8` field above its width) deopts from
/// compiled code and raises the interpreter's exact fault, at the same span.
#[test]
fn a_struct_field_fault_deopts_and_matches_the_interpreter() {
    let src = "\
import int8 from std.ffi

struct Narrow {
    a: int8
}

fn write(n: int) -> int {
    x := Narrow(0)
    x.a = n
    return x.a
}

write(300)
";
    assert!(compiles(src, "write"), "the field write is not compiled");
    let (interpreted, _) = run_err(src, false);
    let (compiled, bails) = run_err(src, true);
    assert!(bails > 0, "the bad field write must deopt");
    assert_eq!(compiled, interpreted);
}

#[test]
fn a_mutable_local_loop_runs_compiled_and_matches() {
    let src = "\
fn f(n: int) -> int {
    total := 0
    i := 0
    while i < n {
        total += i
        i += 1
    }
    return total
}

print(f(1000))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the loop did not reach the JIT");
    assert_eq!(bails, 0, "the loop deopted; it must run compiled");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "499500\n");
}

/// A deopt after the loop mutated `total` resumes at the failing op with the slots as the
/// compiled loop left them. `10 + 2^62` is a valid int the interpreter boxes; the JIT's inline
/// result is out of range, so it deopts at that op. A restart from ip 0 would add the loop
/// total a second time (`2^62 + 20`).
#[test]
fn a_bail_after_a_mutated_local_deopts_without_replaying() {
    let src = "\
fn f() -> int {
    total := 0
    i := 0
    while i < 5 {
        total += i
        i += 1
    }
    total += 4611686018427387904
    return total
}

print(f())
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, bails) = run(src, true);
    assert!(bails > 0, "the wide add must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "4611686018427387914\n"
    );
}

/// A deopt must not replay a side effect a compiled loop already produced. The loop prints,
/// then a wide `ConstInt` deopts; the interpreter resumes at that very instruction.
#[test]
fn a_deopt_does_not_replay_earlier_output() {
    let src = "\
fn f() -> int {
    i := 0
    while i < 3 {
        print(i)
        i += 1
    }
    return 4611686018427387904
}

f()
print(\"done\")
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, bails) = run(src, true);
    assert!(bails > 0, "the wide literal must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "0\n1\n2\ndone\n");
}

/// A loop longer than the reduction budget is compiled, yielded, and re-entered at its header
/// (`YIELD` → `CallFrame::jit_resume`), then returns through compiled code.
#[test]
fn a_loop_past_the_reduction_budget_still_returns_compiled() {
    let src = "\
fn f(n: int) -> int {
    total := 0
    i := 0
    while i < n {
        total += i
        i += 1
    }
    return total
}

print(f(10000))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the loop did not return through compiled code");
    assert_eq!(bails, 0, "the loop deopted; it must run compiled");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "49995000\n");
}

/// Task 1 repro — direct slot access. A compiled loop writes a local, prints (a zero-arg print
/// pushes its nil at the stack's end, so the push can grow `vm.stack` and move
/// `&mut stack[base]`) and writes again, then deopts on a wide literal after the loop. Every slot
/// access must use the re-derived base, and the deopt must resume with the loop's slot values
/// and no replayed output.
#[test]
fn a_printing_loop_mutates_locals_across_a_stack_growth() {
    let src = "\
fn f(n: int) -> int {
    total := 0
    i := 0
    while i < n {
        total += i
        print(total)
        print()
        i += 1
    }
    total += 4611686018427387904
    return total
}

print(f(5))
";
    assert!(compiles(src, "f"), "f is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the loop did not reach the JIT");
    assert!(bails > 0, "the wide literal after the loop must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "0\n\n1\n\n3\n\n6\n\n10\n\n4611686018427387914\n"
    );
}

/// Task 1 repro — a deopt inside a stack-form binop whose right operand is still in SSA and
/// whose left operand was popped from `vm.stack` (a call result). Subtraction is order
/// sensitive, so a swapped restore would print the positive result; the interpreter must resume
/// with both operands in their original order and box the wide difference once.
#[test]
fn a_mixed_ssa_and_stack_operand_deopt_restores_both() {
    let src = "\
fn one(a: int) -> int {
    return a
}

fn f() -> int {
    x := 4611686018427387903
    return one(-4611686018427387903) - x
}

print(f())
";
    assert!(compiles(src, "f"), "f is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the call chain never entered compiled code");
    assert!(bails > 0, "the mixed-operand subtract must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "-9223372036854775806\n"
    );
}

/// Task 1 repro — a deopt whose two operands were both popped from `vm.stack` (two call
/// results). The restore must push them bottom to top, the reverse of the pop order; a
/// non-reversed restore would compute the positive difference here.
#[test]
fn a_two_stack_operand_deopt_restores_both_in_order() {
    let src = "\
fn one(a: int) -> int {
    return a
}

fn f() -> int {
    return one(-4611686018427387903) - one(4611686018427387903)
}

print(f())
";
    assert!(compiles(src, "f"), "f is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "the call chain never entered compiled code");
    assert!(bails > 0, "the two-stack-operand subtract must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "-9223372036854775806\n"
    );
}

/// Task 3: at one runner a recursive callee spends the reduction budget mid-chain. The spent
/// budget must yield the fiber and re-enter the compiled chain at the call site, not unwind it:
/// compiled entries that deopt (`bails`) must not grow one per budget slice.
#[test]
fn a_spent_budget_yields_and_reenters_the_call_chain() {
    let src = "\
fn fib(n: int) -> int {
    if n < 2 {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}

print(fib(25))
";
    assert!(compiles(src, "fib"), "fib is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run_one(src, true);
    assert!(runs > 0, "the compiled chain never re-entered");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "75025\n");
    assert!(
        bails == 0,
        "a spent budget deopted {bails} times (runs={runs}); it must yield and re-enter"
    );
}

/// Task 4 regression (`poly_method`): at one runner the budget must be spent at `run_all`'s call
/// to a looping callee, where the slice ends inside `helper`'s loop — a *nested back-edge*, not a
/// call charge. A nested back-edge bail deopted the caller at its `CallProto` and evicted it from
/// compiled code for the rest of the run (915 ms vs 800 ms on the bench); it must yield the chain
/// in place like a call-charge exhaustion, so `bails` stays zero.
#[test]
fn a_nested_loop_back_edge_yields_instead_of_evicting_the_caller() {
    let src = "\
fn helper(n: int) -> int {
    total := 0
    i := 0
    while i < n {
        total = total + i
        i += 1
    }
    return total
}

fn run_all() -> int {
    acc := 0
    i := 0
    while i < 300 {
        acc = acc + helper(40)
        i += 1
    }
    return acc
}

print(run_all())
";
    assert!(compiles(src, "helper"), "helper is not compiled");
    assert!(compiles(src, "run_all"), "run_all is not compiled");
    let (interpreted, _, _) = run_one(src, false);
    let (compiled, runs, bails) = run_one(src, true);
    assert!(runs > 0, "the compiled chain never re-entered");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "234000\n");
    assert!(
        bails == 0,
        "a nested back-edge budget bail deopted {bails} times (runs={runs}); it must yield in place"
    );
}

/// Fairness shape that IS deterministic: `spin` recurses until the sibling-set flag flips.
/// The depth bound only caps frame depth (25, far from the call-depth cap while waiting out
/// the handover quantum); the call counter is the pin — exhausting the tree is ~2^26 calls,
/// but a budget handover lets the flag flip within a few slices, far under the threshold.
/// The chain never deopts to get there.
#[test]
fn a_sibling_job_runs_while_a_recursion_spins() {
    let src = "\
import Executor from std.concurrency.executor

fn spin(flag: List[int], n: int) -> int {
    if flag[0] == 1 {
        return 1
    }
    if n > 25 {
        return 1
    }
    return spin(flag, n + 1) + spin(flag, n + 1) + 1
}

fn flip(flag: List[int]) {
    flag[0] = 1
}

flag := [0]
ex := Executor.new(1)
_t := ex.submit(fn(_): flip(flag))
print(spin(flag, 0) < 20000000)
";
    let (interpreted, _, _) = run_one(src, false);
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let mut vm = Vm::new(Arc::clone(&program));
    vm.run_one_worker().expect("runs");
    assert_eq!(String::from_utf8(vm.out.clone()).unwrap(), "true\n");
    // The executor's own protos may deopt; the spin chain never does.
    let spin = program.protos.iter().position(|p| p.name == "spin");
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    let bails = shared.heat.bails[spin.expect("spin proto")].load(Ordering::Relaxed);
    assert_eq!(
        bails, 0,
        "the spinning recursion deopted; it must yield in place"
    );
    assert_eq!(vm.out, interpreted);
}

/// Task 4 — a bare module `fn` call lowers to `CallProto` (the proto id rides in the op, no callee
/// value); a call through a function VALUE (`fs[0](x)`) keeps `Op::Call`. Both run byte-identical
/// under the interpreter and the JIT.
#[test]
fn a_static_call_lowers_to_call_proto() {
    let src = "\
fn fib(n: int) -> int {
    if n < 2 {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}

print(fib(20))
";
    let program = crate::compiler::compile_source(src).expect("compiles");
    let pid = program
        .protos
        .iter()
        .position(|p| p.name == "fib")
        .expect("no proto named fib");
    assert!(
        program.protos[pid]
            .code
            .iter()
            .any(|op| matches!(op, Op::CallProto { proto, .. } if *proto == pid)),
        "fib's recursive call is not CallProto: {:?}",
        program.protos[pid].code
    );
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, _) = run(src, true);
    assert!(runs > 0, "fib never entered compiled code");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "6765\n");

    let hof = "\
fn first(fs: List[fn(int) -> int], x: int) -> int {
    return fs[0](x)
}

print(first([fn(a: int): a + 1], 4))
";
    let program = crate::compiler::compile_source(hof).expect("compiles");
    assert!(
        program
            .protos
            .iter()
            .any(|p| p.code.iter().any(|op| matches!(op, Op::Call(_)))),
        "a call through a function value must stay Op::Call"
    );
    let (interpreted, _, _) = run(hof, false);
    let (compiled, _, _) = run(hof, true);
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "5\n");
}

/// Task 4 — a static callee that deopts must hand the interpreter the `[args…]` stack the op
/// entered with (no callee word), so the re-run computes the same wide result.
#[test]
fn a_static_call_deopt_reruns_with_the_args_stack() {
    let src = "\
fn add(a: int, b: int) -> int {
    return a + b
}

fn f() -> int {
    return add(4611686018427387903, 4611686018427387901)
}

print(f())
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(
        runs > 0,
        "the static call chain never entered compiled code"
    );
    assert!(bails > 0, "the callee's wide add must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "9223372036854775804\n"
    );
}

/// A statically resolved recursion runs entirely compiled: at one runner the budget yields and
/// re-enters the chain in place, so no call deopts.
#[test]
fn a_static_call_runs_compiled_with_zero_bails() {
    let src = "\
fn fib(n: int) -> int {
    if n < 2 {
        return n
    }
    return fib(n - 1) + fib(n - 2)
}

print(fib(25))
";
    let (interpreted, _, _) = run_one(src, false);
    let (compiled, runs, bails) = run_one(src, true);
    assert!(runs > 0, "the static recursion never entered compiled code");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "75025\n");
    assert!(
        bails == 0,
        "a static call deopted {bails} times (runs={runs}); it must yield and re-enter"
    );
}

/// The run's counters: compile attempts, compiled returns, deopts, interpreted back-edges.
fn counters(vm: &Vm) -> (usize, usize, usize, usize) {
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    (
        shared.scans.load(Ordering::Relaxed),
        vm.jit_runs.load(Ordering::Relaxed),
        vm.jit_bails.load(Ordering::Relaxed),
        shared.heat.back_edges.load(Ordering::Relaxed),
    )
}

/// A compile costs far more than a few interpreted calls, so a cold proto is not compiled.
#[test]
fn a_cold_proto_is_not_compiled() {
    let src = "\
fn f(a: int) -> int {
    return a + 1
}

print(f(1))
print(f(2))
print(f(3))
";
    let vm = run_vm_at(src, true, 1000);
    let (scans, runs, _, _) = counters(&vm);
    assert_eq!((scans, runs), (0, 0), "a cold proto was compiled");
    assert_eq!(String::from_utf8(vm.out).unwrap(), "2\n3\n4\n");
}

/// One deopt must not leave the rest of the loop interpreted: the next back-edge goes back in.
#[test]
fn a_loop_that_deopts_once_returns_to_compiled_code() {
    let src = "\
fn f(n: int) -> int {
    t := 4611686018427387904
    i := 0
    while i < n {
        if i == 0 {
            t = 0
        }
        t += i
        i += 1
    }
    return t
}

print(f(100000))
";
    let vm = run_vm(src, true);
    let (_, runs, bails, back_edges) = counters(&vm);
    assert!(runs >= 1, "the loop did not return through compiled code");
    assert!((1..=2).contains(&bails), "{bails} deopts");
    assert!(back_edges < 10, "{back_edges} back-edges ran interpreted");
    assert_eq!(String::from_utf8(vm.out).unwrap(), "4999950000\n");
}

/// A function called once is hot when its loop is: the running loop moves to compiled code.
#[test]
fn a_single_call_with_a_long_loop_becomes_compiled() {
    let src = "\
fn main() {
    t := 0
    i := 0
    while i < 100000 {
        t += i
        i += 1
    }
    print(t)
}

main()
";
    let vm = run_vm_at(src, true, 1000);
    let (_, runs, _, back_edges) = counters(&vm);
    assert!(runs >= 1, "the loop did not return through compiled code");
    assert!(
        (900..10_000).contains(&back_edges),
        "{back_edges} back-edges ran interpreted; the threshold is 1000 per 8 ops"
    );
    assert_eq!(String::from_utf8(vm.out).unwrap(), "4999950000\n");
}

/// The ops of a plain loop body stay in compiled code: no deopt in 1000 steps.
#[test]
fn the_simple_ops_run_with_zero_bails() {
    let src = "\
g := 0

struct C {
    a: int
}

fn main() {
    xs := [1, 2, 3]
    c := C(0)
    t := 0
    for i in 0..1000 {
        odd := i & 1 == 1
        if odd and not (i > 900) {
            xs[i % 3] += 1
        }
        if i < 10 or i > 990 {
            c.a += i >> 1
        }
        g += i ^ 3
        t += -i | 1
    }
    print(t, c.a, g, xs[0], xs[1], xs[2])
}

main()
";
    assert!(compiles(src, "main"), "main is not compiled");
    let (interpreted, _, _) = run(src, false);
    let vm = run_vm(src, true);
    let (_, _, bails, back_edges) = counters(&vm);
    // `main` prints, so a compiled module body may deopt at the call; the loop itself never does.
    assert!(bails <= 1, "{bails} deopts");
    assert_eq!(back_edges, 0, "the loop ran interpreted");
    assert_eq!(vm.out, interpreted);
}

/// The edges of the simple ops: the interpreter's value or its exact fault.
#[test]
fn the_edges_of_the_simple_ops_match_the_interpreter() {
    let shr = |n: &str| {
        format!("fn op(a: int, b: int) -> int {{\n    return a >> b\n}}\nprint(op(-9, {n}))\n")
    };
    for src in [
        // `-(-2^62)` leaves the inline range, and `-(-2^63)` overflows.
        "fn op(a: int) -> int {\n    return -a\n}\nprint(op(-4611686018427387904))\n".to_string(),
        "fn op(a: int) -> int {\n    return -a\n}\nprint(op(-9223372036854775807 - 1))\n".to_string(),
        shr("-1"),
        shr("63"),
        shr("64"),
        // A boxed int reaches the int guards.
        "fn op(a: int) -> int {\n    return (a & 255) + (a >> 60)\n}\nprint(op(4611686018427387905))\n"
            .to_string(),
        "fn op(n: int) -> int {\n    t := 0\n    for i in n..n + 3 {\n        t += i % 7\n    }\n    return t\n}\nprint(op(4611686018427387904))\n"
            .to_string(),
    ] {
        let run_at = |jit: bool| {
            let program = crate::compiler::compile_source(&src).expect("compiles");
            let mut vm = Vm::new(Arc::new(program));
            vm.jit_enabled = jit;
            let err = vm.run().err().map(|e| (e.message, e.span));
            (vm.out, err)
        };
        assert_eq!(run_at(true), run_at(false), "{src}");
        assert!(compiles(&src, "op"), "op is not compiled: {src}");
    }
}

/// A struct `==` reaches user code: the compiled op deopts before the hook, so it runs once.
#[test]
fn a_printing_eq_hook_runs_once_per_compare() {
    let src = "\
import Eq from std.cmp
struct P(Eq) {
    x: int

    fn eq(self, o: P) -> bool {
        print(\"eq\")
        return self.x == o.x
    }
}

fn op(a: P, b: P) -> bool {
    return a == b
}

print(op(P(1), P(1)))
print(op(P(1), P(2)))
";
    assert!(compiles(src, "op"), "op is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, _) = run(src, true);
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "eq\ntrue\neq\nfalse\n"
    );
}

/// A captured value is read from the frame's closure. A compiled caller never direct-calls such a
/// body (it would have no frame): two closures of one proto must each read their own capture.
#[test]
fn a_closure_reads_its_own_capture() {
    let src = "\
fn adder(k: int) -> fn(int) -> int {
    return fn(x: int): x + k
}

fn counter() -> fn() -> int {
    n := 0
    return fn() -> int {
        n += 1
        return n
    }
}

fn use_both(f: fn(int) -> int, g: fn(int) -> int) -> int {
    t := 0
    i := 0
    while i < 50 {
        t += f(i) * 1000 + g(i)
        i += 1
    }
    return t
}

print(use_both(adder(1), adder(500)))
c := counter()
d := counter()
c()
c()
print(c(), d())
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, _) = run(src, true);
    assert_eq!(compiled, interpreted);
}

/// A global written by a compiled loop is seen by the function the loop calls.
#[test]
fn a_global_written_in_a_loop_is_read_by_the_callee() {
    let src = "\
g := 0

fn read() -> int {
    return g * 2
}

fn op(n: int) -> int {
    t := 0
    i := 0
    while i < n {
        g = i
        t += read()
        i += 1
    }
    return t
}

print(op(100))
print(g)
";
    assert!(compiles(src, "op"), "op is not compiled");
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, _) = run(src, true);
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "9900\n99\n");
}

/// Run on both engines, assert the same output, and return the compiled run's `Vm` and the output.
fn both(src: &str) -> (Vm, Vec<u8>) {
    // One `Vm` at a time: a root `Vm` holds its thread's GC token.
    let (interpreted, _, _) = run(src, false);
    let compiled = run_vm(src, true);
    assert_eq!(
        String::from_utf8_lossy(&compiled.out),
        String::from_utf8_lossy(&interpreted),
        "{src}"
    );
    (compiled, interpreted)
}

/// An op without a native lowering is run by the interpreter, and the loop goes on compiled.
#[test]
fn an_interpreted_op_does_not_stop_the_proto() {
    let src = "\
fn main() {
    t := 0
    i := 0
    while i < 100000 {
        ones := {1, 1}
        t += i
        t += 1
        i += ones.len()
    }
    print(t)
}

main()
";
    assert!(compiles(src, "main"), "main is not compiled");
    let (vm, _) = both(src);
    let (_, runs, bails, back_edges) = counters(&vm);
    assert!(runs > 0, "main did not return through compiled code");
    assert!(back_edges < 10, "{back_edges} back-edges ran interpreted");
    assert!(bails < 10, "{bails} unplanned deopts");
}

/// Every op has a class, and only `Yield` keeps a proto out of compiled code.
#[test]
fn every_op_has_a_class_and_only_yield_refuses() {
    for (family, src) in [
        (
            "tuple",
            "fn op() -> int {\n    a, b := (1, 2)\n    return a + b\n}\nprint(op())\n",
        ),
        (
            "set/contains",
            "fn op() -> bool {\n    s := {1, 2}\n    return 2 in s\n}\nprint(op())\n",
        ),
        (
            "shl",
            "fn op(a: int) -> int {\n    return a << 3\n}\nprint(op(5))\n",
        ),
        (
            "bytes",
            "fn op() -> int {\n    return b\"ab\".len()\n}\nprint(op())\n",
        ),
        (
            "slice",
            "fn op(xs: List[int]) -> int {\n    return xs[1..].len()\n}\nprint(op([1, 2, 3]))\n",
        ),
        (
            "format spec",
            "fn op(a: int) -> str {\n    return \"{a:>5}\"\n}\nprint(op(5))\n",
        ),
        (
            "builtin value",
            "fn op() -> int {\n    f := ord\n    return f(\"a\")\n}\nprint(op())\n",
        ),
        (
            "builtin call",
            "fn op() -> int {\n    return ord(\"a\")\n}\nprint(op())\n",
        ),
        (
            "print sep",
            "fn op() {\n    print(1, 2, sep=\"-\")\n}\nop()\n",
        ),
        (
            "enum/match",
            "enum E {\n    A(int)\n    B\n}\nfn op(e: E) -> int {\n    match e {\n        E.A(n) {\n            return n\n        }\n        E.B {\n            return 0\n        }\n    }\n}\nprint(op(E.A(4)))\nprint(op(E.B))\n",
        ),
        (
            "option/try",
            "fn half(n: int) -> int? {\n    if n % 2 == 0 {\n        return ?(n / 2)\n    }\n    return None\n}\nfn op(n: int) -> int? {\n    h := half(n)?\n    return ?(h + 1)\n}\nprint(op(4))\nprint(op(5))\n",
        ),
        (
            "default param",
            "fn op(a: int, b: int = 7) -> int {\n    return a + b\n}\nprint(op(1))\nprint(op(1, 2))\n",
        ),
        (
            "closure/cell",
            "fn op() -> int {\n    n := 0\n    f := fn() -> int {\n        n += 1\n        return n\n    }\n    f()\n    return f() + n\n}\nprint(op())\n",
        ),
        (
            "recover",
            "fn op(a: int) -> int {\n    v := 0\n    r := recover {\n        v = 10 / a\n    }\n    match r {\n        ?_ {\n            return v\n        }\n        !_ {\n            return -1\n        }\n    }\n}\nprint(op(2))\nprint(op(0))\n",
        ),
        (
            "defer",
            "fn op() {\n    defer print(\"bye\")\n    print(\"hi\")\n}\nop()\n",
        ),
        (
            "channel/spawn/wait",
            "fn op() -> int {\n    ch: Channel[int] = Channel(1)\n    parallel {\n        spawn ch.send(3)\n    }\n    wait {\n        v := ch.recv() {\n            match v {\n                ?x {\n                    return x\n                }\n                !_ {\n                    return 0\n                }\n            }\n        }\n    }\n}\nprint(op())\n",
        ),
        (
            "assert",
            "fn op(a: int) -> int {\n    assert a > 0, \"neg\"\n    return a\n}\nprint(op(1))\n",
        ),
    ] {
        assert!(compiles(src, "op"), "{family}: op is not compiled");
        both(src);
    }
    let generator = "import Iterator from std.iter\nfn op() -> Iterator[int] {\n    yield 1\n    yield 2\n}\nfor x in op() {\n    print(x)\n}\n";
    assert!(!compiles(generator, "op"), "a generator is refused");
    both(generator);
}

/// A compiled return does not run `defer`s, so a body with one returns through the interpreter.
#[test]
fn a_defer_in_a_compiled_proto_runs_once() {
    let src = "\
fn work(n: int) -> int {
    defer print(\"bye\", n)
    t := 0
    i := 0
    while i < 50 {
        t += i
        i += 1
    }
    if n == 2 {
        return -1
    }
    return t
}

fn main() {
    i := 0
    while i < 4 {
        print(work(i))
        i += 1
    }
}

main()
";
    assert!(compiles(src, "work"), "work is not compiled");
    let (_, out) = both(src);
    assert_eq!(String::from_utf8(out).unwrap().matches("bye").count(), 4);
}

/// A fault under compiled code lands on the `recover` that encloses it, with the same message.
#[test]
fn a_recover_in_a_compiled_loop_catches_the_same_fault() {
    let src = "\
fn risky(n: int) -> int {
    if n % 3 == 0 {
        panic(\"three {n}\")
    }
    return 100 / (n % 5)
}

fn main() {
    ok := 0
    i := 1
    while i < 40 {
        r := recover {
            ok += risky(i)
        }
        match r {
            ?_ {
                ok += 1
            }
            !e {
                print(i, e)
            }
        }
        i += 1
    }
    print(ok)
}

main()
";
    assert!(compiles(src, "main"), "main is not compiled");
    both(src);
}

/// Each frame keeps its own resume point: two fibers that park in turn both go on in their loops.
#[test]
fn a_fiber_parked_on_a_channel_resumes_its_compiled_loop() {
    let src = "\
fn produce(ch: Channel[int], n: int) {
    i := 0
    while i < n {
        ch.send(i)
        i += 1
    }
    ch.close()
}

fn consume(ch: Channel[int]) -> int {
    t := 0
    for v in ch {
        t += v
        t += 1
    }
    return t
}

fn main() {
    ch: Channel[int] = Channel(0)
    parallel {
        spawn produce(ch, 500)
        print(consume(ch))
    }
}

main()
";
    assert!(compiles(src, "produce"), "produce is not compiled");
    assert!(compiles(src, "consume"), "consume is not compiled");
    let (vm, out) = both(src);
    assert_eq!(String::from_utf8(out).unwrap(), "125250\n");
    let (_, _, _, back_edges) = counters(&vm);
    assert!(back_edges < 20, "{back_edges} back-edges ran interpreted");
}

/// A `Return` out of a `parallel` block leaves its level through the interpreter.
#[test]
fn a_return_out_of_a_nursery_leaves_its_level() {
    let src = "\
fn op(n: int) -> int {
    parallel {
        spawn print(\"task\")
        if n > 0 {
            return n
        }
    }
    return 0
}

print(op(0))
print(op(0))
";
    assert!(compiles(src, "op"), "op is not compiled");
    both(src);
}

/// The cost of a compile grows with the body, so its threshold does too: a long module body with one
/// short loop stays interpreted.
#[test]
fn a_big_body_needs_more_heat() {
    let mut src = String::new();
    for i in 0..400 {
        src += &format!("x{i} := {i} + 1\n");
    }
    src += "t := 0\ni := 0\nwhile i < 3000 {\n    t += i\n    i += 1\n}\nprint(t)\n";
    let vm = run_vm_at(&src, true, 1000);
    let (scans, _, _, back_edges) = counters(&vm);
    assert_eq!(
        (scans, back_edges),
        (0, 3000),
        "a big cold body was compiled"
    );
}

/// A loop step checks for a stop, a cancel, a collection and its budget in the compiled code. It calls
/// the helper only when one is due: each 1024th step, each spent budget (4000 ops), and the first step after
/// each entry, which finds the cancel flag. A spent budget leaves and enters again, so it costs two calls.
#[test]
fn a_quiet_loop_calls_the_poll_helper_once_per_sample() {
    let src = "\
fn f(n: int) -> int {
    i := 0
    while i < n { i += 1 }
    return i
}

print(f(100000))
";
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let mut vm = Vm::new(Arc::clone(&program));
    vm.jit_shared = Some(Arc::new(SharedJit::new(program, 0)));
    // Under GC stress each step asks the helper, by design.
    vm.gc_stress = false;
    vm.run().expect("runs");
    assert_eq!(String::from_utf8(vm.out.clone()).unwrap(), "100000\n");
    let shared = vm.jit_shared.as_ref().expect("the run compiled");
    let calls = shared.poll_calls.load(Ordering::Relaxed);
    assert!((90..=400).contains(&calls), "{calls} helper calls");
}

/// A cancel stops a compiled loop at its next step, as in the interpreter. In step 3 the task
/// lets a sibling fault, inside a `defer`, which no cancel cuts. It goes on when the cancelled watcher's own
/// `defer` says that the flag is set.
#[test]
fn a_cancel_is_seen_on_the_next_back_edge() {
    let src = "\
fn let_it_fault(go: Channel[int], cut: Channel[int]) {
    defer {
        go.send(1)
        _ := cut.recv()
    }
}

fn watch(ready: Channel[int], cut: Channel[int]) {
    defer { cut.send(1) }
    ready.send(1)
    _ := Channel[int]().recv()
}

fn work(seen: List[int], go: Channel[int], cut: Channel[int]) {
    i := 0
    while i < 100000000 {
        seen[0] = i
        if i == 3 { let_it_fault(go, cut) }
        i += 1
    }
}

fn main() {
    seen := [0]
    go := Channel[int]()
    ready := Channel[int]()
    cut := Channel[int](1)
    r := recover {
        parallel {
            spawn work(seen, go, cut)
            spawn watch(ready, cut)
            spawn {
                _ := ready.recv()
                _ := go.recv()
                panic(\"boom\")
            }
        }
    }
    print(\"{r} {seen[0]}\")
}

main()
";
    assert!(compiles(src, "work"), "work is not compiled");
    let (_, out) = both(src);
    assert_eq!(String::from_utf8(out).unwrap(), "!boom 3\n");
}

/// How often `src` called a field, item, length or global helper, with its output checked against the
/// interpreter.
fn access_calls(src: &str) -> usize {
    let (vm, _) = both(src);
    let shared = vm.jit_shared.as_ref().expect("the run compiled");
    shared.access_calls.load(Ordering::Relaxed)
}

/// A struct field (inside the object and in its own block), a list item and a module global are read,
/// and the first two written, with no call. Module code itself may use a helper, so two loop lengths
/// must give the same count.
#[test]
#[cfg(target_arch = "x86_64")]
fn field_list_and_global_reads_call_no_helper() {
    for body in [
        "t += p.x + p.z",
        "t += q.a + q.d",
        "t += xs[i % 3]",
        "t += g",
        "p.x = i",
        "q.d = i",
        "xs[i % 3] = i",
        "for x in xs { t += x }",
        "t += pick(p, i)",
        "t += either(s, i)",
    ] {
        let src = |n: usize| {
            format!(
                "\
struct P {{
    x: int
    y: int
    z: int

    fn get(self, k: int) -> int {{
        return self.y + k
    }}
}}

struct Q {{
    a: int
    b: int
    c: int
    d: int

    fn get(self, k: int) -> int {{
        return self.c + k
    }}
}}

protocol Get {{
    fn get(self, k: int) -> int
}}

g := 7

fn pick(p: P, k: int) -> int {{
    return p.z + k
}}

fn either(s: Get, k: int) -> int {{
    return s.get(k)
}}

fn f(n: int, p: P, q: Q, xs: List[int], s: Get) -> int {{
    t := 0
    i := 0
    while i < n {{
        {body}
        i += 1
    }}
    return t + p.x + q.d + xs[0]
}}

fn main() {{
    print(f({n}, P(1, 2, 3), Q(1, 2, 3, 4), [1, 2, 3], Q(5, 6, 7, 8)))
}}

main()
"
            )
        };
        assert_eq!(
            access_calls(&src(100)),
            access_calls(&src(1100)),
            "{body} calls a helper in the loop"
        );
    }
}

/// A list of `bool` holds one byte per item, and compiled code reads and writes that byte with no call.
#[test]
#[cfg(target_arch = "x86_64")]
fn bool_list_accesses_call_no_helper() {
    for body in [
        "if xs[i % 3] { t += 1 }",
        "xs[i % 3] = i % 2 == 0",
        "for x in xs { if x { t += 1 } }",
        "t += xs.len()",
    ] {
        let src = |n: usize| {
            format!(
                "fn f(n: int, xs: List[bool]) -> int {{
    t := 0
    i := 0
    while i < n {{
        {body}
        i += 1
    }}
    return t
}}

fn main() {{
    xs := [true, false, true]
    print(f({n}, xs), xs)
}}

main()
"
            )
        };
        assert_eq!(
            access_calls(&src(100)),
            access_calls(&src(1100)),
            "{body} calls a helper in the loop"
        );
    }
}

/// A `for` over a list stays in compiled code and steps by plain loads: no deopt, and no helper call per
/// step. A `for` over another collection calls the helper and does not deopt either.
#[test]
fn a_list_loop_leaves_no_compiled_code() {
    let src = |make: &str, n: usize| {
        format!(
            "\
fn walk[S: Iterable[T], T](xs: S) -> int {{
    n := 0
    for x in xs {{
        n += 1
    }}
    return n
}}

fn main() {{
    print(walk({make}))
}}

main()
"
        )
        .replace("SIZE", &n.to_string())
    };
    for (make, native) in [
        ("[1].repeat(SIZE)", DIRECT),
        ("\"é\".repeat(SIZE)", false),
        ("{i for i in 0..SIZE}", false),
        ("{i: i for i in 0..SIZE}", false),
        ("bytes.zeroed(SIZE)", false),
        ("bytearray.zeroed(SIZE)", false),
    ] {
        let src = |n| format!("import Iterable from std.iter\n{}", src(make, n));
        let (big, small) = (src(10_000), src(100));
        assert!(compiles(&big, "walk"), "{make}: walk is not compiled");
        let (vm, out) = both(&big);
        assert_eq!(String::from_utf8(out).unwrap(), "10000\n", "{make}");
        // `walk` alone: `main` leaves for the method that makes the collection.
        let walk = vm.program.protos.iter().position(|p| p.name == "walk");
        let shared = vm.jit_shared.as_ref().expect("the run compiled");
        let bails = shared.heat.bails[walk.expect("the fn walk")].load(Ordering::Relaxed);
        assert_eq!(bails, 0, "{make} deopts");
        drop(vm); // one VM per thread at a time
        if native {
            assert_eq!(access_calls(&big), access_calls(&small), "{make}");
        }
    }
}

/// A loop that builds an enum value and matches it stays in compiled code: no deopt, no interpreted op.
#[test]
#[cfg(target_arch = "x86_64")]
fn an_enum_match_loop_runs_compiled() {
    let src = "\
enum Shape {
    Circle(int)
    Rect(int, int)
    Dot
}

fn area(s: Shape) -> int {
    return match s {
        Shape.Circle(r): r * r
        Shape.Rect(w, h): w * h
        Shape.Dot: 1
    }
}

fn f(n: int) -> int {
    t := 0
    i := 0
    while i < n {
        t += area(Shape.Circle(i)) + area(Shape.Rect(i, 2)) + area(Shape.Dot)
        i += 1
    }
    return t
}

print(f(10000))
";
    let (vm, out) = both(src);
    assert_eq!(String::from_utf8(out).unwrap(), "333383335000\n");
    let (_, runs, bails, back_edges) = counters(&vm);
    assert_eq!((bails, back_edges), (0, 0));
    // One entry of `f` per budget slice. An exit at an arm would add one per step.
    assert!(runs < 1000, "{runs} compiled entries");
}

/// Every access that the direct load does not take goes to the helper, or on to the interpreter, and
/// gives the interpreter's value or fault.
#[test]
fn the_slow_accesses_match_the_interpreter() {
    let prelude = "\
import std.ffi

struct A {
    x: int
}
struct B {
    y: int
    x: int
}
struct C {
    x: int
    y: int
}
struct D {
    a: int
    b: int
    c: int
    x: int
}
struct E {
    a: int
    x: int
}
struct F {
    x: int
}
struct W {
    n: ffi.int8
    m: int
}

";
    let programs = [
        "fn f(xs: List[int], i: int) -> int { return xs[i] }\nfor i in 0..4 { print(f([1, 2, 3], i - 3)) }",
        "fn f(xs: List[int], i: int) -> int { return xs[i] }\nprint(f([1, 2], 1))\nprint(f([1, 2], 2))",
        "fn f(xs: List[int], i: int) -> int { return xs[i] }\nprint(f([1, 2], -3))",
        "fn f(xs: List[int], i: int) -> int { return xs[i] }\nys: List[int] = []\nprint(f(ys, 0))",
        "fn f(xs: List[int], i: int) -> int { return xs[i] }\nprint(f([1, 2], 9223372036854775807))",
        "fn f(xs: List[int], i: int) { xs[i] = 9 }\nxs := [1, 2, 3]\nf(xs, -1)\nf(xs, 0)\nprint(xs)\nf(xs, 3)",
        "fn f(xs: List[int], i: int) { xs[i] = 9 }\nxs: List[int] = []\nf(xs, 0)",
        "fn f(m: Map[int, int], i: int) -> int { return m[i] }\nprint(f({1: 5}, 1))\nprint(f({1: 5}, 2))",
        "fn f(m: Map[int, int], i: int) { m[i] = i }\nm := {1: 5}\nf(m, 1)\nf(m, 2)\nprint(m)",
        "fn f(s: str, i: int) -> str { return s[i] }\nprint(f(\"abc\", 1), f(\"abc\", -1))\nprint(f(\"abc\", 3))",
        "fn f(b: bytes, i: int) -> int { return b[i] }\nprint(f(b\"abc\", 1), f(b\"abc\", -1))",
        "fn f(t: (int, str)) -> int { return t.0 }\nprint(f((4, \"a\")))",
        "fn f(d: D) -> int { d.b = d.b + 1\n return d.b + d.a }\nd := D(1, 2, 3, 4)\nprint(f(d), d)",
        "fn f(w: W, n: int) { w.n = n }\nw := W(1, 2)\nf(w, 100)\nprint(w)\nf(w, 300)",
        "fn f(w: W, n: int) -> int { w.m = n\n return w.m }\nprint(f(W(1, 2), 300))",
        "fn grow(xs: List[int]) -> int {\n t := 0\n i := 0\n while i < 200 { xs.push(i)\n t += xs[i] + xs[i + 1]\n i += 1 }\n return t }\nprint(grow([1, 2]))",
        "enum V {\n A(int, int, int, int)\n B(int, int, int)\n C\n }\nfn f(v: V) -> int {\n return match v {\n V.A(a, b, c, d): a * b + c * d\n V.B(a, b, c): a + b * c\n V.C: 0\n } }\nprint(f(V.A(1, 2, 3, 4)), f(V.B(1, 2, 3)), f(V.C))",
        "fn f(n: int) -> int! { if n > 2 { return !\"big\" }\n return ?n }\nfn g(n: int) -> int! { return ?(f(n)? + 1) }\nprint(g(1), g(5))\nprint(g(9), g(2))",
        "fn f() -> int { return late }\nprint(f())\nlate := 5",
        "fn f() -> int { return late }\nlate := 5\nprint(f())",
    ];
    for body in programs {
        let src = format!("{prelude}{body}\n");
        assert_eq!(outcome(&src, true), outcome(&src, false), "{body}");
    }
    let five = "\
fn a(v: A) -> int { return v.x }
fn b(v: B) -> int { return v.x }
fn c(v: C) -> int { return v.x }
fn d(v: D) -> int { return v.x }
fn e(v: E) -> int { return v.x }
fn f(v: F) -> int { return v.x }
print(a(A(1)) + b(B(2, 3)) + c(C(4, 5)) + d(D(6, 7, 8, 9)) + e(E(1, 2)) + f(F(3)))
";
    let src = format!("{prelude}{five}");
    assert_eq!(outcome(&src, true), ("22\n".to_string(), None));
}

/// The output of a run and its fault, if any.
fn outcome(src: &str, jit: bool) -> (String, Option<(String, Span)>) {
    let program = Arc::new(crate::compiler::compile_source(src).expect(src));
    let mut vm = Vm::new(Arc::clone(&program));
    vm.jit_shared = Some(Arc::new(SharedJit::new(program, 0)));
    vm.jit_enabled = jit;
    let fault = vm.run().err().map(|e| (e.message, e.span));
    (String::from_utf8(vm.out.clone()).unwrap(), fault)
}

/// A cancel that reaches compiled code can park the owner until a cancelled child's `defer` ends.
/// The dispatch loop must stop there: one more op would run on the unwound stack.
#[test]
fn a_cancel_in_compiled_code_parks_the_owner() {
    for body in [
        "i := 0\n            while i < 40000000000 { i += 1 }",
        "spin()",
        "print(spin())",
    ] {
        let src = format!(
            "\
import std.time

fn spin() -> int {{
    i := 0
    while i < 40000000000 {{ i += 1 }}
    return i
}}

fn owner() {{
    ready := Channel[int]()
    never := Channel[int]()
    r := recover {{
        parallel {{
            spawn {{
                defer {{
                    time.sleep_ms(100)
                    print(\"child defer done\")
                }}
                ready.send(1)
                _ := never.recv()
            }}
            spawn {{
                _ := ready.recv()
                panic(\"boom\")
            }}
            {body}
        }}
    }}
    print(\"r={{r}}\")
}}

fn main() {{
    parallel {{
        spawn owner()
    }}
    print(\"main end\")
}}

main()
"
        );
        assert!(compiles(&src, "owner"), "owner is not compiled");
        assert!(compiles(&src, "spin"), "spin is not compiled");
        let (_, out) = both(&src);
        assert_eq!(
            String::from_utf8(out).unwrap(),
            "child defer done\nr=!boom\nmain end\n",
            "{body}"
        );
    }
}

/// Runs `src` on both engines, checks the output, and returns how many bodies compiled callers started.
fn body_starts(src: &str, want: &str) -> usize {
    let (vm, out) = both(src);
    assert_eq!(String::from_utf8(out).unwrap(), want, "{src}");
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    shared.heat.starts.load(Ordering::Relaxed)
}

/// Past `JIT_MAX_NEST` the chain goes on in interpreter frames. Its compiled callers used to deopt one
/// by one, and each deopt started the rest of the chain again.
#[test]
fn a_recursion_past_the_nest_cap_does_not_restart() {
    let starts = body_starts(
        "\
fn down(n: int) -> int {
    if n == 0 { return 0 }
    return down(n - 1) + 1
}

print(down(600))
",
        "600\n",
    );
    assert!(starts <= 700, "{starts} compiled body starts for 601 calls");
}

/// A deopt keeps the chain of compiled callers, whatever the op that deopts.
#[test]
fn a_deopt_deep_in_a_chain_does_not_restart_it() {
    for (ret, leaf, step, show, want) in [
        ("float", "0.5", "1.5", "f(200) > 300.0", "true\n"),
        ("float", "1e300", "1.5", "f(200) == 1e300", "true\n"),
        (
            "int",
            "4611686018427387904",
            "1",
            "f(200)",
            "4611686018427388104\n",
        ),
        ("int", "grow()", "1", "f(200)", "202\n"),
    ] {
        let src = format!(
            "\
fn grow() -> int {{
    xs := [1]
    xs.push(1)
    return xs.len()
}}

fn f(n: int) -> {ret} {{
    if n == 0 {{ return {leaf} }}
    return f(n - 1) + {step}
}}

print({show})
"
        );
        let starts = body_starts(&src, want);
        assert!(
            starts <= 300,
            "{starts} compiled body starts for 201 calls: {leaf}"
        );
    }
}

#[test]
fn a_deep_fault_in_recover_matches_the_interpreter() {
    let starts = body_starts(
        "\
fn f(n: int, d: int) -> int {
    if n == 0 { return 7 / d }
    return f(n - 1, d) + 1
}

r := recover: f(400, 0)
print(\"{r}\")
print(f(400, 1))
print(f(3, 7))
",
        "!division by zero\n407\n4\n",
    );
    assert!(
        starts <= 1000,
        "{starts} compiled body starts for 806 calls"
    );
}

#[test]
fn a_leaf_effect_runs_once_under_a_deep_chain() {
    // The effect is in a function of its own, and the print of a string deopts there.
    let starts = body_starts(
        "\
fn say() -> int {
    print(\"leaf\")
    return 0
}

fn grow(xs: List[int]) -> int {
    xs.push(1)
    return 0
}

fn p(n: int) -> int {
    if n == 0 { return say() }
    return p(n - 1) + 1
}

fn add(xs: List[int], n: int) -> int {
    if n == 0 { return grow(xs) }
    return add(xs, n - 1) + 1
}

xs: List[int] = []
print(p(300))
print(add(xs, 300), xs.len())
",
        "leaf\n300\n300 1\n",
    );
    assert!(
        (500..=700).contains(&starts),
        "{starts} compiled body starts for 602 calls"
    );
}

/// Two inline floats run natively: a loop of `+`, `-`, `*`, `/`, unary `-` and compares has no deopt.
#[test]
fn a_float_loop_runs_with_zero_bails() {
    let src = "\
fn spring(n: int) -> float {
    x := 0.0
    v := 1.0
    i := 0
    while i < n {
        a := 0.0 - x * 0.5
        v = v + a * 0.001
        x = x + v / 1000.0
        if x > 0.5 and v != 2.0 {
            v = -v
        }
        i += 1
    }
    return x
}

print(spring(10000))
";
    assert!(
        compiles(src, "spring"),
        "the float function is not compiled"
    );
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, bails) = run(src, true);
    assert!(runs > 0, "compiled code never ran");
    assert_eq!(compiled, interpreted);
    if super::worker_count() > 1 {
        assert_eq!(bails, 0, "the float loop deopted");
    }
}

/// Every pair of an edge-value grid through every float op, compiled and interpreted. The grid mixes the
/// inline and the boxed form, and results leave and enter the inline range.
#[test]
fn float_ops_match_the_interpreter_on_a_grid() {
    // `%` leaves compiled code, so it has a function of its own.
    let fns = "\
fn ops(a: float, b: float) -> str {
    s := \"{a + b} {a - b} {a * b} {a / b} {-a}\"
    t := \"{a < b} {a <= b} {a > b} {a >= b} {a == b} {a != b}\"
    c := a + b
    d := (c - b) * 2.0
    return \"{s} {t} {c == b} {d}\"
}

fn rem(a: float, b: float) -> float {
    return a % b
}
";
    let (_, runs, bails) = run(&format!("{fns}\n_s := ops(1.5, 2.25)\n"), true);
    assert!(runs > 0, "compiled code never ran");
    assert_eq!(bails, 0, "an op of `ops` left compiled code");
    let grid = "\
fn main() {
    big := 1e300
    tiny := 1.7272337110188893e-77
    zero := 0.0
    xs := [
        0.0, -0.0, 1.5, -1.5, 0.1, 3.0, tiny, -tiny, tiny * 1.0000000000000002, 1e-77, 1e-40, 1e40,
        1.2e77, 2.315841784746323e77, 2.315841784746324e77, big, -big, big * big, -(big * big),
        zero / zero,
    ]
    for a in xs {
        for b in xs {
            s := ops(a, b)
            print(\"{s} {rem(a, b)}\")
        }
    }
}

main()
";
    let src = format!("{fns}\n{grid}");
    let (interpreted, _, _) = run(&src, false);
    let (compiled, _, _) = run(&src, true);
    let text = String::from_utf8(compiled).unwrap();
    assert_eq!(text, String::from_utf8(interpreted).unwrap());
    // CPython: 1.5 and 0.0 (the interpreter writes inf and NaN for `/` and `%` by zero).
    let row = "1.5 1.5 0.0 inf -1.5 false false true true false true false 3.0 NaN";
    assert!(text.lines().any(|l| l == row), "no row {row}");
}

/// One site that sees two ints first and two floats later.
#[test]
fn a_site_takes_ints_then_floats() {
    let src = "\
fn add(a, b) {
    return a + b
}

print(add(1, 2))
print(add(1.5, 2.25))
print(add(4611686018427387903, 1))
print(add(1e300, 1.0))
print(add(1, 2))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, _) = run(src, true);
    assert_eq!(compiled, interpreted);
    assert_eq!(
        String::from_utf8(compiled).unwrap(),
        "3\n3.75\n4611686018427387904\n1e+300\n3\n"
    );
}

/// A default is filled by the callee's own prologue (`JumpIfProvided`), in compiled code too.
#[test]
fn a_default_parameter_runs_compiled() {
    let src = "\
fn add(a: int, b: int = 1) -> int {
    return a + b
}

fn main() {
    t := 0
    for i in 0..5000 {
        t = add(t)
        t = add(t, 2)
    }
    print(t)
}

main()
";
    let (vm, out) = both(src);
    assert_eq!(String::from_utf8(out).unwrap(), "15000\n");
    let (_, _, bails, _) = counters(&vm);
    assert_eq!(bails, 0);
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    let starts = shared.heat.starts.load(Ordering::Relaxed);
    assert!(starts >= 9_999, "{starts} of 10000 calls ran compiled");
}

/// A default is evaluated once per call that leaves it out, in the callee's module, whatever its shape.
#[test]
fn a_default_fills_like_the_interpreter() {
    let src = "\
g := 7

fn two(a: int, b: int = 10, c: int = 100) -> int {
    return a + b + c
}

fn fresh(x: int, xs: List[int] = []) -> int {
    xs.push(x)
    return xs.len()
}

fn global(a: int, b: int = g) -> int {
    return a * b
}

fn wide(a: int, b: float = 2) -> float {
    return b
}

fn boxed(a: int, b: int = 3) -> int {
    f := fn() -> int: b + a
    b = b + 1
    return f()
}

fn noisy() -> int {
    print(\"default\")
    return 5
}

fn loud(a: int, b: int = noisy()) -> int {
    return a + b
}

fn big(a: int, b: int = 4611686018427387904) -> int {
    return a + b
}

fn deep(n: int, step: int = 1) -> int {
    if n == 0 { return 0 }
    return deep(n - 1) + step
}

struct P {
    n: int
    fn plus(self, k: int = 4) -> int {
        return self.n + k
    }
}

p := P(1)
for i in 0..3 {
    print(two(i), two(i, 20), two(i, 20, 200))
    print(fresh(i), fresh(i, [1, 2]))
    print(global(i), global(i, 2), wide(i), wide(i, 1.5))
    print(boxed(i), boxed(i, 9), loud(i), loud(i, 1), big(i))
    print(p.plus(), p.plus(k=5), deep(300), deep(3, 5))
    g += 1
}
h := two
print(h(1), h(1, 2))
";
    for f in [
        "two", "fresh", "global", "wide", "boxed", "loud", "big", "deep",
    ] {
        assert!(compiles(src, f), "{f} is not compiled");
    }
    both(src);
}

/// A callee that changes data runs compiled under its caller: a deopt keeps the callee's frame, so
/// nothing it did runs again.
#[test]
fn a_callee_that_writes_a_field_is_direct_called() {
    let starts = body_starts(
        "\
struct P {
    n: int

    fn add(self, k: int) -> int {
        self.n += k
        return self.n
    }
}

fn bump(p: P) -> int {
    p.n = p.n + 1
    return p.n
}

fn main() {
    p := P(0)
    t := 0
    i := 0
    while i < 10000 {
        t += bump(p)
        t += p.add(1)
        i += 1
    }
    print(p.n, t)
}

main()
",
        "20000 200010000\n",
    );
    assert!(starts >= 19_999, "{starts} of 20000 calls ran compiled");
}

/// Each effect runs in a callee that deopts right after it, at depth 1 and deep in a chain.
#[test]
fn an_effect_before_a_deopt_happens_once() {
    for (effect, show, want) in [
        ("print(7)", "0", "0"),
        ("b.n += 1", "b.n", "2"),
        ("b.xs.push(1)", "b.xs.len()", "3"),
        ("b.xs[0] += 1", "b.xs[0]", "2"),
        ("b.m[1] += 1", "b.m[1]", "2"),
        ("g += 1", "g", "2"),
    ] {
        let src = format!(
            "\
struct B {{
    n: int
    xs: List[int]
    m: Map[int, int]
}}

g := 0

fn leaf(b: B, k: int) -> int {{
    {effect}
    return k + 4611686018427387904
}}

fn down(b: B, n: int) -> int {{
    if n == 0 {{ return leaf(b, 1) }}
    return down(b, n - 1) + 1
}}

fn main() {{
    b := B(0, [0], {{1: 0}})
    print(down(b, 1))
    print(down(b, 300))
    print({show})
}}

main()
"
        );
        assert!(compiles(&src, "leaf"), "{effect}: leaf is not compiled");
        let printed = if effect.starts_with("print") {
            "7\n"
        } else {
            ""
        };
        let starts = body_starts(
            &src,
            &format!("{printed}4611686018427387906\n{printed}4611686018427388205\n{want}\n"),
        );
        assert!(
            (300..=320).contains(&starts),
            "{effect}: {starts} compiled body starts for 305 calls"
        );
    }
}

/// `map` and its siblings call a compiled callback without an interpreter frame. The first element
/// of each loop goes through a frame, which compiles the callback.
#[test]
fn a_list_callback_is_direct_called() {
    let starts = body_starts(
        "\
fn main() {
    xs := [i for i in 0..1000]
    print(xs.map(fn(x: int) -> int: x + 1).len())
    print(xs.filter(fn(x: int) -> bool: x % 2 == 0).len())
    print(xs.fold(0, fn(a: int, x: int) -> int: a + x))
    print(xs.count(fn(x: int) -> bool: x > 9))
    print(xs.position(fn(x: int) -> bool: x == 999))
}

main()
",
        "1000\n500\n499500\n990\n999\n",
    );
    assert!(starts >= 4_990, "{starts} of 5000 callbacks ran compiled");
}

/// A callback that leaves compiled code goes on in its own interpreter frame, and the loop after it.
#[test]
fn a_list_callback_that_leaves_compiled_code_matches_the_interpreter() {
    for (name, body) in [
        (
            "deopts at one element",
            "print(xs.map(pick).len())\n    print(xs.fold(4611686018427387000, fn(a: int, x: int) -> int: a + x))",
        ),
        (
            "deopts below the callback",
            "print(xs.map(fn(x: int) -> int: deep(x, 5)).fold(0, fn(a: int, x: int) -> int: a + x % 7))",
        ),
        (
            "changes the list",
            "ys := [1, 2, 3]\n    print(ys.map(fn(x: int) -> int: grow(ys, x)), ys)",
        ),
        (
            "panics inside recover",
            "r := recover: xs.map(fn(x: int) -> int: 10 / (x - 700))\n    print(\"{r}\")\n    print(xs.map(fn(x: int) -> int: x).len())",
        ),
        (
            "waits on a channel",
            "ch: Channel[int] = Channel(0)\n    parallel {\n        spawn feed(ch)\n        print(xs.map(fn(x: int) -> int: (ch.recv() ?? 0) + x).fold(0, fn(a: int, x: int) -> int: a + x))\n    }",
        ),
        (
            "captures a variable",
            "k := 3\n    f := fn(x: int) -> int: x * k\n    k = 4\n    print(xs.map(f).fold(0, fn(a: int, x: int) -> int: a + x))",
        ),
        (
            "runs a loop",
            "print(xs.map(fn(x: int) -> int: spin(x)).fold(0, fn(a: int, x: int) -> int: a + x))",
        ),
        (
            "maps again",
            "print(xs.map(fn(x: int) -> int: [x, x].map(fn(y: int) -> int: y + 1).len()).fold(0, fn(a: int, x: int) -> int: a + x))",
        ),
        ("prints", "xs[..40].map(fn(x: int) -> int: say(x))"),
        (
            "sorts by key",
            "xs.sort_by_key(fn(x: int) -> int: 0 - x)\n    print(xs[0], xs.min_by(fn(x: int) -> int: x % 10), xs.take_while(fn(x: int) -> bool: x < 7).len(), xs.drop_while(fn(x: int) -> bool: x < 7).len())",
        ),
    ] {
        let src = format!(
            "\
fn deep(x: int, n: int) -> int {{
    if n == 0 {{ return x + 4611686018427387904 }}
    return deep(x, n - 1) + 1
}}

fn grow(ys: List[int], x: int) -> int {{
    ys.push(x)
    return x + ys.len()
}}

fn feed(ch: Channel[int]) {{
    for i in 0..1000 {{ ch.send(i) }}
}}

fn spin(x: int) -> int {{
    t := 0
    i := 0
    while i < 300 {{
        t += i
        i += 1
    }}
    return t + x
}}

fn pick(x: int) -> float {{
    if x == 500 {{ return x + 0.5 }}
    return 1.0
}}

fn say(x: int) -> int {{
    print(x)
    return x + 4611686018427387904
}}

fn main() {{
    xs := [i for i in 0..1000]
    {body}
}}

main()
"
        );
        println!("{name}");
        both(&src);
        let (interpreted, _, _) = run_one(&src, false);
        let (compiled, _, _) = run_one(&src, true);
        assert_eq!(compiled, interpreted, "{name}, one runner");
    }
}

/// A long `map` with one runner gives the second task its turn.
#[test]
fn a_sibling_task_runs_while_a_map_goes_on() {
    let src = "\
import Atomic from std.concurrency

fn main() {
    done := Atomic(false)
    xs := [i for i in 0..200000]
    parallel {
        spawn { done.store(true) }
        r := xs.map(fn(x: int) -> bool: x > 0)
        seen := done.load()
        print(r.len(), seen)
    }
}

main()
";
    let (interpreted, _, _) = run_one(src, false);
    let (compiled, _, _) = run_one(src, true);
    assert_eq!(String::from_utf8(interpreted).unwrap(), "200000 true\n");
    assert_eq!(String::from_utf8(compiled).unwrap(), "200000 true\n");
}

/// A compiled call checks `--max-heap` after its collection: a recursion with no loop reaches no
/// other check until it returns.
#[test]
fn a_compiled_recursion_stops_at_the_memory_cap() {
    let src = "\
struct P {
    a: int
    b: int
}

fn grow(xs: List[P], n: int) -> int {
    xs.push(P(n, n))
    if n == 0 { return 0 }
    return grow(xs, n - 1) + grow(xs, n - 1)
}

print(grow([], 18))
";
    let program = crate::compiler::compile_source(src).expect("compiles");
    let mut vm = Vm::new(Arc::new(program));
    vm.set_max_heap(2_000_000);
    let err = vm.run().expect_err("the cap stops the run");
    assert!(err.message.contains("--max-heap"), "{}", err.message);
    // The whole tree is 524287 structs.
    assert!(vm.heap.live() < 100_000, "{} live objects", vm.heap.live());
}

/// At one runner `run_compiled` charges a list callback; `run_callback` must not charge it again. Each
/// spent budget sends one element through an interpreter frame, so the count of those shows the charge.
#[test]
fn a_list_callback_costs_one_reduction() {
    let src = "\
fn main() {
    xs := [i for i in 0..40000]
    print(xs.count(fn(x: int) -> bool: x > 9))
}

main()
";
    let program = Arc::new(crate::compiler::compile_source(src).expect("compiles"));
    let mut vm = Vm::new(Arc::clone(&program));
    vm.jit_shared = Some(Arc::new(SharedJit::new(program, 0)));
    vm.run_one_worker().expect("runs");
    assert_eq!(String::from_utf8(vm.out.clone()).unwrap(), "39990\n");
    let shared = vm.jit_shared.as_ref().expect("the run's JIT table");
    let framed = 40_000 - shared.heat.starts.load(Ordering::Relaxed);
    let slices = 40_000 / CONTEXT_REDS as usize;
    assert!(
        framed <= slices + 3,
        "{framed} elements ran in a frame; {slices} budgets cover the loop"
    );
}

/// The frame of a stopped callback holds a closure object only for a closure, as a pushed one does.
#[test]
fn a_stopped_callback_frame_has_a_closure_only_for_a_closure() {
    let mut vm = run_vm(
        "\
fn wide(x: int) -> int {
    return x + 4611686018427387904
}

print(wide(1))
",
        true,
    );
    let pid = vm
        .program
        .protos
        .iter()
        .position(|p| p.name == "wide")
        .expect("the proto");
    let home = vm.module_obj(vm.program.proto_home[pid]);
    // The run used a worker `Vm`; this one gets its own view of the run's compiled code.
    let shared = Arc::clone(vm.jit_shared.as_ref().expect("the run's JIT table"));
    vm.jit = Some(Jit::new(shared));
    assert!(vm.jit.as_mut().is_some_and(|j| j.entry(pid).is_some()));
    let func = vm.heap.alloc(Obj::Func { proto: pid, home });
    let closure = vm.heap.alloc(Obj::Closure {
        proto: pid,
        home,
        captured: Default::default(),
    });
    // Rooted as `list_hof` roots its callback: the call can collect.
    vm.stack.extend([Value::obj(func), Value::obj(closure)]);
    for (f, want) in [(func, None), (closure, Some(closure))] {
        let target = vm.callback_target(Value::obj(f), 1).expect("compiled");
        let ran = vm
            .run_callback(&target, &[Value::int(1)], RetAction::Push, Span::RUNTIME)
            .expect("no fault");
        assert!(matches!(ran, super::super::jit_host::CallbackRun::Pushed));
        assert_eq!(vm.frames.pop().expect("the callback's frame").closure, want);
    }
}

/// A list callback enters compiled code with no `try_run_jit`. It must set the state that compiled code
/// reads (`Vm::jit_run`): the last entry's can name the cancel flag of a scope that is gone.
#[test]
fn a_callback_does_not_use_the_state_of_the_last_entry() {
    let src = "fn item_0(xs: List[int]) -> int { return xs[0] }\nprint(item_0([7]))\n";
    let mut vm = run_vm(src, true);
    let proto = vm.program.protos.iter().position(|p| p.name == "item_0");
    let proto = proto.expect("the callback");
    let home = GcRef(0);
    let f = Value::obj(vm.heap.alloc(Obj::Func { proto, home }));
    let xs = Obj::List(Items::from_slice(&[Value::int(7)]));
    let xs = Value::obj(vm.heap.alloc(xs));
    let mut jit = Jit::new(Arc::clone(vm.jit_shared.as_ref().expect("a run")));
    jit.entry(proto).expect("it compiles");
    vm.jit = Some(jit);
    let target = vm.callback_target(f, 1).expect("compiled");
    // No flag and no heap: what compiled code must not meet.
    vm.jit_run = Default::default();
    let ret = RetAction::Hof(HofKind::Map);
    match vm.run_callback(&target, &[xs], ret, Span::default()) {
        Ok(CallbackRun::Done(v)) => assert!(v == Value::int(7)),
        Ok(CallbackRun::Pushed | CallbackRun::NotRun) | Err(_) => panic!("it runs compiled"),
    }
}

#[path = "jit_map_tests.rs"]
mod map_tests;

#[path = "jit_inline_tests.rs"]
mod inline_tests;

#[path = "jit_facts_tests.rs"]
mod facts_tests;

#[path = "jit_virtual_tests.rs"]
mod virtual_tests;
