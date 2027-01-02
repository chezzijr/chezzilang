//! VM tests: retained-output charge, box context, method-miss messages, rendering.
//! Split out of `src/vm/tests.rs`. `super::*` is the parent module.

use super::*;

/// TICKET-195 C4: a party cut by a child's fault reports that fault; its own `defer` fault ranks
/// below the root cause.
#[test]
fn cut_owner_defer_fault_ranks_below_the_child_fault() {
    let src = r#"import std.time
r := recover {
    parallel {
        spawn {
            time.sleep_ms(20)
            panic("boom")
        }
        defer {
            panic("cleanup failed")
        }
        time.sleep_ms(1000)
    }
}
print(r)
"#;
    let entry = write_temp_chz("t195_c4", src);
    let (out, _err, res, _code) = run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    assert!(
        res.is_ok(),
        "expected Ok, got: {:?}",
        res.err().map(|e| e.message)
    );
    assert!(
        out.contains("!boom"),
        "cut owner's defer fault won: out={out:?}"
    );
}

/// TICKET-195 C5: a delivered child fault prints the faulting party's frames, never the receiver's.
#[test]
fn cut_owner_trace_is_the_childs_trace() {
    let src = r#"import std.time
fn b() {
    panic("boom")
}
fn a() {
    time.sleep_ms(50)
    b()
}
fn waiter() {
    time.sleep_ms(1000)
}
fn owner() {
    parallel {
        spawn a()
        waiter()
    }
}
owner()
"#;
    let entry = write_temp_chz("t195_c5", src);
    let (_out, _err, res, _code) = run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    let e = res.expect_err("expected a fault");
    assert!(e.message.contains("boom"), "got: {}", e.message);
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert!(names.contains(&"b"), "child's frames missing: {names:?}");
    assert!(
        !names.contains(&"waiter") && !names.contains(&"owner"),
        "receiver's frames: {names:?}"
    );
}

/// A sched under a live cap whose first `n` fibers are seeded and unstarted.
fn capped_sched(n: usize) -> Arc<MnSched> {
    let sched = Arc::new(MnSched::new(
        n,
        1,
        Arc::new(AtomicBool::new(false)),
        dl_err(),
        usize::MAX,
    ));
    sched.seed((0..n).map(mk_fiber).collect());
    sched
}

/// Run the next fiber of `sched` and finish it with a 4000-byte buffered `out`.
fn finish_with_output(sched: &MnSched) {
    let f = take_run(sched);
    sched.finish(
        f.task_index,
        0,
        TaskOutcome::Cancelled {
            out: vec![0u8; 4000],
            stderr: Vec::new(),
        },
    );
}

/// W7-26, the sampling half — `take_charge` reports GROWTH, never the running total: charging the
/// total per task would sweep on every task, and charging nothing leaves the cap unsampled. Fails if
/// `take_charge` returns the total twice or if `take_finished_streams` leaves the bytes charged.
#[test]
fn mnsched_take_charge_reports_growth_only() {
    let sched = capped_sched(2);
    assert_eq!(sched.take_charge(), 0, "nothing finished yet");
    finish_with_output(&sched);
    let first = sched.take_charge();
    assert!(first >= 4000, "one finished task's output: {first}");
    assert_eq!(sched.take_charge(), 0, "no growth since the last call");
    let (out, _, _) = sched.take_finished_streams();
    assert_eq!(out.len(), 4000);
    finish_with_output(&sched);
    assert_eq!(
        sched.take_charge(),
        first,
        "the second task grows it by the same"
    );
}

// The run's epoch (`QuiesceState::left`) is gone with the judges that read it (plan 2026-11-17):
// every way out of a wait is a `woken(n)` on the awake count. Covered by `tests/awake_count_grid.rs`
// (every `live` cell must read `deadlocks=0`).

// `on_deadlock` latches `RunHalt::Deadlock` once, when the awake count reaches 0 (plan
// 2026-11-17). Covered by `tests/deadlock_is_fatal.rs`
// `recover_does_not_catch_a_deadlock` and `tests/awake_count_grid.rs` cell `guard::task`.

