//! VM tests: golden parity programs.
//! Split out of `src/vm/tests.rs`. `super::*` is the parent module.

use super::*;

// ----- golden parity -----

/// Qualified-FFI-width golden: `tests/golden/ffi/ffi_qualified.chz` declares `extern fn abs(ffi.int32) ->
/// ffi.int32` — a QUALIFIED width name in an extern signature. `resolve_ctype_d` maps it to the
/// SAME `CType::Int32` the bare `int32` resolves to, so the C ABI marshalling is identical. Runs
/// wherever the `libc`/`libm` aliases resolve, otherwise prints a SKIP line naming the reason;
/// drives `run_file` (extern decls need the module-graph) and asserts byte-identical output. FFI is
/// layout-dependent, hence a real C call rather than a unit assert.
#[test]
fn golden_ffi_qualified_chz_via_run_file() {
    if let Some(why) = crate::native::cffi::platform_c_library_missing() {
        eprintln!("SKIP golden_ffi_qualified_chz_via_run_file: {why}");
        return;
    }
    let base = crate::native::std_embed::checkout_root();
    let path = base.join("tests/golden/ffi/ffi_qualified.chz");
    let expected =
        std::fs::read_to_string(base.join("tests/golden/ffi/ffi_qualified.expected")).unwrap();
    let (vm_out, _e1, vm_res, _) = run_file(&path);
    vm_res.expect("ffi_qualified.chz should run on the VM");
    assert_eq!(
        vm_out, expected,
        "vm output drifted from ffi_qualified.expected"
    );
}

/// M22: a struct defining `div`/`mod`/`neg` overloads `/`, `%`, and unary `-`. Runs byte-identical
/// against a literal golden.
#[test]
fn struct_div_mod_neg_runs() {
    let src = "import Div, Mod, Neg from std.ops\nstruct V(Div, Mod, Neg) {\n    n: int\n    fn div(self, other: V) -> V {\n        return V(self.n / other.n)\n    }\n    fn mod(self, other: V) -> V {\n        return V(self.n % other.n)\n    }\n    fn neg(self) -> V {\n        return V(-self.n)\n    }\n}\nfn main() {\n    a := V(7)\n    b := V(2)\n    print((a / b).n)\n    print((a % b).n)\n    print((-a).n)\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "3\n1\n-7\n");
}

/// A raw string is an ordinary `str` end-to-end: usable as a match-arm literal pattern
/// (regression — the pattern parser previously rejected it) with its braces kept literal,
/// byte-identical.
#[test]
fn raw_string_as_match_pattern_runs() {
    let src = "fn classify(s: str) -> str {\n    return match s {\n        r\"{}\": \"braces\"\n        _: \"other\"\n    }\n}\nfn main() {\n    print(classify(r\"{}\"))\n    print(classify(\"x\"))\n}\nmain()\n";
    assert_eq!(run_parity(src), "braces\nother\n");
}

/// M19 memory-layout lever #1 — assert the VM stores struct fields POSITIONALLY (a flat
/// `Vec<Value>`, hidden-class / `__slots__` layout) with NO per-instance field-name strings.
/// Compiles a program with `struct Point(x, y)`, drives the real `new_struct` construction path
/// (push args, call `new_struct`), then pattern-matches the heap object and verifies the field
/// Vec is `[Value::int(1), Value::int(2)]` in declaration order — names live only in the
/// StructDef. This is the type-level guard the layout change is built around (the destructure of
/// `fields` as `&Vec<Value>` would not compile against the old `Vec<(Box<str>,Value)>`).
#[test]
fn struct_positional_layout_no_per_instance_names() {
    let tokens = lexer::tokenize(
        "struct Point {\n    x: int\n    y: int\n}\nfn main() {\n    print(0)\n}\nmain()\n",
    )
    .expect("lex");
    let module = parser::parse(tokens).expect("parse");
    let program = crate::compiler::compile_module_standalone(&module).expect("compile");
    let mut vm = Vm::new(Arc::new(program));
    let span = Span::RUNTIME;
    vm.push(Value::int(1));
    vm.push(Value::int(2));
    // ROOT REDESIGN — structs are keyed by the qualified IDENTITY KEY (`<main>::Point` standalone).
    vm.new_struct("<main>::Point", 2, span).expect("new_struct");
    let Some(h) = vm.pop().as_obj() else {
        panic!("expected struct obj")
    };
    match vm.heap.get(h) {
        Obj::Struct { tid, fields, .. } => {
            let tid = *tid;
            // positional: NOT Vec<(Box<str>, Value)>
            assert_eq!(
                fields.to_vec(),
                [Value::int(1), Value::int(2)],
                "fields must be positional in declaration order, no per-instance names"
            );
            // Name is resolved from tid (no per-instance `name` field), not stored on the instance.
            assert_eq!(vm.struct_name_of_tid(tid), "<main>::Point");
        }
        _ => panic!("expected Obj::Struct"),
    }
}

