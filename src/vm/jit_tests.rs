//! JIT tests (extracted from `jit.rs`; `super` is the `jit` module).
//! The shared-module test and every lowering/parity case stay next to the engine they pin.

use super::*;

/// A `Jit` over its own shared state: a compile-only test does not need a run's `Vm`.
fn standalone(program: &Arc<Program>) -> Jit {
    Jit::new(Arc::new(SharedJit::new(Arc::clone(program))))
}

fn run_vm(src: &str, jit: bool) -> Vm {
    let program = crate::compiler::compile_source(src).expect("compiles");
    let mut vm = Vm::new(Arc::new(program));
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
        // `op` prints in this one: its caller deopts before the direct call by design.
        if family != "call_print/pop" {
            assert_eq!(bails, 0, "{family}: a deopt; the compiled body must run");
        }
        assert_eq!(compiled, interpreted, "{family}: output differs");
    }
}

/// A native method resolves once per call and the site keeps the entry. `host_method` used to
/// match the `MethodEntry::Native` arm and then pass only `(recv, method)` to
/// `jit_native_method`, which resolved the same entry again: every `push`/`len`/`join` paid two
/// table reads. Five pushes at one site and one `len` now resolve twice in total.
#[test]
fn a_native_method_resolves_once_per_call() {
    let src = "\
fn op(n: int) -> int {
    xs: List[int] = []
    i := 0
    while i < n {
        xs.push(i)
        i += 1
    }
    return xs.len()
}
print(op(5))
";
    let (out, runs, bails, calls) = run_counted(src);
    assert!(runs > 0, "compiled code never ran");
    assert_eq!(
        bails, 0,
        "a deopt would re-run the calls in the interpreter"
    );
    assert_eq!(out, b"5\n");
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

/// C1 — a callee that writes a parameter leaves the mutated word in its slot. A deopt must
/// restore the argument the interpreter re-reads when it re-runs the `Call`.
#[test]
fn a_callee_that_mutates_a_parameter_is_restored_on_a_deopt() {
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

/// C3 — a callee that prints before deopting is not direct-called: the interpreter performs the
/// call in the callee's own frame, so the output appears once.
#[test]
fn a_printing_callee_is_not_direct_called_after_it_deopts() {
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
    assert!(bails > 0, "the printing callee must not be direct-called");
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

print(add_one(1.5))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, _, bails) = run(src, true);
    assert!(bails > 0, "the float add must deopt");
    assert_eq!(compiled, interpreted);
    assert_eq!(String::from_utf8(compiled).unwrap(), "2.5\n");
}

/// Task 2 — a float, a string, `None` and a boxed int all cross a compiled call. Each `id*`
/// proto only reads a slot and returns it, so every entry returns through compiled code; the
/// caller's print deopts for a non-int render and the interpreter prints it identically.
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

print(idf(1.5))
print(ids(\"hi\"))
print(idn(None))
print(idi(big))
";
    let (interpreted, _, _) = run(src, false);
    let (compiled, runs, _) = run(src, true);
    assert!(
        runs >= 4,
        "each non-int call must return through compiled code (runs={runs})"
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

fn uses_set() -> int {
    s := {1, 2}
    return s.len()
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
        .position(|p| p.name == "uses_set")
        .expect("set proto");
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
    assert!(a.entry(ineligible).is_none(), "a set op refuses");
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
    let shared = Arc::new(SharedJit::new(Arc::clone(&program)));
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

/// A map literal allocates a fresh map and writes nothing reachable, so a pure map-building callee
/// is direct-called: the caller's `Call` must not deopt on a `NewMap` effect.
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
    assert_eq!(bails, 0, "a pure map-building callee must be direct-called");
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

/// Task 4 — a `!=` body inlines: `NotEq` is admitted by `inline_body_end` and, since Task 4, by
/// `op_supported` too, so the standalone compile the dispatch cache needs succeeds. Before that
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

/// A printing method is never run inside a compiled virtual frame: the helper deopts before it
/// runs, so the interpreter performs each call exactly once (no replayed output), and the output
/// matches the interpreter byte for byte.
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
    assert!(bails > 0, "the printing method must deopt");
    assert_eq!(compiled, interpreted);
    let out = String::from_utf8(compiled).unwrap();
    assert_eq!(out.matches("show 3").count(), 2, "output replayed: {out}");
}

/// A method that faults is direct-called while pure; its fault deopts at the method op, and the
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
/// writes `c.n`, then its wide add deopts; the interpreter re-runs the *caller's* call, so the
/// callee must never have been run in a replayable compiled call (D8). The counter is 1.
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
    assert!(bails > 0, "the mutating call must be refused");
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
/// (`YIELD` → `jit_reenter`), then returns through compiled code.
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
    let (compiled, _, bails) = run_one(src, true);
    assert_eq!(String::from_utf8(compiled.clone()).unwrap(), "true\n");
    // The executor's own machinery protos may deopt once each; the spin chain itself never
    // deopts — `spin`'s zero-bail pin is
    // `a_spent_budget_yields_and_reenters_the_call_chain` above.
    assert!(
        bails <= 2,
        "the spinning recursion deopted {bails} times; it must yield in place"
    );
    assert_eq!(compiled, interpreted);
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