/// TICKET-228 — the `no match arm` fault names a carrier by the pattern that matches it.
#[test]
fn no_arm_text_prints_pattern_syntax() {
    use crate::base::op::{VID_ERR, VID_NONE_VARIANT, VID_OK, VID_SOME};
    assert_eq!(Vm::carrier_pattern_text(VID_SOME), Some("?_"));
    assert_eq!(Vm::carrier_pattern_text(VID_OK), Some("?_"));
    assert_eq!(Vm::carrier_pattern_text(VID_ERR), Some("!_"));
    assert_eq!(Vm::carrier_pattern_text(VID_NONE_VARIANT), Some("None"));
    // A user variant keeps its name: the function answers nothing for it.
    assert_eq!(Vm::carrier_pattern_text(VID_NONE_VARIANT + 1), None);
}

/// TICKET-228 — the standalone test path (`run_capture`) and the real-graph path type a prelude
/// method result the same way, so a carrier pattern on it lowers on both.
#[test]
fn standalone_path_lowers_carrier_patterns_like_the_graph_path() {
    let cells = [
        (
            "ch := Channel[int]()\nmatch ch.try_recv() {\n    ?v {\n        print(\"got {v}\")\n    }\n    None {\n        print(\"empty\")\n    }\n}\n",
            "empty\n",
        ),
        (
            "xs := [1]\nmatch xs.pop() {\n    ?v {\n        print(v + 0)\n    }\n    None {\n        print(-1)\n    }\n}\n",
            "1\n",
        ),
        (
            "match \"7\".try_into[int]() {\n    ?v {\n        print(v + 0)\n    }\n    !e {\n        print(e)\n    }\n}\n",
            "7\n",
        ),
    ];
    for (src, want) in cells {
        assert_eq!(run_capture(src).unwrap(), want, "standalone: {src}");
        assert_eq!(super::golden_tests::golden_entry(src), want, "graph: {src}");
    }
}

/// TICKET-228 (D6) — no runtime text (print, str, interpolation, a container element, an assert
/// or fault message, `recover` text) names a removed spelling.
#[test]
fn runtime_text_names_no_removed_spelling() {
    let show = "print(x)\nprint(\"{x}\")\nprint(\"{x}\")\nprint([x])\nprint({\"k\": x})\n";
    let progs = [
        format!("x: int? = 1\n{show}"),
        format!("x: int? = None\n{show}"),
        format!("x: int!str = !\"bad\"\n{show}"),
        format!("x: int!str = 2\n{show}"),
        "x: int? = 1\nassert x == None\n".to_string(),
        "x := recover: panic(\"p\")\nprint(x)\nprint([x])\n".to_string(),
        "fn f() -> int!str {\n    return !\"bad\"\n}\nv := f()?\nprint(v)\n".to_string(),
    ];
    for src in &progs {
        let text = match run_capture(src) {
            Ok(out) => out,
            Err(e) => e.message,
        };
        let hit = text
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .find(|w| ["Option", "Result", "Some", "Ok", "Err"].contains(w));
        assert_eq!(hit, None, "{src}\n-> {text}");
        assert!(!text.is_empty(), "{src}");
    }
}

#[test]
fn spawn_one_line_native_call_that_waits_does_not_panic() {
    let src = "fn main() {\n    ch := Channel[int](1)\n    n := 0\n    parallel {\n        for _ in 0..50 {\n            spawn ch.send(1)\n        }\n        for _ in 0..50 {\n            v := ch.recv() else: panic(\"ch closed\")\n            n += v\n        }\n    }\n    print(n)\n}\nmain()\n";
    assert_eq!(run_capture(src).expect("spawn ch.send"), "50\n");
}

/// TICKET-235 — the receiver and the arguments of a one-line `spawn` are evaluated in the parent,
/// at the `spawn` (Go's `go f(x)`); only the call runs in the task. Goes red when an operand is
/// evaluated inside the entry thunk: `body` then prints before `pick`, and the second program
/// stops reporting the deadlock.
#[test]
fn spawn_call_operands_are_evaluated_in_the_parent() {
    assert_eq!(
        run_capture("fn pick(c: Channel[int]) -> Channel[int] {\n    print(\"pick\")\n    return c\n}\nfn val() -> int {\n    print(\"val\")\n    return 7\n}\nfn main() {\n    ch := Channel[int](1)\n    parallel {\n        spawn pick(ch).send(val())\n        print(\"body\")\n        print(ch.recv())\n    }\n}\nmain()\n").unwrap(),
        "pick\nval\nbody\n7\n"
    );
    let e = run_capture("fn main() {\n    a := Channel[int](1)\n    parallel {\n        spawn print(a.recv())\n        a.send(1)\n    }\n}\nmain()\n")
        .expect_err("the parent's recv has no sender yet");
    // Go twin: `go f(<-a)` receives in the parent before the `go`: fatal, all asleep.
    assert_deadlock(&e, &[("recv() on an empty channel", 4)]);
}