/// M19 memory-layout lever #2 — assert the VM stores an enum's identity as a dense `variant_id:
/// u32` (NO per-instance `ty`/`variant` Box<str>), the enum analogue of struct `tid` (lever #1).
/// Compiles `enum Color: Red, Green, Blue`, drives the real `new_enum` construction path, then
/// pattern-matches the heap object and verifies it carries only `{ variant_id, payload }` — the
/// destructure of `payload` as `&Vec<Value>` with `variant_id` would not compile against the old
/// `{ ty, variant, payload }` shape (the type-level guard). The id is dense and stable per
/// (enum-type, variant) pair.
#[test]
fn enum_variant_id_stamped_at_construction() {
    let tokens = lexer::tokenize(
        "enum Color {\n    Red\n    Green\n    Blue\n}\nfn main() {\n    print(0)\n}\nmain()\n",
    )
    .expect("lex");
    let module = parser::parse(tokens).expect("parse");
    let program = crate::compiler::compile_module_standalone(&module).expect("compile");
    // `Green`'s dense id from the program table (resolved on the cold path). ROOT REDESIGN — the
    // enum is keyed by its qualified IDENTITY KEY (`<main>::Color` on the standalone path).
    let green_id = program
        .variants
        .get(&("<main>::Color".to_string(), "Green".to_string()))
        .expect("Green registered")
        .variant_id;
    let mut vm = Vm::new(Arc::new(program));
    let span = Span::RUNTIME;
    vm.new_enum("Green", green_id, 0, crate::base::op::Origin::None, span)
        .expect("new_enum");
    let Some(h) = vm.pop().as_obj() else {
        panic!("expected enum obj")
    };
    match vm.heap.get(h) {
        Obj::Enum {
            variant_id,
            payload,
        } => {
            assert_eq!(
                *variant_id, green_id,
                "variant_id must be the dense id stamped at construction"
            );
            let payload: &Fields = payload; // no per-instance ty/variant Box<str>
            assert!(payload.is_empty(), "nullary variant has empty payload");
        }
        _ => panic!("expected Obj::Enum"),
    }
}

/// M19 lever #2 — native `Result`/`Option` variants get FIXED low ids assigned first
/// (`Ok`=VID_OK, `Err`=VID_ERR, `Some`=VID_SOME, `None`=VID_NONE_VARIANT) so `?`/error-gating
/// can compare against compile-time constants (JIT-jump-table groundwork). User variants follow.
#[test]
fn native_result_option_have_fixed_variant_ids() {
    use crate::base::op::{VID_ERR, VID_NONE_VARIANT, VID_OK, VID_SOME};
    let tokens = lexer::tokenize("fn main() {\n    print(0)\n}\nmain()\n").expect("lex");
    let module = parser::parse(tokens).expect("parse");
    let program = crate::compiler::compile_module_standalone(&module).expect("compile");
    let vid = |e: &str, v: &str| {
        program
            .variants
            .get(&(e.to_string(), v.to_string()))
            .unwrap()
            .variant_id
    };
    assert_eq!(vid("Result", "Ok"), VID_OK);
    assert_eq!(vid("Result", "Err"), VID_ERR);
    assert_eq!(vid("Option", "Some"), VID_SOME);
    assert_eq!(vid("Option", "None"), VID_NONE_VARIANT);
    // A native-built enum (alloc_enum ⇒ Option::Some) must carry the right id.
    let mut vm = Vm::new(Arc::new(program));
    let v = vm.alloc_enum("Option", "Some", &[Value::int(7)]);
    let Some(h) = v.as_obj() else { panic!() };
    let Obj::Enum { variant_id, .. } = vm.heap.get(h) else {
        panic!("expected enum")
    };
    assert_eq!(
        *variant_id, VID_SOME,
        "native alloc_enum must stamp the fixed Some id"
    );
}

/// M19 lever #2 regression guard — a user enum declaring a variant named `Some` must NOT collapse
/// native Option identity. A native Option::Some (from `pop()`) and a user `Foo::Some` carry
/// DISJOINT ids (native VID_SOME=2 stamped directly by `alloc_enum`; user id at 4..), so `==` is
/// `false`. Before the reserved-id fix the VM printed `true`
/// (user variant shadowed `variants["Some"]`, so native construction stamped the user's id).
#[test]
fn user_variant_shadow_does_not_collapse_native_option_equality() {
    let src = "enum Foo {\n    Some(int)\n    Bar\n}\nfn opt() -> int? {\n    return [5].pop()\n}\nfn main() {\n    a := opt()\n    b := Foo.Some(5)\n    print(a == b)\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(
        vm_out, "false\n",
        "native Option::Some must not equal user Foo::Some (distinct enums)"
    );
}

/// Scoped variants — two enums may now reuse a variant name (`Color.Red` / `Light.Red`). Each
/// qualified constructor and match arm must dispatch to the right enum's variant (distinct dense
/// `variant_id`s).
#[test]
fn shared_variant_name_dispatches_per_enum() {
    let src = "enum Color {\n    Red\n    Blue\n}\nenum Light {\n    Red\n    Green\n}\nfn cname(c: Color) -> str {\n    return match c {\n        Color.Red: \"c-red\"\n        Color.Blue: \"c-blue\"\n    }\n}\nfn lname(l: Light) -> str {\n    return match l {\n        Light.Red: \"l-red\"\n        Light.Green: \"l-green\"\n    }\n}\nfn main() {\n    print(cname(Color.Red))\n    print(lname(Light.Red))\n    print(cname(Color.Blue))\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "c-red\nl-red\nc-blue\n");
}

/// M19 lever #2 regression guard — `?` on a GENUINE native Option must still work when a user enum
/// shadows the `Some` name. `pop()` stamps the fixed VID_SOME directly, so `?`'s `variant_id ==
/// VID_SOME` gate hits even though `variants["Some"]` now resolves to the user variant. Before the
/// fix the VM faulted with `'?' expects a `T?` or `T!E` value, found enum`.
#[test]
fn try_operator_works_on_native_option_under_variant_shadow() {
    let src = "enum Foo {\n    Some(int)\n    Bar\n}\nfn first(xs: List[int]) -> int? {\n    v := xs.pop()?\n    return ?v\n}\nfn main() {\n    match first([10, 20]) {\n        ?v {\n            print(\"first {v + 0}\")\n        }\n        None {\n            print(\"none\")\n        }\n    }\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(
        vm_out, "first 20\n",
        "? must unwrap a genuine native Option even under Some shadowing"
    );
}