/// TICKET-235 — a fault inside a one-line native spawn names the user's `spawn` line, in the
/// fault position and in the one trace frame the entry thunk adds. Before the fix the trace was
/// empty.
#[test]
fn a_fault_in_a_one_line_native_spawn_names_the_spawn_line() {
    let src = "fn main() {\n    ch := Channel[int](1)\n    ch.close()\n    parallel {\n        spawn ch.send(1)\n    }\n    print(\"ok\")\n}\nmain()\n";
    let entry = write_temp_chz("t235_trace", src);
    let (_out, _err, res, _code) = run_file(&entry);
    let _ = std::fs::remove_file(&entry);
    let e = res.expect_err("expected a fault");
    assert!(
        e.message.contains("send on a closed channel"),
        "got: {}",
        e.message
    );
    assert_eq!(e.span.line, 5);
    let names: Vec<&str> = e.trace.iter().map(|f| f.function.as_str()).collect();
    assert_eq!(names, ["<spawned task>"]);
    assert_eq!(e.trace[0].span.line, 5);
}

/// M1.7 — one heap core per run: two `Vm::new` roots are two runs with two cores (above), and a
/// worker built in a run (a task's payload `Vm`, a runner or joiner shell, a box context) is a
/// handle on its root's core.
#[test]
fn a_worker_shares_its_roots_heap_core() {
    let root = Vm::new(Arc::new(empty_program()));
    let worker = root.spawn_worker();
    let nested = worker.spawn_worker();
    assert_eq!(worker.heap.id(), root.heap.id());
    assert_eq!(nested.heap.id(), root.heap.id());
}