/// M19 lever #2 — `Op::MatchArm` carries a compile-time `variant_id: u32` so match dispatch is a
/// pure-int compare (no per-arm variant-name string compare; the JIT jump-table groundwork). Asserts
/// the emitted op for a `match` on a user enum carries the dense id, not VID_NONE.
#[test]
fn match_arm_dispatches_by_variant_id() {
    let src = "enum Color {\n    Red\n    Green\n    Blue\n}\nfn pick(c: Color) -> int {\n    match c {\n        Color.Red { return 0 }\n        Color.Green { return 1 }\n        Color.Blue { return 2 }\n    }\n}\nfn main() {\n    print(pick(Color.Green))\n}\nmain()\n";
    let tokens = lexer::tokenize(src).expect("lex");
    let module = parser::parse(tokens).expect("parse");
    let program = crate::compiler::compile_module_standalone(&module).expect("compile");
    // ROOT REDESIGN — the enum is keyed by its qualified IDENTITY KEY (`<main>::Color`).
    let green_id = program
        .variants
        .get(&("<main>::Color".to_string(), "Green".to_string()))
        .expect("Green registered")
        .variant_id;
    // The emitted MatchArm for the `Green` arm must carry Green's dense id.
    let found = program.protos.iter().flat_map(|p| p.code.iter()).any(|op| {
            matches!(op, Op::MatchArm { variant, variant_id, .. } if variant == "Green" && *variant_id == green_id)
        });
    assert!(
        found,
        "MatchArm for 'Green' must carry its dense variant_id"
    );
    // And it must select the right arm at runtime.
    let out = run_capture(src).expect("vm run");
    assert_eq!(out, "1\n");
}

#[test]
fn enum_with_hash_is_usable_as_map_set_key() {
    // Regression: an enum defining `hash(self) -> int` satisfies Hashable at the CHECKER, so
    // `Set[E]`/`Map[E,V]` type-check — but the runtime must also DISPATCH the enum's hash at
    // runtime (previously they raised "enum is not hashable", crashing a check-clean program).
    let src = "import Hashable from std.cmp\nenum Color(Hashable) {\n    Red\n    Green\n    Blue\n\
                   \n    fn hash(self) -> int {\n        match self {\n            Color.Red { return 1 }\n            Color.Green { return 2 }\n            Color.Blue { return 3 }\n        }\n    }\n}\n\
                   s := {Color.Red, Color.Green, Color.Red}\n\
                   print(s.len())\n\
                   m := {Color.Blue: \"b\"}\n\
                   print(m[Color.Blue])\n";
    assert_eq!(run_parity(src), "2\nb\n");
}

/// encode/decode UTF-8 round-trip (multi-byte char): `str.encode()` then `bytes.decode()` returns
/// the original string.
#[test]
fn encode_decode_roundtrip_multibyte() {
    let src = "fn main() {\n    s := \"héllo\"\n    print(s.encode().decode())\n    print(s.encode().decode() == ?s)\n}\nmain()\n";
    let out = run(src);
    assert_eq!(out, "héllo\ntrue\n");
}

/// `bytearray.decode()` mirrors `bytes.decode()` exactly (decode the current buffer).
#[test]
fn bytearray_decode_matches_bytes() {
    let src = "fn main() {\n    print(bytearray.from_iter([104, 105]).decode())\n    print(b\"hi\".decode())\n}\nmain()\n";
    let out = run(src);
    assert_eq!(out, "hi\nhi\n");
}

/// Invalid UTF-8 `decode()` gives an error that names the bad byte, not a fault.
#[test]
fn invalid_utf8_decode_is_an_error() {
    let src = "fn main() {\n    match b\"\\xff\\xfe\".decode() {\n        ?v: print(v)\n        !e: print(e)\n    }\n    print(b\"\\xff\".decode())\n}\nmain()\n";
    let out = run(src);
    assert_eq!(
        out,
        "decode: invalid UTF-8 at byte 0 (0xff)\n!decode: invalid UTF-8 at byte 0 (0xff)\n"
    );
}

/// `List()`/`Set()`/`Map()` over a user `.next()` iterator + dedup + last-wins, against a literal
/// golden. The map last-wins on a duplicate key mirrors the `{k: v}` literal.
#[test]
fn constructors_over_user_iterator_and_dupkey() {
    let src = "import Iterator from std.iter\nstruct C(Iterator[int]) {\n    n: int\n    limit: int\n    fn next(self) -> int? {\n        if self.n >= self.limit {\n            return None\n        }\n        v := self.n\n        self.n = self.n + 1\n        return ?v\n    }\n}\nfn main() {\n    print(List.from_iter(C(0, 4)).sum())\n    print(Set.from_iter(C(0, 4)).len())\n    m := Map.from_iter([(1, \"a\"), (1, \"b\")])\n    print(m.len())\n    print(m[1])\n}\nmain()\n";
    let out = run(src);
    assert_eq!(out, "6\n4\n1\nb\n");
}