/// M1.6 — a `print` / `eprint` inside a box call lands in its caller's stream, at the place of the
/// call: for the root task, for each spawned sibling (flushed in task order at the join), and for a
/// box call made from inside another box call. `t1` parks on a channel with output already
/// buffered, so `t2` runs on the same shell while `t1`'s buffer is parked. The box contexts set
/// `owns_side`, so this pins that the side-state flag never carries the output stream into a box.
#[test]
fn box_print_goes_to_caller_with_owns_side() {
    let src = r#"import Shared from std.concurrency
import eprint from std.io

fn note(tag: str, x: int) -> int {
    print(tag + " inside")
    eprint(tag + " err inside")
    return x + 1
}

fn nested(t: Shared[int], tag: str, x: int) -> int {
    print(tag + " outer before")
    t.update(fn(y): note(tag + " nested", y))
    print(tag + " outer after")
    return x + 1
}

fn bump(s: Shared[int], t: Shared[int], tag: str, ch: Channel[int], waits: bool) {
    print(tag + " before")
    eprint(tag + " err before")
    s.update(fn(x): note(tag, x))
    if waits {
        _ := ch.recv()
    } else {
        ch.send(1)
    }
    print(tag + " between")
    s.update(fn(x): nested(t, tag, x))
    print(tag + " after")
    eprint(tag + " err after")
}

fn main() {
    s := Shared[int](0)
    t := Shared[int](0)
    ch := Channel[int]()
    print("main before")
    s.update(fn(x): note("main", x))
    parallel {
        spawn bump(s, t, "t1", ch, true)
        spawn bump(s, t, "t2", ch, false)
    }
    s.update(fn(x): nested(t, "main2", x))
    print("main after")
}

main()
"#;
    struct Workers(#[allow(dead_code)] std::sync::MutexGuard<'static, ()>);
    impl Drop for Workers {
        fn drop(&mut self) {
            crate::vm::set_worker_count(crate::vm::test_baseline_worker_count());
        }
    }
    let _workers = Workers(
        crate::vm::TEST_WORKER_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    );
    let task = |t: &str| {
        format!(
            "{t} before\n{t} inside\n{t} between\n{t} outer before\n{t} nested inside\n\
             {t} outer after\n{t} after\n"
        )
    };
    let want_out = format!(
        "main before\nmain inside\n{}{}main2 outer before\nmain2 nested inside\n\
         main2 outer after\nmain after\n",
        task("t1"),
        task("t2")
    );
    let task_err =
        |t: &str| format!("{t} err before\n{t} err inside\n{t} nested err inside\n{t} err after\n");
    let want_err = format!(
        "main err inside\n{}{}main2 nested err inside\n",
        task_err("t1"),
        task_err("t2")
    );
    for workers in [1, 2, crate::vm::test_baseline_worker_count()] {
        crate::vm::set_worker_count(workers);
        let path = write_temp_chz("m16_box_print", src);
        let (out, err, res, code) = run_file_with(&path, crate::native::HostConfig::default());
        let _ = std::fs::remove_file(&path);
        assert!(
            res.is_ok() && code.is_none(),
            "workers={workers}: {res:?} {err}"
        );
        assert_eq!(out, want_out, "stdout at workers={workers}");
        assert_eq!(err, want_err, "stderr at workers={workers}");
    }
}

/// TICKET-246 (F1) / M3.5 — every renderer terminates on every box cycle and every container
/// cycle inside a box, with the cycle marker. Grid: renderer {`Vm::display`, `stringify`} x box
/// {Shared, RwShared, Atomic} x shape {no cycle, holds itself, through a `List`, through a struct,
/// two boxes holding each other, a list that holds itself, one list twice}. Each cell runs on its
/// own thread under a ten-second wait, so a renderer that recurses while it holds a payload lock
/// fails its cell instead of hanging the run.
#[test]
fn display_box_grid_terminates_on_every_cycle() {
    use std::sync::mpsc;
    #[derive(Clone, Copy, Debug)]
    enum Kind {
        Shared,
        RwShared,
        Atomic,
    }
    #[derive(Clone, Copy, Debug)]
    enum Shape {
        NoCycle,
        Itself,
        ThroughList,
        ThroughStruct,
        EachOther,
        ListCycle,
        ListTwice,
    }
    #[derive(Clone, Copy, Debug)]
    enum Renderer {
        Display,
        Stringify,
    }
    // A box of `kind` on the heap.
    fn new_box(vm: &mut Vm, kind: Kind) -> Value {
        Value::obj(vm.heap.alloc(match kind {
            Kind::Shared => Obj::Shared(Arc::new(SharedCore::new(Value::nil()))),
            Kind::RwShared => Obj::RwShared(Arc::new(RwSharedCore::new(Value::nil()))),
            Kind::Atomic => Obj::Atomic(Arc::new(AtomicCore::new(Value::nil()))),
        }))
    }
    fn set(vm: &Vm, b: Value, v: Value) {
        match vm.heap.get(b.as_obj().expect("a box")) {
            Obj::Shared(c) => c.v.set(v),
            Obj::RwShared(c) => c.v.set(v),
            Obj::Atomic(c) => c.store(v),
            _ => unreachable!(),
        }
    }
    fn list(vm: &mut Vm, items: Vec<Value>) -> Value {
        Value::obj(vm.heap.alloc(Obj::List(items.into())))
    }
    fn cell(kind: Kind, shape: Shape, renderer: Renderer) -> String {
        let mut vm = Vm::new(Arc::new(empty_program()));
        let b = new_box(&mut vm, kind);
        match shape {
            Shape::NoCycle => set(&vm, b, Value::int(1)),
            Shape::Itself => set(&vm, b, b),
            Shape::ThroughList => {
                let l = list(&mut vm, vec![b]);
                set(&vm, b, l);
            }
            Shape::ThroughStruct => {
                let n = Value::obj(vm.heap.alloc(Obj::Struct {
                    tid: crate::base::op::TID_NONE,
                    fields: Fields::from_vec(vec![b]),
                }));
                set(&vm, b, n);
            }
            Shape::EachOther => {
                let other = new_box(&mut vm, kind);
                set(&vm, other, b);
                set(&vm, b, other);
            }
            Shape::ListCycle => {
                let l = list(&mut vm, vec![Value::nil()]);
                let Obj::List(items) = vm.heap.get(l.as_obj().unwrap()) else {
                    unreachable!()
                };
                items.set(&vm.heap, 0, l);
                set(&vm, b, l);
            }
            Shape::ListTwice => {
                let x = list(&mut vm, vec![Value::int(1)]);
                let l = list(&mut vm, vec![x, x]);
                set(&vm, b, l);
            }
        }
        match renderer {
            Renderer::Display => vm.display(b),
            Renderer::Stringify => vm.stringify(b, Span::default(), 0).expect("renders"),
        }
    }
    for kind in [Kind::Shared, Kind::RwShared, Kind::Atomic] {
        let l = format!("{kind:?}");
        for (shape, want) in [
            (Shape::NoCycle, format!("{l}(1)")),
            (Shape::Itself, format!("{l}({l}(...))")),
            (Shape::ThroughList, format!("{l}([{l}(...)])")),
            // Every box holds the value itself (M3.2 / M3.3), and this fixture's empty program declares no struct `N`, so the struct
            // prints with no name. The cell's subject is the cycle marker;
            // `tests/chz/suites/box_grid_test.chz` runs the same shape with a declared struct.
            (Shape::ThroughStruct, format!("{l}(?(0={l}(...)))")),
            (Shape::EachOther, format!("{l}({l}({l}(...)))")),
            // A container back edge is the print path's marker (CPython `[[...]]`); one object
            // reached twice is no cycle (Go `fmt` prints `[[1] [1]]`).
            (Shape::ListCycle, format!("{l}([[...]])")),
            (Shape::ListTwice, format!("{l}([[1], [1]])")),
        ] {
            for renderer in [Renderer::Display, Renderer::Stringify] {
                let (tx, rx) = mpsc::channel();
                std::thread::Builder::new()
                    .stack_size(VM_STACK_BYTES)
                    .spawn(move || {
                        let _ = tx.send(cell(kind, shape, renderer));
                    })
                    .unwrap();
                let got = rx
                    .recv_timeout(std::time::Duration::from_secs(10))
                    .unwrap_or_else(|_| panic!("{kind:?} x {shape:?} x {renderer:?}: no render"));
                assert_eq!(got, want, "{kind:?} x {shape:?} x {renderer:?}");
            }
        }
    }
    // Outside a box the `&self` render keeps its depth guard (fault text is unchanged: a cyclic
    // list is `<...>`), and the print path keeps its own `repr_active` marker.
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            let mut vm = Vm::new(Arc::new(empty_program()));
            let l = list(&mut vm, vec![Value::nil()]);
            let Obj::List(items) = vm.heap.get(l.as_obj().unwrap()) else {
                unreachable!()
            };
            items.set(&vm.heap, 0, l);
            let shown = (
                vm.display(l),
                vm.stringify(l, Span::default(), 0).expect("renders"),
            );
            let _ = tx.send(shown);
        })
        .unwrap();
    let shown = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("an unboxed cycle renders");
    assert_eq!(shown, ("<...>".to_string(), "[[...]]".to_string()));
    // Shape "guard held by another task" (a writer sits in a slow closure, or readers read): the
    // `&self` renderer builds fault messages and must not wait. M3.3: it reads the box's one slot
    // and takes no guard, so it shows the value at once, for every mode a holder can be in.
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .stack_size(VM_STACK_BYTES)
        .spawn(move || {
            let mut vm = Vm::new(Arc::new(empty_program()));
            let shared = Arc::new(SharedCore::new(Value::int(1)));
            let rw = Arc::new(RwSharedCore::new(Value::int(1)));
            let hs = vm.heap.alloc(Obj::Shared(Arc::clone(&shared)));
            let hr = vm.heap.alloc(Obj::RwShared(Arc::clone(&rw)));
            let mut shown = Vec::new();
            for (lock, mode) in [
                (&shared.lock, GuardMode::Write),
                (&rw.lock, GuardMode::Write),
                (&rw.lock, GuardMode::Read),
            ] {
                let held = super::core::try_update_guard(GuardKey { lock, mode }, u64::MAX - 77)
                    .expect("a free guard");
                shown.push(vm.display(Value::obj(hs)));
                shown.push(vm.display(Value::obj(hr)));
                drop(held);
            }
            let _ = tx.send(shown);
        })
        .unwrap();
    let shown = rx
        .recv_timeout(std::time::Duration::from_secs(10))
        .expect("Vm::display waited for a held box guard");
    assert_eq!(shown, ["Shared(1)", "RwShared(1)"].repeat(3));
}