/// Parity edge: a top-level `fn` named like an enum must NOT shadow qualified-variant access
/// `Enum.Variant` (the checker and VM ignore functions in the precedence gate).
#[test]
fn qualified_variant_not_shadowed_by_function_parity() {
    let src = "enum Color {\n    Red\n    Green\n}\nfn Color() -> int {\n    return 5\n}\nprint(Color.Red)\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "Red\n");
}

/// Phase 4e — the selective `import timer from std.time` form still licenses the bare `timer(ms)`
/// call (opcode-backed, kept via the minimal std.time `native_module_sig` arm) after std.time went
/// file-backed.
#[test]
fn golden_timer_selective_import() {
    let src = "import timer from std.time\nfn main() {\n    print(timer(20).recv())\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "()\n");
}

/// `timer(ms)` in a `parallel` nursery: a spawned fiber recv-blocks on the timeout channel, PARKS,
/// and
/// is woken by the background timer `send` at the deadline — not a false deadlock (the pending
/// timer is accounted as `inflight`, vetoing the predicate while the lone fiber waits). Proves the
/// async-delivery path + the deadlock veto + the park/wake on the timer channel's key.
#[test]
fn parallel_timer_wakes_blocked_recv() {
    let src = "import timer from std.time\nfn waiter(t: Channel[()]) {\n    print(t.recv())\n}\n\
                   fn main() {\n    parallel {\n        spawn waiter(timer(20))\n    }\n}\nmain()\n";
    assert_eq!(run_capture(src).expect("parallel"), "()\n");
}