/// TICKET-248 — a missing-method fault and an operand fault name a carrier value by its kind in
/// plain words and by the way the user writes its type, never `enum`, `Option` or `Result`.
/// `run_capture` skips the checker; no checker-clean program reaches the two method-miss sites.
#[test]
fn a_method_miss_names_a_carrier_as_the_user_writes_it() {
    const OPT: &str = "an optional value (`T?`)";
    const RES: &str = "a result value (`T!E`)";
    let cells = [
        (
            "o: int? = ?5\nprint(o.foo())\n",
            format!("{OPT} has no method 'foo'"),
        ),
        (
            "o: int? = None\nprint(o.foo())\n",
            format!("{OPT} has no method 'foo'"),
        ),
        (
            "o: int!str = ?5\nprint(o.foo())\n",
            format!("{RES} has no method 'foo'"),
        ),
        (
            "o: int!str = !\"e\"\nprint(o.foo())\n",
            format!("{RES} has no method 'foo'"),
        ),
        (
            "o: int? = ?5\nprint(o + o)\n",
            format!("{OPT} has no 'add' method"),
        ),
        (
            "o: int!str = ?5\nprint(o + o)\n",
            format!("{RES} has no 'add' method"),
        ),
        (
            "o: int? = ?5\nprint(o + 1)\n",
            format!("cannot apply Add to {OPT} and int"),
        ),
    ];
    for (src, expect) in cells {
        let got = match run_capture(src) {
            Ok(o) => format!("ran: {o:?}"),
            Err(e) => e.message,
        };
        assert_eq!(got, expect, "src: {src}");
    }
}

/// TICKET-252: a hole's text is read once, as written. Expected values are CPython 3.12+ f-string output.
#[test]
fn interpolation_hole_text_is_read_once() {
    let cells: Vec<(&str, &str)> = vec![
        (
            "a := \"{'\\\\n'}\"\nprint(a.len(), a == \"\\\\n\")\n",
            "2 true\n",
        ),
        (
            "line := \"a\\\\nb\"\nprint(\"{line.replace('\\\\n', ' ')}\")\n",
            "a b\n",
        ),
        ("x := 5\nprint(\"\\u{7B}x\\u{7D}\")\n", "{x}\n"),
        ("x := 5\nprint(\"\"\"{x +\n 1}\"\"\")\n", "6\n"),
    ];
    let run = |src: &str| match run_capture(src) {
        Ok(o) => o,
        Err(e) => e.message,
    };
    for (src, expect) in cells {
        assert_eq!(run(src), expect, "src: {src}");
    }

    // Every expected value below is CPython 3.14.7 f-string output (python3 run on the equivalent
    // f-string, the same cell in all four literal kinds). Deliberate differences, each on its row:
    // DEC-018 (`a{4}b`), every literal interpolates (`'}}'`), a Chezzi `str` has no `\x` escape, and
    // a hole is code, so a backslash there is an error.
    //
    // In a hole template `¤` is the quote other than the literal's own, `§` is the literal's own
    // quote and `↵` is a real line break. `¤` in an expected value is the other quote too.
    const PRELUDE: &str = "x := 5\nw := 4\nc := true\nd := {\"k\": 7}\nxs := [\"a\", \"b\"]\n";
    // (open, close, the other quote)
    const KINDS: [(&str, &str, &str); 4] = [
        ("\"", "\"", "'"),
        ("'", "'", "\""),
        ("\"\"\"", "\"\"\"", "'"),
        ("'''", "'''", "\""),
    ];

    // HOLE axis x KIND axis: content, layout and spec of one hole.
    let holes: Vec<(&str, &str)> = vec![
        (r#"x"#, "5"),
        (r#"¤\\n¤.len()"#, "2"),
        (r#"¤\n¤.len()"#, "1"),
        (r#"¤\\\\¤.len()"#, "2"),
        (r#"¤a\\tb¤.len()"#, "4"),
        (r#"¤it\¤s¤"#, "it¤s"),
        (r#"¤\u{41}¤"#, "A"),
        (r#"r¤\\d¤.len()"#, "3"),
        (r#"r¤\d¤.len()"#, "2"),
        (r#"b¤\\x41¤"#, "b'\\\\x41'"),
        // A Chezzi `str` has no `\x`; a `b` literal has it, so CPython's `b'A'` holds here.
        (r#"b¤\x41¤"#, "b'A'"),
        (r#"d[§k§]"#, "7"),
        (r#"§{x}§"#, "5"),
        (r#"¤#¤"#, "#"),
        (r#"¤:¤"#, ":"),
        // DELIBERATE: every Chezzi literal interpolates, a nested one included, so it writes `}}`
        // where CPython writes `'}'`.
        (r#"¤}}¤"#, "}"),
        (r#" {¤a¤: 1}[¤a¤] "#, "1"),
        (r#"[y * 2 for y in [1, 2]]"#, "[2, 4]"),
        (r#"xs[0..1].len()"#, "1"),
        (r#"(if c: 1 else: 2)"#, "1"),
        (r#"(fn(): 1)()"#, "1"),
        (r#"x + 1"#, "6"),
        (r#"x +↵ 1"#, "6"),
        (r#"x↵ + 1"#, "6"),
        (r#"(x +↵ 1)"#, "6"),
        (r#"x + 1 # c↵"#, "6"),
        (r#"xs↵ .len()↵ .str()"#, "2"),
        (r#"x:>4"#, "   5"),
        (r#"x:>{w}"#, "   5"),
        (r#"x:\u{3E}4"#, "   5"),
        (r#"x:\u{7B}>4"#, "{{{5"),
        (r#"x:¤>4"#, "¤¤¤5"),
        (r#"d[§k§]:>{w}"#, "   7"),
    ];
    for (open, close, other) in KINDS {
        let own = &open[..1];
        for (hole, expect) in &holes {
            let hole = hole
                .replace('¤', other)
                .replace('§', own)
                .replace('↵', "\n");
            let expect = expect.replace('¤', other);
            let src = format!("{PRELUDE}print({open}{{{hole}}}{close})\n");
            assert_eq!(run(&src), format!("{expect}\n"), "src: {src}");
        }
    }

    // OUTER axis: an escaped special in the literal's own text is text, not syntax.
    let outers: Vec<(&str, &str)> = vec![
        (r#"\u{7B}x\u{7D}"#, "{x}"),
        (r#"a\u{7B}{x}\u{7D}b"#, "a{5}b"),
        (r#"a\u{7D}"#, "a}"),
        (r#"\u{7B}"#, "{"),
        (r#"\\{x}"#, "\\5"),
        (r#"{{x}} {{{x}}}"#, "{x} {5}"),
        // DELIBERATE (DEC-018): a hole of ASCII digits is text. CPython prints `a4b`.
        (r#"a{4}b"#, "a{4}b"),
    ];
    for (open, close, _) in KINDS {
        for (text, expect) in &outers {
            let src = format!("{PRELUDE}print({open}{text}{close})\n");
            assert_eq!(run(&src), format!("{expect}\n"), "src: {src}");
        }
    }

    // KIND axis: raw and bytes literals do not interpolate.
    assert_eq!(run(&format!("{PRELUDE}print(r\"{{x}}\")\n")), "{x}\n");
    assert_eq!(run(&format!("{PRELUDE}print(b\"{{x}}\")\n")), "b'{x}'\n");

    // ESCAPE axis: each escape resolves once. CPython 3.14.7: `len('\L') == 1`, `'\L' == "\L"` and
    // `len('\\L') == 2` for the seven letters.
    for (letter, _) in crate::lexer::ESCAPES {
        let escaped = format!("'\\{letter}'");
        let written = if letter == '\\' || letter == '\'' {
            format!("'\\\\\\{letter}'")
        } else {
            format!("'\\\\{letter}'")
        };
        let src = format!("print(\"{{{escaped}.len()}}\", {escaped} == \"\\{letter}\")\n");
        assert_eq!(run(&src), "1 true\n", "src: {src}");
        let src = format!("print(\"{{{written}.len()}}\")\n");
        assert_eq!(run(&src), "2\n", "src: {src}");
    }

    // ERROR axis: (literal, a substring of the message). CPython rejects each one except the two
    // marked: `'}'` (DELIBERATE, see above) and `\x41` (a Chezzi `str` has no `\x`).
    let errors: Vec<(&str, &str)> = vec![
        (r##""{d[\"k\"]}""##, "backslash"),
        (r##""{x\t+ 1}""##, "backslash"),
        (r##""{x\u{3A}>4}""##, "backslash"),
        (r##""{x \u{23} tail}""##, "backslash"),
        (r##""{if c: 1 else: 2}""##, "parentheses"),
        (r##""{1 + if c: 1 else: 2}""##, "parentheses"),
        (r##""{fn(): 1}""##, "parentheses"),
        (r##""{x # c}""##, "'#' starts a comment"),
        (r##""a{x""##, "unterminated '{'"),
        (
            r##""{x:{w:3}}""##,
            "nested field cannot carry its own format spec",
        ),
        (r##""{x)}""##, "unmatched"),
        (r##""{'}'}""##, "unmatched '}'"),
        (r##""{'\x41'}""##, "unknown escape"),
    ];
    for (lit, expect) in errors {
        let src = format!("{PRELUDE}print({lit})\n");
        match run_capture(&src) {
            Ok(o) => panic!("src: {src} ran: {o:?}"),
            Err(e) => assert!(
                e.message.contains(expect),
                "src: {src} message: {}",
                e.message
            ),
        }
    }
}

/// M3.5 fix round 1 — a value with TWO self edges renders fast on every render path: a depth fault
/// in one child stops the walk (it does not render each sibling to the depth limit, 2^depth).
/// Grid: shape {struct, list, map} x {unboxed, boxed} x path {print, `str()`, an unhandled `!e`
/// fault}, plus the `&self` `no field` paths of `get_field` / `set_field`. A set cannot hold
/// itself (a `Set` is not `Hashable`). Goldens: BASE 95aa3642, except a box, which prints its live
/// value (M3.5 by design). Each cell runs under a ten-second watchdog.
#[test]
fn a_value_with_two_self_edges_renders_fast_on_every_path() {
    use std::sync::mpsc;
    fn watch<T: Send + 'static>(what: String, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .stack_size(VM_STACK_BYTES)
            .spawn(move || {
                let _ = tx.send(f());
            })
            .unwrap();
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .unwrap_or_else(|_| panic!("{what}: no render in 10 s"))
    }
    const HDR: &str = "import Shared from std.concurrency\nstruct N {\n    id: int\n    kids: List[Any]\n    fn error(self) -> str {\n        return \"m\"\n    }\n}\nstruct E {\n    v: Any\n    fn error(self) -> str {\n        return \"e\"\n    }\n}\nfn mk_s() -> N {\n    n := N(1, [])\n    n.kids.push(n)\n    n.kids.push(n)\n    return n\n}\nfn mk_l() -> List[Any] {\n    xs: List[Any] = []\n    xs.push(xs)\n    xs.push(xs)\n    return xs\n}\nfn mk_m() -> Map[str, Any] {\n    m: Map[str, Any] = {}\n    m[\"a\"] = m\n    m[\"b\"] = m\n    return m\n}\nfn fail(v: Any) -> int!E {\n    return !E(v)\n}\n";
    let cells = [
        ("mk_s()", "N(id=1, kids=[..., ...])", "<...>"),
        ("mk_l()", "[[...], [...]]", "<...>"),
        ("mk_m()", "{'a': {...}, 'b': {...}}", "<...>"),
        (
            "Shared(mk_s())",
            "Shared(N(id=1, kids=[..., ...]))",
            "E(v=Shared(N(id=1, kids=[..., ...])))",
        ),
        (
            "Shared(mk_l())",
            "Shared([[...], [...]])",
            "E(v=Shared([[...], [...]]))",
        ),
        (
            "Shared(mk_m())",
            "Shared({'a': {...}, 'b': {...}})",
            "E(v=Shared({'a': {...}, 'b': {...}}))",
        ),
    ];
    for (value, shown, fault) in cells {
        let src = format!("{HDR}v: Any = {value}\nprint(v)\nprint(\"{{v}}\")\nx := fail(v)?\n");
        let got = watch(value.to_string(), move || {
            run_capture(&src).map_err(|e| e.message)
        });
        let err = got.expect_err("the `?` faults");
        assert!(
            err.ends_with(&format!("unhandled error: {fault}")),
            "{value}: fault text {err:?}"
        );
        let out = watch(format!("{value} print"), {
            let src = format!("{HDR}v: Any = {value}\nprint(v)\nprint(\"{{v}}\")\n");
            move || run_capture(&src).expect("prints")
        });
        assert_eq!(out, format!("{shown}\n{shown}\n"), "{value}: print / str");
    }
    // The `&self` `no field` paths: a struct whose one field is a list holding it twice.
    for set in [false, true] {
        let msg = watch(format!("no field set={set}"), move || {
            let mut vm = Vm::new(Arc::new(empty_program()));
            let l = Value::obj(
                vm.heap
                    .alloc(Obj::List(vec![Value::nil(), Value::nil()].into())),
            );
            let s = Value::obj(vm.heap.alloc(Obj::Struct {
                tid: crate::base::op::TID_NONE,
                fields: Fields::from_vec(vec![l]),
            }));
            let Obj::List(items) = vm.heap.get(l.as_obj().unwrap()) else {
                unreachable!()
            };
            items.set(&vm.heap, 0, s);
            items.set(&vm.heap, 1, s);
            vm.push(s);
            if set {
                vm.push(Value::int(1));
                vm.set_field("zz", crate::base::op::NO_IC, Span::default())
            } else {
                vm.get_field("zz", crate::base::op::NO_IC, Span::default())
            }
            .expect_err("no such field")
            .message
        });
        assert_eq!(msg, "no field 'zz' on <...>", "set={set}");
    }
}