/// Format spec: every supported `{expr:spec}` case (align/fill/width/zero-pad/precision/
/// each type char/percent/sign/string-truncate, plus a bare float and a `:`-inside-index) must
/// match a literal golden.
#[test]
fn fmt_specs_parity() {
    let src = "\
m := {\"a:b\": 7}
print(\"[{m[\"a:b\"]:>4}]\")
print(\"|{42:>6}|{42:<6}|{42:^6}|\")
print(\"z={42:06}|{-7:06}\")
print(\"f={3.14159:.2f}|e={2.5:e}|p={0.1357:.1%}\")
print(\"x={255:x}|X={255:X}|b={255:b}|o={255:o}\")
print(\"s={5:+d}|{-5:+d}\")
print(\"bare={5.0}|fmt={5.0:.2f}|w={5.0:>8}\")
";
    // Every value verified against CPython's str.format mini-language (the owning ancestor).
    let expected = "[   7]\n|    42|42    |  42  |\nz=000042|-00007\n\
        f=3.14|e=2.500000e+00|p=13.6%\nx=ff|X=FF|b=11111111|o=377\n\
        s=+5|-5\nbare=5.0|fmt=5.00|w=     5.0\n";
    assert_eq!(run_capture(src).expect("vm run"), expected);
}

/// An interpolated ternary is written in parentheses: the first `:` at hole depth starts the format
/// spec, so a parenthesized ternary runs and CAN carry a spec, and a bare `{if b: a else: b}` is an
/// error that says so (TICKET-252, owner answer 2b).
#[test]
fn fmt_interpolated_ternary_parity() {
    let src = "\
b := true
print(\"val={(if b: 10 else: 20)}\")
print(\"fmt={(if b: 1 else: 2):>5}\")
";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "val=10\nfmt=    1\n");
}

/// A pathological field width is rejected (with the cap message) BEFORE any allocation — the
/// fix for the prior OOM. It is a compile-time error.
#[test]
fn pathological_width_rejected() {
    let src = "x := 1\nprint(\"{x:>100000000}\")\n";
    let vm_err = run_capture(src).expect_err("vm must reject pathological width");
    assert!(
        vm_err.to_string().contains("exceeds maximum 4096"),
        "vm: {vm_err}"
    );
}

/// `panic` AS A VALUE (`p := panic; p("boom")`) raises the recoverable `RuntimeError` through the
/// value call path — NOT a returned value / NOT silent nil. If the
/// value path returned `Ok`, an uncaught `p(...)` would fall through instead of faulting.
#[test]
fn panic_as_value_uncaught_raises() {
    let src = "fn main() {\n    p := panic\n    p(\"boom\")\n}\nmain()\n";
    let vm_err = run_capture(src).expect_err("vm: panic value must fault");
    assert_eq!(vm_err.message, "boom");
}

/// `ord`/`chr` as VALUES (`f := ord`) called back yield the same result as a direct call.
#[test]
fn ord_chr_as_value() {
    let src = "fn main() {\n    f := ord\n    g := chr\n    print(f(\"a\"))\n    print(g(66))\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "97\nB\n");
}

/// Regression (bugs 1 & 3): a user binding named like a first-class builtin fn SHADOWS the builtin
/// in value position — the compiler resolved `LoadBuiltin` before local/global binding lookup, so a
/// shadowed name
/// type-checked as the binding but printed `<builtin fn …>` at runtime. Param, global (`:=`), and
/// loop-var shadows must each resolve to the BINDING, byte-identical against the golden.
#[test]
fn user_binding_shadows_firstclass_builtin() {
    // parameter shadow
    let a = "fn f(ord: int) {\n    print(ord)\n}\nf(42)\n";
    assert_eq!(run_capture(a).expect("vm"), "42\n");
    // top-level global (`:=`) shadow, read in value position
    let b = "chr := \"hello\"\nx := chr\nprint(x)\n";
    assert_eq!(run_capture(b).expect("vm"), "hello\n");
    // loop-variable shadow
    let c = "for chr in [\"a\", \"b\"] {\n    print(chr)\n}\n";
    assert_eq!(run_capture(c).expect("vm"), "a\nb\n");
}

/// Bug 2 / bug 4: two first-class builtin-fn VALUES compare by NAME, byte-identical against the golden.
/// Each value-position use emits a fresh `Op::LoadBuiltin` → a distinct `Obj::Builtin` handle, so
/// the VM's `values_equal_guarded` (which short-circuits only on `ha == hb`) must have a dedicated
/// `(Obj::Builtin, Obj::Builtin)` name-compare arm; otherwise it falls to the `_ => Ok(false)`
/// catch-all and returns `false` where `true` is right. Covers bound values, the bare-name compare,
/// a mismatch, and list-element recursion.
#[test]
fn builtin_value_equality() {
    let src = "fn main() {\n    f := ord\n    g := ord\n    print(f == g)\n    print(ord == ord)\n    print(chr == ord)\n    print([print] == [print])\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "true\ntrue\nfalse\ntrue\n");
}

/// Bug 3: all four first-class builtins are SENDABLE — a builtin bound to a local and CAPTURED
/// into a spawned task reaches the task and runs, against a literal golden.
#[test]
fn builtin_value_crosses_tasks() {
    let src = "import std.concurrency\nfn main() {\n    f := ord\n    p := print\n    parallel {\n        spawn {\n            p(f(\"a\"))\n        }\n    }\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "97\n");
}

/// A first-class builtin fn value spawned as a DIRECT CALL callee (`f := print; spawn f(x)`,
/// distinct from the `spawn` block form above) must lower + run against a literal golden. The
/// callee reaches `prepare_worker`'s `PendingCall::Call` arm, which only handled Closure/Func —
/// a raw `Obj::Builtin` hit the reject `_` (`spawn: 'function' is not an isolable task`) on a
/// checker-accepted program. Fixed by `Lowered::Value` (TICKET-226; since M3.4 the task gets the
/// callable by handle, classified by `Vm::callable`).
#[test]
fn spawn_builtin_fn_value_as_call_callee() {
    let src = "import std.concurrency\nfn main() {\n    g := print\n    parallel {\n        spawn g(\"from-task\")\n    }\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "from-task\n");
}

/// `spawn print("hi")` — a bare first-class builtin spawned DIRECTLY (no intermediate binding),
/// symmetric with `defer print(...)`. `print` lowers to `Op::LoadBuiltin` (value position) then
/// `SpawnCall`, so the callee is an `Obj::Builtin` crossing the spawn by name.
/// The checker gate accepts it (parity-perf-0 fix); runtime prints identically.
#[test]
fn spawn_bare_builtin_print() {
    let src = "fn main() {\n    parallel {\n        spawn print(\"hi\")\n    }\n}\nmain()\n";
    let vm_out = run_capture(src).expect("vm run");
    assert_eq!(vm_out, "hi\n");
}

/// Value-form `print` (`f := print; f(x)`) keeps its (single) arg GC-ROOTED while stringifying —
/// a `Stringable` `str` method runs user code that can `collect()` at a safepoint and would sweep
/// the off-stack arg, a use-after-free. Under `gc_stress` (collect before every instruction) the
/// output must still be correct and match the non-stress run. (The value form is a
/// fixed 1-arg function; the direct call keeps the variadic/`sep=`/`end=` surface.)
#[test]
fn print_as_value_arg_rooted_under_gc_stress() {
    let src = "import Stringable from std.string\nstruct Loud(Stringable) {\n    n: int\n    fn str(self) -> str {\n        return \"L{self.n}\"\n    }\n}\n\
                   fn main() {\n    f := print\n    f(Loud(7))\n}\nmain()\n";
    let stressed = run_capture_stress(src);
    assert_eq!(stressed, "L7\n");
}

/// TICKET-264: a C-variadic extern read as a value keeps its varargs (`f := snprintf; f(buf, 64, "%s-%ld", "x", 42)`),
/// as the direct call does. The base build refused the call with `'closure' expects 3 argument(s), got 5`.
#[test]
fn a_c_variadic_extern_value_takes_its_varargs() {
    let src = "import std.ffi\nimport int32 from std.ffi\nextern \"libc\" {\n    fn snprintf(buf: ffi.ptr, n: int, fmt: str, ...) -> int32\n}\nbuf := ffi.alloc(64)\nf := snprintf\nprint(f(buf, 64, \"%s-%ld\", \"x\", 42))\nprint(ffi.load_str(buf))\nffi.free(buf)\n";
    assert_eq!(run(src), "4\nx-42\n");
}

/// A VM whose program registers the `Match` layout.
fn vm_with_match_layout() -> Vm {
    let mut program = empty_program();
    program.structs.insert(
        "Match".to_string(),
        crate::base::op::StructDef {
            fields: ["text", "start", "end", "groups"]
                .map(String::from)
                .to_vec(),
            fn_fields: Default::default(),
            methods: Default::default(),
            module_idx: 0,
            tid: 0,
            display_name: "Match".to_string(),
        },
    );
    Vm::new(Arc::new(program))
}

/// F7 — a native struct value whose fields are not its registered layout's is an internal error at
/// the seam: a missing field is never a silent `nil` in its slot, an extra one is never dropped.
#[test]
fn a_native_struct_missing_a_layout_field_is_an_internal_error() {
    use crate::native::NativeRet as N;
    let field = |k: &str, v: N| (k.to_string(), v);
    let three = || {
        vec![
            field("text", N::Str("a".to_string())),
            field("start", N::Int(0)),
            field("end", N::Int(1)),
        ]
    };
    let missing = N::Struct {
        name: "Match".to_string(),
        fields: three(),
    };
    let err = vm_with_match_layout()
        .lower_native(missing)
        .expect_err("a missing layout field must not lower to a struct");
    assert!(
        err.starts_with("internal:") && err.contains("groups"),
        "{err}"
    );
    let mut extra_fields = three();
    extra_fields.push(field("groups", N::List(vec![])));
    extra_fields.push(field("stray", N::Int(9)));
    let extra = N::Struct {
        name: "Match".to_string(),
        fields: extra_fields,
    };
    let err = vm_with_match_layout()
        .lower_native(extra)
        .expect_err("a field the layout lacks must not be dropped");
    assert!(
        err.starts_with("internal:") && err.contains("stray"),
        "{err}"
    );
    let exact = N::Struct {
        name: "Match".to_string(),
        fields: three()
            .into_iter()
            .chain([field("groups", N::List(vec![]))])
            .collect(),
    };
    assert!(vm_with_match_layout().lower_native(exact).is_ok());
}
