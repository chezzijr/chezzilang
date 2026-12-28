//! Checker tests: generators, assert, print, test fn, bytes/bytearray, conversions, un-inferable
//! type params, Iterable, return paths, nil, panic, enum methods, casts.
//! Split out of `src/checker/tests.rs`. `super::*` is the parent module.

use super::*;

// ===== generators (experimental, VM-only) =====

#[test]
fn generator_basic_ok() {
    // A generator declares `-> Iterator[T]`, yields T, and its result drives a `for` (x: int).
    ok(
        "import Iterator from std.iter\nfn count() -> Iterator[int] {\n    yield 1\n    yield 2\n}\n\nfn use() -> int {\n    s := 0\n    for x in count() {\n        s = s + x\n    }\n    return s\n}\n",
    );
}

#[test]
fn generator_for_binds_element_type() {
    // `for x in count()` must bind `x: int`, so using it as a str is a type error.
    rejects(
        "import Iterator from std.iter\nfn count() -> Iterator[int] {\n    yield 1\n}\n\nfn use() {\n    for x in count() {\n        print(x + \"a\")\n    }\n}\n",
        "",
    );
}

#[test]
fn generator_yield_type_mismatch_rejected() {
    rejects(
        "import Iterator from std.iter\nfn g() -> Iterator[int] {\n    yield \"nope\"\n}\n",
        "expected yield type int",
    );
}

#[test]
fn generator_missing_iterator_return_rejected() {
    rejects(
        "fn g() -> int {\n    yield 1\n}\n",
        "must declare a return type of `Iterator[T]`",
    );
}

#[test]
fn generator_infers_element_type_no_annotation() {
    // No `-> Iterator[T]`: a generator writes its element type; it is not inferred from a yield.
    rejects(
        "fn count() {\n    yield 1\n    yield 2\n}\nfn use() -> int {\n    s := 0\n    for x in count() {\n        s = s + x\n    }\n    return s\n}\n",
        "must declare a return type of `Iterator[T]`",
    );
}

#[test]
fn generator_inferred_element_recovered_not_unknown() {
    // The inferred element is the CONCRETE first-yield type (int), NOT a permissive `Unknown`:
    // `x + "a"` (int + str) must be rejected — proves inference pins a real type.
    rejects(
        "import Iterator from std.iter\nfn count() -> Iterator[int] {\n    yield 1\n}\nfn use() {\n    for x in count() {\n        print(x + \"a\")\n    }\n}\n",
        "",
    );
}

#[test]
fn generator_inferred_struct_method_no_annotation() {
    // The same rule for a method: an un-annotated generator `each` is rejected.
    rejects(
        "struct Box {\n    n: int\n    fn each(self) {\n        i := 0\n        while i < self.n {\n            yield i\n            i = i + 1\n        }\n    }\n}\nfn use() -> int {\n    b := Box(3)\n    s := 0\n    for x in b.each() {\n        s = s + x\n    }\n    return s\n}\n",
        "must declare a return type of `Iterator[T]`",
    );
}

#[test]
fn generator_explicit_annotation_still_works() {
    // The explicit `-> Iterator[T]` path is untouched: annotation still validates yields against T.
    ok(
        "import Iterator from std.iter\nfn count() -> Iterator[int] {\n    yield 1\n    yield 2\n}\n",
    );
    rejects(
        "import Iterator from std.iter\nfn count() -> Iterator[int] {\n    yield \"x\"\n}\n",
        "expected yield type int",
    );
}

#[test]
fn generator_return_value_rejected() {
    rejects(
        "import Iterator from std.iter\nfn g() -> Iterator[int] {\n    yield 1\n    return 5\n}\n",
        "cannot `return` a value",
    );
}

#[test]
fn generator_explicit_next_ok() {
    // A generator result is an `Iterator[int]`; `.next()` returns `Option[int]`, drivable explicitly.
    ok(
        "import Iterator from std.iter\nfn count() -> Iterator[int] {\n    yield 1\n}\n\nfn use() {\n    g := count()\n    match g.next() {\n        ?v: print(v)\n        None: print(-1)\n    }\n}\n",
    );
}

#[test]
fn iterator_value_unknown_method_rejected() {
    rejects(
        "import Iterator from std.iter\nfn count() -> Iterator[int] {\n    yield 1\n}\n\nfn use() {\n    g := count()\n    g.bogus()\n}\n",
        "has no method 'bogus'",
    );
}

#[test]
fn yield_outside_generator_rejected() {
    rejects(
        "yield 1\n",
        "`yield` can only appear inside a generator function",
    );
}

#[test]
fn generator_defer_rejected() {
    rejects(
        "import Iterator from std.iter\nfn g() -> Iterator[int] {\n    defer print(0)\n    yield 1\n}\n",
        "'defer' is not allowed inside a generator body",
    );
}

#[test]
fn generator_spawn_rejected() {
    rejects(
        "import Iterator from std.iter\nfn g() -> Iterator[int] {\n    parallel {\n        spawn print(0)\n    }\n    yield 1\n}\n",
        "'parallel' is not allowed inside a generator body",
    );
}

#[test]
fn generator_yield_only_in_recover_ok() {
    // A generator whose only `yield` lives in a `recover` block is valid (detected as a generator,
    // so `yield` is legal there) — guards the parser/checker recover-descent fix.
    ok(
        "import Iterator from std.iter\nfn g() -> Iterator[int] {\n    x := recover {\n        yield 1\n        1\n    }\n    print(x)\n}\n",
    );
}

#[test]
fn generator_defer_in_recover_rejected() {
    // The `defer` ban must not be bypassable by nesting inside a `recover` block.
    rejects(
        "import Iterator from std.iter\nfn cleanup() {\n    print(\"c\")\n}\nfn g() -> Iterator[int] {\n    yield 0\n    x := recover {\n        defer cleanup()\n        1\n    }\n    print(x)\n}\n",
        "'defer' is not allowed inside a generator body",
    );
}

#[test]
fn generator_bare_return_ok() {
    // A bare `return` inside a generator stops it early — legal.
    ok(
        "import Iterator from std.iter\nfn g() -> Iterator[int] {\n    yield 1\n    return\n    yield 2\n}\n",
    );
}

// ===== assert =====

#[test]
fn assert_non_bool_cond_rejected() {
    rejects("assert 1\n", "assert condition must be bool");
}

#[test]
fn assert_non_str_msg_rejected() {
    rejects("assert true, 5\n", "assert message must be str");
}

#[test]
fn assert_ok() {
    ok("x := 1\nassert x == 1\n");
    ok("assert true, \"m\"\n");
}

// ===== print sep=/end= =====

#[test]
fn print_sep_end_str_ok() {
    // The `sep`/`end` named args (kept on the Call by desugar) type-check when str.
    ok_desugared("print(\"a\", \"b\", sep=\"-\", end=\"!\")\n");
    ok_desugared("print(\"a\", end=\"\")\n");
    // str expressions (not just literals) are fine.
    ok_desugared("s := \"-\"\nprint(\"a\", \"b\", sep=s)\n");
}

#[test]
fn print_sep_non_str_rejected() {
    rejects_desugared("print(\"a\", sep=1)\n", "expected str, found int");
}

#[test]
fn print_end_non_str_rejected() {
    rejects_desugared("print(\"a\", end=1)\n", "expected str, found int");
}

// ===== test fn =====

#[test]
fn free_test_fn_with_params_rejected() {
    rejects(
        "test fn t(x: int) {\n    assert true\n}\n",
        "test function must take no parameters",
    );
}

#[test]
fn free_test_fn_with_return_rejected() {
    rejects(
        "test fn t() -> int {\n    return 1\n}\n",
        "test function must not return a value",
    );
}

#[test]
fn method_test_fn_with_extra_param_rejected() {
    rejects(
        "struct S {\n    test fn t(self, x: int) {\n        assert true\n    }\n}\n",
        "test method must take only self",
    );
}

#[test]
fn test_fn_valid_forms_ok() {
    ok("test fn t() {\n    assert true\n}\n");
    ok("struct S {\n    test fn t(self) {\n        assert true\n    }\n}\n");
}

#[test]
fn test_fn_body_is_still_checked() {
    // A type error inside a valid-shaped test fn is still reported.
    rejects(
        "test fn t() {\n    assert 1\n}\n",
        "assert condition must be bool",
    );
}

#[test]
fn suite_lifecycle_hook_wrong_shape_rejected() {
    // In a suite, a lifecycle-named method with the wrong signature is a hard error.
    rejects(
        "struct S {\n    test fn t(self) {\n        assert true\n    }\n    fn before_each(self, x: int) {\n        return\n    }\n}\n",
        "lifecycle hook 'before_each' must take only self",
    );
}

#[test]
fn suite_lifecycle_hook_valid_ok() {
    ok(
        "struct S {\n    test fn t(self) {\n        assert true\n    }\n    fn before_each(self) {\n        return\n    }\n}\n",
    );
}

#[test]
fn lifecycle_name_in_non_suite_struct_not_validated() {
    // A `before_each` method in a struct that is NOT a suite (no test fn) is an ordinary method —
    // no special signature rule applies.
    ok("struct S {\n    fn before_each(self, x: int) {\n        return\n    }\n}\n");
}

// ===== bytes type (b"..." literal + Index/Slice/Iterator protocols) =====

#[test]
fn bytes_literal_infers_bytes_and_protocols() {
    // literal infers `bytes`; b[i] -> int; b[a:b] -> bytes; for c in b -> int; len -> int
    ok(
        "fn main() {\n    b := b\"hi\"\n    x: int = b[0]\n    s: bytes = b[0..1]\n    for c in b {\n        print(c)\n    }\n    n: int = b.len()\n    print(x + n)\n}\nmain()\n",
    );
}

#[test]
fn bytes_annotation_and_equality_ok() {
    ok(
        "fn main() {\n    a: bytes = b\"\\x01\\x02\"\n    eq := a == b\"\\x01\\x02\"\n    print(eq)\n}\nmain()\n",
    );
}

#[test]
fn bytes_is_immutable_index_set_rejected() {
    // bytes is immutable — `b[i] = x` must be a type error (no IndexSet conformance).
    rejects(
        "fn main() {\n    b := b\"hi\"\n    b[0] = 1\n}\nmain()\n",
        "",
    );
}

#[test]
fn bytes_not_assignable_to_str() {
    rejects(
        "fn main() {\n    b := b\"hi\"\n    s: str = b\n}\nmain()\n",
        "",
    );
}

#[test]
fn bytes_key_in_map_ok() {
    // bytes is Hashable — valid map key.
    ok("fn main() {\n    m: Map[bytes, int] = {b\"a\": 1}\n    print(m[b\"a\"])\n}\nmain()\n");
}

// ===== bytearray type (mutable sibling of bytes — constructor-only, Index/IndexSet/Slice/Iterator) =====

#[test]
fn bytearray_constructor_and_ty() {
    // `bytearray.from_iter([..])` infers `bytearray`; ba[i] -> int; ba[i] = int ok; ba[a:b] -> bytearray;
    // for x in ba -> int; len ok.
    ok(
        "fn main() {\n    ba := bytearray.from_iter([1, 2, 3])\n    x: int = ba[0]\n    ba[0] = 5\n    s: bytearray = ba[0..1]\n    for c in ba {\n        print(c)\n    }\n    n: int = ba.len()\n    print(x + n)\n}\nmain()\n",
    );
}

#[test]
fn bytearray_constructor_overloads_infer_bytearray() {
    // All four constructor forms infer `bytearray`.
    ok(
        "fn main() {\n    a: bytearray = bytearray()\n    b: bytearray = bytearray.zeroed(4)\n    c: bytearray = bytearray.from_iter(b\"x\")\n    d: bytearray = bytearray.from_iter([1, 2])\n    print(a.len() + b.len() + c.len() + d.len())\n}\nmain()\n",
    );
}

#[test]
fn bytearray_conversion_bridge_typechecks() {
    // bytes.from_iter(ba) -> bytes; bytearray.from_iter(b) -> bytearray.
    ok(
        "fn main() {\n    ba := bytearray.from_iter([1, 2])\n    b: bytes = bytes.from_iter(ba)\n    ba2: bytearray = bytearray.from_iter(b)\n    print(b.len() + ba2.len())\n}\nmain()\n",
    );
}

#[test]
fn bytearray_index_set_typechecks() {
    // The NEW capability bytes lacks: `ba[i] = x` is a valid IndexSet assignment.
    ok(
        "fn main() {\n    ba := bytearray.from_iter([1, 2])\n    ba[0] = 200\n    print(ba[0])\n}\nmain()\n",
    );
}

#[test]
fn bytearray_constructor_rejects_str_arg() {
    rejects(
        "fn main() {\n    ba := bytearray.from_iter(\"s\")\n}\nmain()\n",
        "",
    );
}

#[test]
fn bytearray_not_hashable_map_key_rejected() {
    // bytearray is MUTABLE -> NOT Hashable -> not a valid map key (like list).
    rejects(
        "fn main() {\n    m: Map[bytearray, int] = {bytearray(): 1}\n}\nmain()\n",
        "",
    );
}

#[test]
fn bytearray_not_assignable_to_bytes() {
    rejects(
        "fn main() {\n    ba := bytearray.from_iter([1])\n    b: bytes = ba\n}\nmain()\n",
        "",
    );
}

// ===== conversions: str.encode()/bytes.decode()/bytearray.decode() (UTF-8) =====

#[test]
fn encode_decode_types() {
    // str.encode() -> bytes; bytes.decode() -> str!; bytearray.decode() -> str!.
    ok(
        "fn main() {\n    b: bytes = \"x\".encode()\n    s1: str = b\"x\".decode() ?? \"\"\n    s2: str = bytearray.from_iter([120]).decode() ?? \"\"\n    print(s1 + s2 + \"{b.len()}\")\n}\nmain()\n",
    );
}

#[test]
fn encode_only_on_str_decode_only_on_bytes() {
    // encode is str-only: bytes/bytearray have no encode.
    rejects("fn main() {\n    x := b\"x\".encode()\n}\nmain()\n", "");
    rejects(
        "fn main() {\n    x := bytearray.from_iter([1]).encode()\n}\nmain()\n",
        "",
    );
    // decode is bytes/bytearray-only: str has no decode.
    rejects("fn main() {\n    x := \"x\".decode()\n}\nmain()\n", "");
}

// ===== conversions: List()/Set()/Map() constructors over any for-iterable =====

#[test]
fn constructor_iter_types() {
    // List() over every for-iterable shape; element type flows through iterable_elem.
    ok("fn main() {\n    a: List[int] = List.from_iter([1, 2])\n    print(a.len())\n}\nmain()\n");
    ok(
        "fn main() {\n    s := {1, 2}\n    a: List[int] = List.from_iter(s)\n    print(a.len())\n}\nmain()\n",
    );
    ok("fn main() {\n    a: List[int] = List.from_iter(b\"hi\")\n    print(a.len())\n}\nmain()\n");
    ok("fn main() {\n    a: List[str] = List.from_iter(\"ab\")\n    print(a.len())\n}\nmain()\n");
    ok("fn main() {\n    a: List[int] = List.from_iter(0..3)\n    print(a.len())\n}\nmain()\n");
    ok(
        "fn main() {\n    a: List[int] = List.from_iter(bytearray.from_iter([1, 2]))\n    print(a.len())\n}\nmain()\n",
    );
    // Set() broadened from list-only to any for-iterable.
    ok("fn main() {\n    s: Set[str] = Set.from_iter(\"abc\")\n    print(s.len())\n}\nmain()\n");
    ok("fn main() {\n    s: Set[int] = Set.from_iter(0..3)\n    print(s.len())\n}\nmain()\n");
    ok("fn main() {\n    s: Set[int] = Set.from_iter([1, 1, 2])\n    print(s.len())\n}\nmain()\n");
    // Map() from a list of 2-tuples.
    ok(
        "fn main() {\n    m: Map[int, str] = Map.from_iter([(1, \"a\"), (2, \"b\")])\n    print(m.len())\n}\nmain()\n",
    );
}

#[test]
fn container_ctor_turbofish_binds_elem_type() {
    // `List[T]()` / `Map[K,V]()` / `Set[T]()` — turbofish on the container constructors yields a
    // typed empty container (no longer "takes no type arguments").
    ok(
        "a: List[int] = List[int]()\nb: Map[str, int] = Map[str, int]()\nc: Set[int] = Set[int]()\n",
    );
    // The turbofish actually BINDS the element type (not Unknown): a mismatched annotation rejects.
    rejects("a: List[str] = List[int]()\n", "List[int]");
    rejects("a: Set[str] = Set[int]()\n", "Set[int]");
    rejects("a: Map[str, str] = Map[str, int]()\n", "Map[str, int]");
}

#[test]
fn container_ctor_turbofish_checks_elements() {
    // `List[int].from_iter([1, 2])` checks supplied elements against the turbofish elem type.
    ok("x := List[int].from_iter([1, 2])\n");
    ok("x := Set[int].from_iter([1, 2])\n");
    ok("x := Map[str, int].from_iter([(\"a\", 1)])\n");
    rejects(
        "x := List[int].from_iter([\"a\"])\n",
        "list element: expected int, found str",
    );
    rejects(
        "x := Set[int].from_iter([\"a\"])\n",
        "list element: expected int, found str",
    );
    rejects(
        "x := Map[str, int].from_iter([(\"a\", \"b\")])\n",
        "list element: expected (str, int), found (str, str)",
    );
}

#[test]
fn container_ctor_turbofish_arity() {
    rejects(
        "x := List[int, str]()\n",
        "List[T]() takes exactly one type argument",
    );
    rejects(
        "x := Set[int, str]()\n",
        "Set[T]() takes exactly one type argument",
    );
    rejects(
        "x := Map[int]()\n",
        "Map[K, V]() takes exactly two type arguments",
    );
}

#[test]
fn list_map_zero_arg_now_legal() {
    // A still allows the literal `[]`/`{}`, but bare `List()`/`Map()` are now legal too (mirror
    // `Set()`), refined by the expected type / first use.
    ok("a: List[int] = List()\nb: Map[str, int] = Map()\n");
    // Refined by first use, like `Set()`.
    ok("e: List[int] = List()\ne.push(1)\nprint(e.len())\n");
}

// ===== B: un-inferable type-parameter deadlock diagnostic (generic ctor / fn with closure arg) =====

#[test]
fn uninferable_closure_param_ctor_emits_clear_error() {
    // Both inference sources are empty: the `[]` gives no element type AND the comparator params
    // are unannotated → a genuine two-way deadlock. The error must NAME the type parameter, not
    // leak the misleading "cannot compare T and T" from inside the lambda.
    let errs = check_src(
        "struct H[T] {\n    data: List[T]\n    less: fn(T, T) -> bool\n}\nx := H([], fn(a, b): a < b)\n",
    );
    assert!(
        errs.iter()
            .any(|e| e.message.contains("cannot infer type parameter")),
        "expected an inference-deadlock error, got: {errs:?}"
    );
    assert!(
        !errs.iter().any(|e| e.message.contains("cannot compare")),
        "the misleading 'cannot compare' must be suppressed, got: {errs:?}"
    );
}

#[test]
fn uninferable_closure_param_free_fn_emits_clear_error() {
    // Same deadlock through a free generic function with a closure parameter.
    let errs = check_src(
        "fn build[T](xs: List[T], less: fn(T, T) -> bool) -> int {\n    return 0\n}\nx := build([], fn(a, b): a < b)\n",
    );
    assert!(
        errs.iter()
            .any(|e| e.message.contains("cannot infer type parameter")),
        "expected an inference-deadlock error, got: {errs:?}"
    );
    assert!(
        !errs.iter().any(|e| e.message.contains("cannot compare")),
        "the misleading 'cannot compare' must be suppressed, got: {errs:?}"
    );
}

#[test]
fn inferable_closure_ctor_forms_still_ok() {
    // The guard must NOT over-fire: every form that pins `T` from SOME source stays clean.
    // Turbofish pins T.
    ok(
        "struct H[T] {\n    data: List[T]\n    less: fn(T, T) -> bool\n}\nx := H[int]([], fn(a, b): a < b)\n",
    );
    // Elements pin T.
    ok(
        "struct H[T] {\n    data: List[T]\n    less: fn(T, T) -> bool\n}\nx := H([1, 2, 3], fn(a, b): a < b)\n",
    );
    // Annotated closure params pin T backward.
    ok(
        "struct H[T] {\n    data: List[T]\n    less: fn(T, T) -> bool\n}\nx := H([], fn(a: int, b: int): a < b)\n",
    );
}

#[test]
fn uninferable_guard_does_not_overfire_on_harmless_closure_body() {
    // REGRESSION (confirmed bug #1): the un-inferable-closure-param guard must fire ONLY on a
    // genuine deadlock (a body that NEEDS `T` known, e.g. `a < b`), not whenever an unannotated
    // closure-param slot textually mentions an unbound `T`. A body that imposes NO constraint on
    // `T` (e.g. `print(x)` / a constant) stays inferable-free and must keep type-checking clean —
    // these compiled and ran on `main`; rejecting them breaks the don't-reject-valid-code contract.
    ok("fn each[T](xs: List[T], f: fn(T)) {\n    return\n}\neach([], fn(x): print(x))\n");
    ok(
        "fn mapper[T, U](xs: List[T], f: fn(T) -> U) -> List[U] {\n    return []\n}\nx := mapper([], fn(x): 42)\n",
    );
    // An UNRELATED body error (not about `T`) must surface as itself, not be masked by the
    // inference-deadlock message.
    let errs =
        check_src("fn each[T](xs: List[T], f: fn(T)) {\n    return\n}\neach([], fn(x): nope)\n");
    assert!(
        !errs
            .iter()
            .any(|e| e.message.contains("cannot infer type parameter")),
        "an unrelated body error must not be reported as an inference deadlock, got: {errs:?}"
    );
    assert!(
        errs.iter().any(|e| e.message.contains("nope")
            || e.message.to_lowercase().contains("undefined")
            || e.message.to_lowercase().contains("unknown")),
        "expected the real undefined-name error to surface, got: {errs:?}"
    );
}

#[test]
fn uninferable_closure_param_qualified_ctor_emits_clear_error() {
    // REGRESSION (confirmed bug #2): the module-qualified generic struct-ctor path (`c.Heap(...)`)
    // must get the SAME clear inference-deadlock message as the bare ctor / free-fn paths, not leak
    // the misleading "cannot compare T and T" from inside the lambda.
    let errs =
        check_entry("import std.collections as c\nx := c.Heap([], fn(a, b): a < b)\nprint(x)\n");
    assert!(
        errs.iter()
            .any(|e| e.message.contains("cannot infer type parameter")),
        "expected an inference-deadlock error from the qualified ctor, got: {errs:?}"
    );
    assert!(
        !errs.iter().any(|e| e.message.contains("cannot compare")),
        "the misleading 'cannot compare' must be suppressed on the qualified path, got: {errs:?}"
    );
}

#[test]
fn map_requires_two_tuple() {
    // element not a 2-tuple is a static error.
    rejects(
        "fn main() {\n    m := Map.from_iter([1, 2])\n}\nmain()\n",
        "",
    );
    // a map's element is its `(key, value)` pair, so `Map.from_iter(m)` checks (owner U9).
    ok("fn main() {\n    src := {1: \"a\"}\n    m := Map.from_iter(src)\n}\nmain()\n");
    // a list of keys is not a list of pairs -> static error.
    rejects(
        "fn main() {\n    src := {1: \"a\"}\n    m := Map.from_iter(src.keys())\n}\nmain()\n",
        "",
    );
    // a 3-tuple is not a 2-tuple.
    rejects(
        "fn main() {\n    m := Map.from_iter([(1, 2, 3)])\n}\nmain()\n",
        "",
    );
}

#[test]
fn set_map_hashable_key_gate_preserved() {
    // float is not Hashable -> set/map key must reject it.
    rejects(
        "fn main() {\n    s := Set.from_iter([3.0])\n}\nmain()\n",
        "Hashable",
    );
    rejects(
        "fn main() {\n    m := Map.from_iter([(3.0, \"a\")])\n}\nmain()\n",
        "Hashable",
    );
}

// ===== Iterable[T] protocol + `.iter()` cursor =====

#[test]
fn iter_method_on_collections_types_as_iterator() {
    // `.iter()` on each collection types as Iterator[elem] (the existing existential cursor type).
    ok("fn main() {\n    it := [1, 2, 3].iter()\n    print(it.next())\n}\nmain()\n");
    ok("fn main() {\n    it := {1, 2}.iter()\n    x: int? = it.next()\n    print(x)\n}\nmain()\n");
    ok(
        "fn main() {\n    it := {1: \"a\"}.iter()\n    k: (int, str)? = it.next()\n    print(k)\n}\nmain()\n",
    );
    ok(
        "fn main() {\n    it := {1: \"a\"}.keys().iter()\n    k: int? = it.next()\n    print(k)\n}\nmain()\n",
    );
    ok("fn main() {\n    it := \"ab\".iter()\n    c: str? = it.next()\n    print(c)\n}\nmain()\n");
    ok("fn main() {\n    it := b\"hi\".iter()\n    b: int? = it.next()\n    print(b)\n}\nmain()\n");
    ok(
        "fn main() {\n    it := bytearray.from_iter([1, 2]).iter()\n    b: int? = it.next()\n    print(b)\n}\nmain()\n",
    );
}

#[test]
fn iter_cursor_drives_existing_adapters() {
    // The headline win: a list cursor composes into a struct adapter bounded `[I: Iterator[T]]`.
    ok(
        "import Iterator from std.iter\nstruct Take[I: Iterator[T], T](Iterator[T]) {\n    inner: I\n    left: int\n    fn next(self) -> T? {\n        if self.left <= 0 {\n            return None\n        }\n        self.left = self.left - 1\n        return self.inner.next()\n    }\n}\nfn main() {\n    t := Take([10, 20, 30].iter(), 2)\n    for v in t {\n        print(v)\n    }\n}\nmain()\n",
    );
}

#[test]
fn iterable_bound_accepts_list_and_generator() {
    // `[S: Iterable[int]]` accepts a List[int] AND a generator (Iterator[int]).
    ok(
        "import Iterable, Iterator from std.iter\nfn count[S: Iterable[int]](s: S) -> int {\n    n := 0\n    for x in s.iter() {\n        n = n + 1\n    }\n    return n\n}\nfn gen() -> Iterator[int] {\n    yield 1\n    yield 2\n}\nfn main() {\n    print(count([1, 2, 3]))\n    print(count(gen()))\n}\nmain()\n",
    );
}

#[test]
fn iter_idempotent_on_generator_and_cursor() {
    // Every Iterator IS Iterable: iter() returns self, idempotently.
    ok(
        "import Iterator from std.iter\nfn gen() -> Iterator[int] {\n    yield 1\n}\nfn main() {\n    it := gen().iter()\n    print(it.next())\n}\nmain()\n",
    );
    ok("fn main() {\n    it := [1, 2, 3].iter().iter()\n    print(it.next())\n}\nmain()\n");
}

/// An `Iterator[T]` slot takes a type that lists `Iterator[T]`, and nothing else.
#[test]
fn an_iterator_slot_takes_only_a_type_that_lists_it() {
    let up = "import Iterable, Iterator from std.iter\nstruct Up(Iterator[int]) {\n    n: int\n    fn next(self) -> int? {\n        return None\n    }\n}\nstruct Bare {\n    n: int\n    fn next(self) -> int? {\n        return None\n    }\n}\nstruct Two(Iterable[str], Iterator[int]) {\n    n: int\n    fn next(self) -> int? {\n        return None\n    }\n    fn iter(self) -> Iterator[str] {\n        return [\"a\"].iter()\n    }\n}\nfn g[S: Iterator[int]](s: S) {}\n";
    ok(&format!(
        "{up}x: Iterator[int] = Up(0)\nprint(x == Up(0))\ng(Up(0))\n"
    ));
    for (value, slot) in [
        ("Up(0)", "Iterator[str]"),
        ("[1]", "Iterator[int]"),
        ("5", "Iterator[int]"),
        ("Bare(0)", "Iterator[int]"),
        ("Two(0)", "Iterator[int]"),
        ("Two(0)", "Iterator[str]"),
    ] {
        rejects(
            &format!("{up}x: {slot} = {value}\n"),
            &format!("to variable of type {slot}"),
        );
    }
    rejects(
        &format!("{up}g(Two(0))\n"),
        "'next' yields int, 'iter' yields str",
    );
    rejects(
        &format!("{up}x: Iterator[int] = Up(0)\nprint(x == Bare(0))\n"),
        "cannot compare",
    );
}

/// A slot of a child protocol asks the parents of the same instantiation: what fits `Named` fits
/// `Iterator[int]`, for the type's `next` and for the `iter` that `for` runs.
#[test]
fn a_child_protocol_slot_asks_the_parent_of_the_instantiation() {
    let program = |list: &str, hooks: &str, tail: &str| {
        format!(
            "import Iterable, Iterator from std.iter\nimport Comparable from std.cmp\nprotocol Named(Iterator[int]) {{\n    fn name(self) -> str\n}}\nstruct Tag {{}}\nstruct S[T]({list}) {{\n    v: T\n    fn name(self) -> str {{ return \"s\" }}\n    {hooks}\n}}\nfn g[N: Named](n: N) {{}}\n{tail}\n"
        )
    };
    let next = "fn next(self) -> int? { return None }";
    let text = format!("{next}\n    fn iter(self) -> Iterator[str] {{ return [\"a\"].iter() }}");
    let cond_iter = format!(
        "{next}\n    fn iter(self) -> Iterator[int] where T: Comparable {{ return [1].iter() }}"
    );
    let cond_next = "fn next(self) -> int? where T: Comparable { return None }";
    let list = "Named, Iterator[int]";
    for slot in ["x: Named = ", "x: Iterator[int] = ", "g"] {
        let use_of = |arg: &str| match slot {
            "g" => format!("g(S({arg}))"),
            _ => format!("{slot}S({arg})"),
        };
        // An `Iterator[T]` slot names the two types, with no reason.
        let miss = |why: &'static str| match slot {
            "x: Iterator[int] = " => "to variable of type Iterator[int]",
            _ => why,
        };
        rejects(
            &program(list, &text, &use_of("1")),
            miss("'next' yields int, 'iter' yields str"),
        );
        for hooks in [cond_iter.as_str(), cond_next] {
            rejects(
                &program(list, hooks, &use_of("Tag()")),
                miss("requires Tag: Comparable"),
            );
            ok(&program(list, hooks, &use_of("1")));
        }
        for iter in [
            "",
            "fn iter(self) -> Iterator[int] { return [1].iter() }",
            "fn iter(self, k: int) -> Iterator[str] { return [\"a\"].iter() }",
        ] {
            ok(&program(
                list,
                &format!("{next}\n    {iter}"),
                &use_of("Tag()"),
            ));
        }
    }
    ok(&program(
        "Named, Iterator[int], Iterable[str]",
        &text,
        "x: Iterable[str] = S(1)",
    ));
}

/// A bundle has no method of its own. A child protocol with only defaults has one, so a type lists
/// it, and a type that lists only the parent is not one (Rust E0277).
#[test]
fn a_child_protocol_with_only_defaults_is_no_bundle() {
    let decls = "protocol B {\n    fn b(self) -> int\n}\nprotocol C(B) {\n    fn c(self) -> int { return 100 }\n}\nprotocol Both(B)\nstruct S(B, C) {\n    fn b(self) -> int { return 1 }\n}\nstruct OnlyB(B) {\n    fn b(self) -> int { return 1 }\n}\nfn g[T: C](t: T) {}\n";
    ok(&format!("{decls}x: C = S()\ng(S())\ny: Both = OnlyB()\n"));
    for call in ["x: C = OnlyB()", "g(OnlyB())"] {
        rejects(&format!("{decls}{call}\n"), "OnlyB does not list C");
    }
    rejects(
        &format!("{decls}struct Z(B, Both) {{\n    fn b(self) -> int {{ return 1 }}\n}}\n"),
        "Both is a bundle; list its parts: (B)",
    );
}

/// An override names its parameters as the default does, as a requirement's method must. A method
/// that is no override for another reason keeps any names.
#[test]
fn an_override_with_other_parameter_names_is_rejected() {
    let program = |list: &str, sig: &str| {
        format!(
            "protocol P[E] {{\n    fn f(self, a: E, b: E) -> int {{ return 1 }}\n}}\nstruct S({list}) {{\n    fn f({sig}) -> int {{ return 2 }}\n}}\n"
        )
    };
    ok(&program("P[int]", "self, a: int, b: int"));
    rejects(
        &program("P[int]", "self, b: int, a: int"),
        "method 'f' parameter 1 is named 'b', but P declares 'a'",
    );
    ok(&program("P[int]", "self, x: str, y: str"));
    ok(&program("P[int], P[str]", "self, b: int, a: int"));
    ok(&program("P[str], P[int]", "self, b: int, a: int"));
}

#[test]
fn iterable_struct_with_only_iter() {
    // A user struct with iter(self) -> Iterator[E] (but no next) satisfies Iterable and is for-iterable.
    ok(
        "import Iterable, Iterator from std.iter\nstruct Wrap(Iterable[int]) {\n    xs: List[int]\n    fn iter(self) -> Iterator[int] {\n        return self.xs.iter()\n    }\n}\nfn main() {\n    w := Wrap([1, 2, 3])\n    for x in w {\n        print(x)\n    }\n}\nmain()\n",
    );
}

#[test]
fn iter_no_method_on_non_iterable() {
    rejects("fn main() {\n    x := 5.iter()\n}\nmain()\n", "iter");
}

#[test]
fn iterator_bound_forwards_into_iterable_bound() {
    // Every Iterator IS Iterable: an `[S: Iterator[T]]` value must satisfy an `[U: Iterable[T]]`
    // bound it is forwarded into (the cross-protocol relationship the spec promises).
    ok(
        "import Iterable, Iterator from std.iter\nfn use_iterable[U: Iterable[int]](xs: U) -> int {\n    n := 0\n    for x in xs.iter() {\n        n = n + 1\n    }\n    return n\n}\nfn pass_through[S: Iterator[int]](xs: S) -> int {\n    return use_iterable(xs)\n}\nfn main() {\n    print(pass_through([1, 2, 3].iter()))\n}\nmain()\n",
    );
}

/// `Iterable[T]` in TYPE position (an annotated param/local) is for-iterable — the operation the
/// protocol exists to promise. It resolves to `Ty::Protocol("Iterable", [T])` (only the reserved
/// `Iterator[T]` is intercepted into a `Ty::Struct`), so the iteration union needs a `Ty::Protocol`
/// arm; without it the checker accepted the annotation AND the `List[int]` -> `Iterable[int]` call
/// site, then refused the `for`.
#[test]
fn iterable_in_type_position_is_for_iterable() {
    // List
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int {\n    n := 0\n    for v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f([1, 2, 3])}\")\n}\nmain()\n",
    );
    // Set
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int {\n    n := 0\n    for v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f({1, 2, 3})}\")\n}\nmain()\n",
    );
    // A Map iterates its `(key, value)` pairs (owner U9), so a Map[str,int] is an
    // Iterable[(str, int)] and no longer an Iterable[str] (`m.keys()` is).
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[(str, int)]) -> int {\n    n := 0\n    for k, v in xs {\n        n += v + k.len()\n    }\n    return n\n}\nfn main() {\n    print(\"{f({\"a\": 1})}\")\n}\nmain()\n",
    );
    rejects(
        "import Iterable from std.iter\nfn f(xs: Iterable[str]) -> int {\n    return 0\n}\nfn main() {\n    print(\"{f({\"a\": 1})}\")\n}\nmain()\n",
        "does not satisfy Iterable",
    );
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[str]) -> int {\n    return 0\n}\nfn main() {\n    print(\"{f({\"a\": 1}.keys())}\")\n}\nmain()\n",
    );
    // str iterates to str
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[str]) -> int {\n    n := 0\n    for v in xs {\n        n += v.len()\n    }\n    return n\n}\nfn main() {\n    print(\"{f(\"abc\")}\")\n}\nmain()\n",
    );
    // a cursor
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int {\n    n := 0\n    for v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f([1, 2].iter())}\")\n}\nmain()\n",
    );
    // a generator result
    ok(
        "import Iterable, Iterator from std.iter\nfn gen() -> Iterator[int] {\n    yield 1\n    yield 2\n}\nfn f(xs: Iterable[int]) -> int {\n    n := 0\n    for v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f(gen())}\")\n}\nmain()\n",
    );
    // a comprehension over an `Iterable[T]` param, and `List.from_iter(xs)` — the other `iterable_elem` consumers.
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int {\n    ys := [v * 2 for v in xs]\n    return ys[0]\n}\nfn main() {\n    print(\"{f([1, 2])}\")\n}\nmain()\n",
    );
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int {\n    return List.from_iter(xs)[0]\n}\nfn main() {\n    print(\"{f([1, 2])}\")\n}\nmain()\n",
    );
    // The pre-fix workaround (`xs.iter()` first) must keep working identically — it now takes the
    // `iterable_elem` fast path instead of the Protocol method arm; both yield `Iterator[int]`.
    ok(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int? {\n    return xs.iter().next()\n}\nfn main() {\n    print(f([1, 2]))\n}\nmain()\n",
    );
}

/// The shapes that must STAY rejected around the new arm.
#[test]
fn iterable_type_position_rejects_bad_shapes() {
    // (a) a BARE `Iterable` is an existential with unbound params — not iterable (the arity guard).
    rejects(
        "import Iterable from std.iter\nfn f(xs: Iterable) -> int {\n    n := 0\n    for v in xs {\n        n += 1\n    }\n    return n\n}\nfn main() {\n    print(\"{f([1, 2])}\")\n}\nmain()\n",
        "cannot iterate over Iterable",
    );
    // (b) the two-variable `for i, v in` form: an existential carries no key/index, so the element
    // (`int`) is not a tuple — see `two_var_for_over_iterable_annotation_names_the_type`.
    rejects(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int {\n    n := 0\n    for i, v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f([1, 2])}\")\n}\nmain()\n",
        "tuple pattern cannot match a value of type int",
    );
    // (c) W6-3b: `Iterable` is NOT `Iterator` — an `Iterable[T]` value still cannot call `.next()`.
    rejects(
        "import Iterable from std.iter\nfn f(xs: Iterable[int]) -> int? {\n    return xs.next()\n}\nfn main() {\n    print(f([1, 2]))\n}\nmain()\n",
        "next",
    );
    // (d) and it still cannot satisfy an `[S: Iterator[T]]` bound.
    rejects(
        "import Iterable, Iterator from std.iter\nfn g[S: Iterator[int]](xs: S) -> int? {\n    return xs.next()\n}\nfn f(xs: Iterable[int]) -> int? {\n    return g(xs)\n}\nfn main() {\n    print(f([1, 2]))\n}\nmain()\n",
        "Iterator",
    );
}

/// CONTAINER INVARIANCE MUST NOT WIDEN. Read-only covariance is deliberately NOT part of making
/// `Iterable[T]` iterable — `List[int]` -> `Iterable[Any]` stays rejected. (The `List[Any]` /
/// `Map[str, Any]` / `Box[Speaker]` fences live in the mutable-container invariance block below.)
#[test]
fn container_invariance_stays_rejected_for_iterable() {
    // List[int] -> Iterable[Any]
    entry_rejects(
        "import Iterable from std.iter\nfn f(xs: Iterable[Any]) -> int {\n    return 0\n}\nfn main() {\n    ys: List[int] = [1, 2]\n    print(f(ys))\n}\nmain()\n",
        "expected Iterable[Any], found List[int]",
    );
    // List[Sq] -> List[Shape] (a struct that DOES satisfy the protocol)
    entry_rejects(
        "protocol Shape {\n    fn area(self) -> int\n}\nstruct Sq(Shape) {\n    s: int\n    fn area(self) -> int {\n        return self.s * self.s\n    }\n}\nfn f(xs: List[Shape]) -> int {\n    return 0\n}\nfn main() {\n    ys: List[Sq] = [Sq(2)]\n    print(f(ys))\n}\nmain()\n",
        "expected List[Shape], found List[Sq]",
    );
    // Iterable[int] -> Iterable[Any] (the NEW neighbour: protocol args stay invariant)
    entry_rejects(
        "import Iterable from std.iter\nfn wide(xs: Iterable[Any]) -> int {\n    return 0\n}\nfn f(xs: Iterable[int]) -> int {\n    return wide(xs)\n}\nfn main() {\n    print(f([1, 2]))\n}\nmain()\n",
        "expected Iterable[Any], found Iterable[int]",
    );
    // Iterable[int] -> Iterable[str] (plain mismatch)
    entry_rejects(
        "import Iterable from std.iter\nfn other(xs: Iterable[str]) -> int {\n    return 0\n}\nfn f(xs: Iterable[int]) -> int {\n    return other(xs)\n}\nfn main() {\n    print(f([1, 2]))\n}\nmain()\n",
        "expected Iterable[str], found Iterable[int]",
    );
}

/// VALUE-LEVEL widening still works: struct -> protocol, and protocol -> wider protocol.
#[test]
fn value_level_widening_still_ok() {
    entry_ok(
        "protocol Shape {\n    fn area(self) -> int\n}\nstruct Sq(Shape) {\n    s: int\n    fn area(self) -> int {\n        return self.s * self.s\n    }\n}\nfn f(x: Shape) -> int {\n    return x.area()\n}\nfn main() {\n    print(f(Sq(3)))\n}\nmain()\n",
    );
    entry_ok(
        "protocol Shape {\n    fn area(self) -> int\n}\nstruct Sq(Shape) {\n    s: int\n    fn area(self) -> int {\n        return self.s * self.s\n    }\n}\nfn wide(x: Any) -> int {\n    return 0\n}\nfn f(x: Shape) -> int {\n    return wide(x)\n}\nfn main() {\n    print(f(Sq(3)))\n}\nmain()\n",
    );
}

/// An `Iterable[T]`-ANNOTATED param forwards into an `[S: Iterable[T], T]` bound, and the bound
/// recovers `T` from it (`protocol_args` reads it from the value's own arguments).
#[test]
fn iterable_annotated_param_forwards_into_iterable_bound() {
    ok(
        "import Iterable from std.iter\nfn g[S: Iterable[T], T](xs: S) -> int {\n    n := 0\n    for v in xs {\n        n += 1\n    }\n    return n\n}\nfn f(xs: Iterable[int]) -> int {\n    return g(xs)\n}\nfn main() {\n    print(\"{f([1, 2, 3])}\")\n}\nmain()\n",
    );
    // the recovered `T` is usable as `int`…
    ok(
        "import Iterable from std.iter\nfn g[S: Iterable[T], T](xs: S, d: T) -> int {\n    return 1\n}\nfn f(xs: Iterable[int]) -> int {\n    return g(xs, 1)\n}\nfn main() {\n    print(\"{f([1, 2, 3])}\")\n}\nmain()\n",
    );
    // …and a wrong-element neighbour still rejects.
    rejects(
        "import Iterable from std.iter\nfn g[S: Iterable[T], T](xs: S, d: T) -> int {\n    return 1\n}\nfn f(xs: Iterable[int]) -> int {\n    return g(xs, \"a\")\n}\nfn main() {\n    print(\"{f([1, 2, 3])}\")\n}\nmain()\n",
        "does not match the declared element type",
    );
}

/// The DOCUMENTED bound forms (syntax.md:894, spec.md:205) are unchanged.
#[test]
fn documented_iterable_bound_forms_unchanged() {
    ok(
        "import Iterable from std.iter\nfn first_or[S: Iterable[T], T](xs: S, default: T) -> T {\n    for v in xs {\n        return v\n    }\n    return default\n}\nfn main() {\n    print(\"{first_or([1, 2], 0)}\")\n}\nmain()\n",
    );
    ok(
        "import Iterable from std.iter\nfn f[C: Iterable[int]](xs: C) -> int {\n    n := 0\n    for v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f([1, 2])}\")\n}\nmain()\n",
    );
}

/// A struct with ONLY `iter` (no `next`):
/// - under an `[S: Iterable[T], T]` BOUND, `T` is recovered from the `iter` hook (TICKET-250, D6:
///   generic recovery reads `iterable_elem`, the reader `for` uses);
/// - passed to a param ANNOTATED `Iterable[int]` it works, because the annotation is the source
///   of truth for `T` and the runtime drives it through its `iter` hook too (`Op::IterInit`).
#[test]
fn iter_only_struct_bound_recovers_its_element() {
    // BOUND position: `T` is recovered from the `iter` hook.
    ok(
        "import Iterable, Iterator from std.iter\nstruct Wrap(Iterable[int]) {\n    xs: List[int]\n    fn iter(self) -> Iterator[int] {\n        return self.xs.iter()\n    }\n}\nfn to_list[S: Iterable[T], T](xs: S) -> List[T] {\n    out: List[T] = []\n    for x in xs {\n        out.push(x)\n    }\n    return out\n}\nfn main() {\n    print(to_list(Wrap([1, 2])))\n}\nmain()\n",
    );
    // …and the concrete-arg workaround the docs prescribe still works.
    ok(
        "import Iterable, Iterator from std.iter\nstruct Wrap(Iterable[int]) {\n    xs: List[int]\n    fn iter(self) -> Iterator[int] {\n        return self.xs.iter()\n    }\n}\nfn count[S: Iterable[int]](xs: S) -> int {\n    n := 0\n    for x in xs {\n        n += x\n    }\n    return n\n}\nfn main() {\n    print(\"{count(Wrap([1, 2]))}\")\n}\nmain()\n",
    );
    // ANNOTATION position: works (the edge decision).
    ok(
        "import Iterable, Iterator from std.iter\nstruct Wrap(Iterable[int]) {\n    xs: List[int]\n    fn iter(self) -> Iterator[int] {\n        return self.xs.iter()\n    }\n}\nfn f(xs: Iterable[int]) -> int {\n    n := 0\n    for v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f(Wrap([1, 2]))}\")\n}\nmain()\n",
    );
}

/// TICKET-250 — a `next` that does not satisfy `Iterator`'s requirement is an ordinary method. It
/// does not make the type non-iterable: a conforming `iter` beside it is the hook, for every
/// consumer (`for`, `List()`, the bound, an `Iterable[T]` slot).
#[test]
fn a_nonconforming_next_is_an_ordinary_method() {
    // (a) extra param on `next` + a conforming `iter`: `next` is an ordinary method, `iter` is the hook.
    let odd = "import Iterator from std.iter\nstruct Odd(Iterable[int]) {\n    xs: List[int]\n    n: int\n    fn next(self, k: int) -> int? {\n        self.n += 1\n        if self.n > 3 {\n            return None\n        }\n        return ?self.n\n    }\n    fn iter(self) -> Iterator[int] {\n        return self.xs.iter()\n    }\n}\n";
    ok(&format!(
        "import Iterable from std.iter\n{odd}fn viaList(xs: Iterable[int]) -> List[int] {{\n    return List.from_iter(xs)\n}}\nfn main() {{\n    print(\"{{viaList(Odd([9, 9], 0))}}\")\n}}\nmain()\n"
    ));
    ok(&format!(
        "import Iterable from std.iter\n{odd}fn main() {{\n    for v in Odd([9, 9], 0) {{\n        print(\"{{v}}\")\n    }}\n}}\nmain()\n"
    ));
    ok(&format!(
        "import Iterable from std.iter\n{odd}fn count[S: Iterable[int]](xs: S) -> int {{\n    return 0\n}}\nfn main() {{\n    print(\"{{count(Odd([9, 9], 0))}}\")\n}}\nmain()\n"
    ));
    // (b) a non-`Option` return on `next` is the same class.
    ok(
        "import Iterable, Iterator from std.iter\nstruct Bad(Iterable[int]) {\n    xs: List[int]\n    fn next(self) -> int {\n        return 1\n    }\n    fn iter(self) -> Iterator[int] {\n        return self.xs.iter()\n    }\n}\nfn f(xs: Iterable[int]) -> List[int] {\n    return List.from_iter(xs)\n}\nfn main() {\n    print(\"{f(Bad([1, 2]))}\")\n}\nmain()\n",
    );
    // (c) a conforming `next` alongside `iter`: `iter` is the hook `for` drives.
    ok(
        "import Iterable, Iterator from std.iter\nstruct Both(Iterable[int], Iterator[int]) {\n    n: int\n    xs: List[int]\n    fn next(self) -> int? {\n        if self.n <= 0 {\n            return None\n        }\n        self.n -= 1\n        return ?self.n\n    }\n    fn iter(self) -> Iterator[int] {\n        return self.xs.iter()\n    }\n}\nfn f(xs: Iterable[int]) -> int {\n    n := 0\n    for v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{f(Both(3, [9]))}\")\n}\nmain()\n",
    );
}

/// A two-name `for` over a non-struct iterand must not be told it has a struct. The trailing
/// `iterable_elem` arm is reached by protocol existentials too, so the legacy struct wording is kept
/// only for actual structs.
#[test]
fn two_var_for_over_iterable_annotation_names_the_type() {
    // A TUPLE element destructures (TICKET-113), so this is accepted now; a non-tuple element names its own type in the one tuple message.
    ok(
        "import Iterable from std.iter\nfn pairs(xs: Iterable[(str, int)]) -> int {\n    n := 0\n    for k, v in xs {\n        n += v\n    }\n    return n\n}\nfn main() {\n    print(\"{pairs([(\"a\", 1)])}\")\n}\nmain()\n",
    );
    rejects(
        "import Iterable from std.iter\nfn kv(xs: Iterable[str]) -> int {\n    n := 0\n    for i, v in xs {\n        n += 1\n    }\n    return n\n}\nfn main() {\n    print(\"{kv([\"a\"])}\")\n}\nmain()\n",
        "tuple pattern cannot match a value of type str",
    );
    // the same for an `[S: Iterable[T]]` BOUND — the other spelling of the same existential.
    rejects(
        "import Iterable from std.iter\nfn g[S: Iterable[int]](xs: S) -> int {\n    for i, v in xs {\n        return v\n    }\n    return 0\n}\nfn main() {\n    print(\"{g([1, 2])}\")\n}\nmain()\n",
        "tuple pattern cannot match a value of type int",
    );
    // a struct iterator is one more iterable: its element (`int`) is not a tuple.
    rejects(
        "import Iterator from std.iter\nstruct Counter(Iterator[int]) {\n    n: int\n    fn next(self) -> int? {\n        return None\n    }\n}\nfn main() {\n    for k, v in Counter(0) {\n        print(\"{k}\")\n    }\n}\nmain()\n",
        "tuple pattern cannot match a value of type int",
    );
}

/// TICKET-113: a struct-iterator `next()` yielding a TUPLE should destructure with `for a, b in`,
/// the same as a `list[(A, B)]` does. Today the struct-iterator arm in `for_bindings` rejects any
/// `vars.len() != 1` before ever looking at the element type, so this is wrongly rejected.
#[test]
fn for_multi_name_over_struct_next_tuple_destructures() {
    ok(
        "import Iterator from std.iter\nstruct Pairs(Iterator[(int, str)]) {\n    n: int\n    fn next(self) -> (int, str)? {\n        if self.n <= 0 {\n            return None\n        }\n        self.n -= 1\n        return ?(self.n, \"x\")\n    }\n}\nfn main() {\n    for a, b in Pairs(2) {\n        print(\"{a}:{b}\")\n    }\n}\nmain()\n",
    );
}

/// TICKET-113: N names over ANY iterable whose element is statically a tuple of arity N bind each
/// name to its slot type — not only a `List[(A, B)]`. One `ok` per source; the slot types are
/// pinned by the last case of `for_multi_name_rejects_non_tuple_and_wrong_arity`.
#[test]
fn for_multi_name_over_every_tuple_source_checks() {
    let pairs = "import Iterator from std.iter\nfn pairs() -> Iterator[(int, str)] {\n    yield (1, \"x\")\n    yield (2, \"y\")\n}\n";
    // (a) a generator
    ok(&format!(
        "{pairs}fn main() {{\n    for a, b in pairs() {{\n        print(a + 1, b.len())\n    }}\n}}\nmain()\n"
    ));
    // (b) an `.iter()` cursor
    ok(
        "fn main() {\n    for a, b in [(1, \"x\")].iter() {\n        print(a + 1, b.len())\n    }\n}\nmain()\n",
    );
    // (c) an `Iterable[(str, int)]` annotation
    ok(
        "import Iterable from std.iter\nfn total(xs: Iterable[(str, int)]) -> int {\n    n := 0\n    for k, v in xs {\n        n += v + k.len()\n    }\n    return n\n}\nfn main() {\n    print(total([(\"a\", 1)]))\n}\nmain()\n",
    );
    // (d) an `[S: Iterable[(str, int)]]` bound
    ok(
        "import Iterable from std.iter\nfn total[S: Iterable[(str, int)]](xs: S) -> int {\n    n := 0\n    for k, v in xs {\n        n += v + k.len()\n    }\n    return n\n}\nfn main() {\n    print(total([(\"a\", 1)]))\n}\nmain()\n",
    );
    // (e) arity 3 from a generator
    ok(
        "import Iterator from std.iter\nfn trip() -> Iterator[(int, str, float)] {\n    yield (1, \"x\", 2.5)\n}\nfn main() {\n    for a, b, c in trip() {\n        print(a + 1, b.len(), c * 2.0)\n    }\n}\nmain()\n",
    );
    // (f) a pure-`Iterable` struct (`iter`, no `next`)
    ok(
        "import Iterable, Iterator from std.iter\nstruct Wrap(Iterable[(int, str)]) {\n    xs: List[(int, str)]\n    fn iter(self) -> Iterator[(int, str)] {\n        return self.xs.iter()\n    }\n}\nfn main() {\n    for a, b in Wrap([(1, \"x\")]) {\n        print(a + 1, b.len())\n    }\n}\nmain()\n",
    );
    // (g) a `Channel[(int, str)]`
    ok(
        "fn main() {\n    ch := Channel[(int, str)](1)\n    ch.send((1, \"x\"))\n    ch.close()\n    for a, b in ch {\n        print(a + 1, b.len())\n    }\n}\nmain()\n",
    );
    // (h) a comprehension clause over a generator (`for_bindings` serves both)
    ok(&format!(
        "{pairs}fn main() {{\n    print([a + b.len() for a, b in pairs()])\n}}\nmain()\n"
    ));
}

/// TICKET-113: the N-name widening admits a TUPLE element only. A non-tuple element keeps each
/// source's existing message, a tuple of the wrong arity names both counts from every source, and a
/// range stays refused. The last case pins that the names carry the slot types, not `Unknown`.
#[test]
fn for_multi_name_rejects_non_tuple_and_wrong_arity() {
    rejects(
        "import Iterator from std.iter\nfn gen() -> Iterator[int] {\n    yield 1\n}\nfn main() {\n    for a, b in gen() {\n        print(a)\n    }\n}\nmain()\n",
        "tuple pattern cannot match a value of type int",
    );
    rejects(
        "fn main() {\n    for a, b in [1, 2].iter() {\n        print(a)\n    }\n}\nmain()\n",
        "tuple pattern cannot match a value of type int",
    );
    rejects(
        "fn main() {\n    ch := Channel[int](1)\n    ch.close()\n    for a, b in ch {\n        print(a)\n    }\n}\nmain()\n",
        "tuple pattern cannot match a value of type int",
    );
    rejects(
        "fn main() {\n    for a, b in 0..3 {\n        print(a)\n    }\n}\nmain()\n",
        "tuple pattern cannot match a value of type int",
    );
    rejects(
        "import Iterator from std.iter\nfn trip() -> Iterator[(int, str, float)] {\n    yield (1, \"x\", 2.5)\n}\nfn main() {\n    for a, b in trip() {\n        print(a)\n    }\n}\nmain()\n",
        "tuple pattern has 2 element(s), but the value has 3",
    );
    rejects(
        "import Iterator from std.iter\nstruct Pairs(Iterator[(int, str)]) {\n    n: int\n    fn next(self) -> (int, str)? {\n        return None\n    }\n}\nfn main() {\n    for a, b, c in Pairs(0) {\n        print(a)\n    }\n}\nmain()\n",
        "tuple pattern has 3 element(s), but the value has 2",
    );
    rejects(
        "import Iterable from std.iter\nfn f(xs: Iterable[(str, int)]) -> int {\n    for a, b, c in xs {\n        return 0\n    }\n    return 1\n}\nfn main() {\n    print(f([(\"a\", 1)]))\n}\nmain()\n",
        "tuple pattern has 3 element(s), but the value has 2",
    );
    rejects(
        "fn main() {\n    ch := Channel[(int, str)](1)\n    ch.close()\n    for a, b, c in ch {\n        print(a)\n    }\n}\nmain()\n",
        "tuple pattern has 3 element(s), but the value has 2",
    );
    rejects(
        "import Iterator from std.iter\nfn pairs() -> Iterator[(int, str)] {\n    yield (1, \"x\")\n}\nfn main() {\n    for a, b in pairs() {\n        s: str = a\n        print(s)\n    }\n}\nmain()\n",
        "cannot assign int to variable of type str",
    );
}

// ===== non-void fn must return a value on every path (Option B) =====

#[test]
fn non_void_fn_must_return() {
    // (a) inline-body declared non-void fn whose only statement is a NON-expr (assignment) ->
    // does not implicitly return -> must reject (it falls off the end).
    rejects(
        "fn a() -> int {\n    x := 1\n}\nfn main() {\n    print(a())\n}\nmain()\n",
        "fall off the end",
    );
    // (b) multiline declared non-void fn whose only statement is a `print` -> must reject.
    rejects(
        "fn a() -> int {\n    print(\"hi\")\n}\nfn main() {\n    a()\n}\nmain()\n",
        "fall off the end",
    );
    // NEGATIVE: no return annotation infers void (nil) -> must NOT be rejected.
    ok("fn a(): 10\nfn main() {\n    a()\n}\nmain()\n");
    // NEGATIVE: explicit value `return` on the only path -> ok.
    ok("fn a() -> int {\n    return 10\n}\nfn main() {\n    print(a())\n}\nmain()\n");
}

#[test]
fn non_void_fn_termination_no_false_positive() {
    // if/else where BOTH arms return a value -> terminates.
    ok(
        "fn a(x: int) -> int {\n    if x > 0 {\n        return 1\n    } else {\n        return 2\n    }\n}\nfn main() {\n    print(a(1))\n}\nmain()\n",
    );
    // exhaustive statement-match where every arm returns -> terminates.
    ok(
        "fn a(x: int) -> int {\n    match x {\n        0 { return 1 }\n        _ { return 2 }\n    }\n}\nfn main() {\n    print(a(0))\n}\nmain()\n",
    );
    // fn ending in `while true` with no break never falls off the end -> terminates.
    ok(
        "fn a() -> int {\n    while true {\n        return 1\n    }\n}\nfn main() {\n    print(a())\n}\nmain()\n",
    );
}

#[test]
fn non_void_fn_ending_in_os_exit_leaves() {
    // TICKET-266 (Rust `std::process::exit`): `os.exit` is declared `-> never`.
    entry_ok(
        "import std.os\nfn a() -> int {\n    os.exit(1)\n}\nfn main() {\n    print(a())\n}\nmain()\n",
    );
}

#[test]
fn a_fall_off_after_a_call_hints_never() {
    // TICKET-266: a fn that only panics returns to the checker until its declaration says `-> never`.
    // The hint appears only when the last statement is a call.
    let die = "fn die(m: str) {\n    panic(m)\n}\n";
    rejects(
        &format!(
            "{die}fn f(x: int) -> int {{\n    if x > 0 {{\n        return x\n    }}\n    die(\"no\")\n}}\nprint(f(1))\n"
        ),
        "if the call above never returns, declare its fn `-> never`",
    );
    let errs = check_src(&format!(
        "{die}fn f(x: int) -> int {{\n    if x > 0 {{\n        return x\n    }}\n    if x < 0 {{\n        print(x)\n    }}\n}}\nprint(f(1))\n"
    ));
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("fall off the end"), "{errs:?}");
    assert!(!errs[0].message.contains("declare its fn"), "{errs:?}");
    ok(
        "fn die(m: str) -> never {\n    panic(m)\n}\nfn f(x: int) -> int {\n    if x > 0 {\n        return x\n    }\n    die(\"no\")\n}\nprint(f(1))\n",
    );
}

#[test]
fn non_void_fn_while_true_with_break_still_rejected() {
    // a `while true` that CAN break does fall through -> must reject (soundness guard).
    rejects(
        "fn a() -> int {\n    while true {\n        break\n    }\n}\nfn main() {\n    print(a())\n}\nmain()\n",
        "fall off the end",
    );
}

// ===== inline-expr fn body implicitly returns its expression (Option A, inline-only) =====

#[test]
fn inline_expr_body_returns_value() {
    // `fn a(): 10` — inline bare-expr body implicitly returns; inferred `-> int`. Binding the
    // result to a typed `int` slot proves the inferred return is int (would be nil before).
    ok("fn a(): 10\nfn main() {\n    x: int = a()\n    print(x)\n}\nmain()\n");
    // an inline-expr body used in a value position (the whole point of Option A inline).
    ok("fn dbl(x: int): x * 2\nfn main() {\n    print([1, 2, 3].map(dbl))\n}\nmain()\n");
}

#[test]
fn inline_annotated_ret_ok() {
    // `fn a() -> int: 10` is now VALID — the inline expr is the implicit return; Option B must NOT
    // fire on it (the expr terminates the body).
    ok("fn a() -> int: 10\nfn main() {\n    print(a())\n}\nmain()\n");
}

#[test]
fn multiline_nonvoid_still_required() {
    // A 1-statement MULTILINE body does NOT implicitly return — Option B still requires an explicit
    // `return` for a declared non-void fn.
    rejects(
        "fn a() -> int {\n    10\n}\nfn main() {\n    print(a())\n}\nmain()\n",
        "fall off the end",
    );
}

#[test]
fn inline_non_expr_body_stays_nil() {
    // An inline NON-expression statement (assignment) does NOT implicitly return; it stays void.
    // Binding the void result warns.
    warns(
        "fn a() {\n    x := 5\n}\nfn main() {\n    y := a()\n}\nmain()\n",
        "'a' always returns ()",
    );
}

// ===== a void call used as a value warns, and its `()` fits no other type =====

#[test]
fn unit_in_value_position_warns() {
    // assignment RHS
    warns(
        "fn main() {\n    x := print(\"hi\")\n}\nmain()\n",
        "'print' always returns ()",
    );
    // function/call argument
    warns(
        "fn main() {\n    print(print(\"hi\"))\n}\nmain()\n",
        "'print' always returns ()",
    );
    // collection-literal element
    warns(
        "fn main() {\n    xs := [print(\"hi\")]\n}\nmain()\n",
        "'print' always returns ()",
    );
    // binary operand: no operator takes a `()`
    rejects(
        "fn main() {\n    x := 1 + print(\"hi\")\n}\nmain()\n",
        "cannot apply + to int and ()",
    );
}

#[test]
fn bare_void_call_statement_ok() {
    // A void call AS A STATEMENT is legal — statement position, not value position.
    ok("fn main() {\n    print(\"hi\")\n}\nmain()\n");
}

#[test]
fn void_fn_then_used_as_value() {
    // `fn a(): print("x")` infers `()` (a void fn) — the declaration itself is fine.
    ok("fn a(): print(\"x\")\nfn main() {\n    a()\n}\nmain()\n");
    // but binding its void result warns.
    warns(
        "fn a(): print(\"x\")\nfn main() {\n    y := a()\n}\nmain()\n",
        "'a' always returns ()",
    );
}

#[test]
fn user_fn_arg_nil_rejected() {
    // a void result passed as a USER function's argument (not a builtin).
    rejects(
        "fn takes(n: int) {\n    print(\"{n}\")\n}\nfn main() {\n    takes(print(\"hi\"))\n}\nmain()\n",
        "expected int, found ()",
    );
}

#[test]
fn inline_expr_error_reported_once() {
    // An error inside an inline-expr body with a declared return type must be reported EXACTLY
    // ONCE, not twice. Before the fix the body-statement walk inferred the expr (reporting the
    // error) and the return-assignability check re-inferred it (reporting it again).
    let errs = check_src("fn a() -> int: nope(5)\nfn main() {\n    print(a())\n}\nmain()\n");
    let n = errs
        .iter()
        .filter(|e| e.message.contains("unknown name 'nope'"))
        .count();
    assert_eq!(
        n, 1,
        "expected exactly one 'unknown name' error, got: {errs:?}"
    );
    // A type mismatch inside the inline expr is likewise reported once.
    let errs = check_src("fn a() -> int: \"x\" + 1\nfn main() {\n    print(a())\n}\nmain()\n");
    assert_eq!(
        errs.len(),
        1,
        "expected exactly one type error for the inline expr, got: {errs:?}"
    );
}

#[test]
fn inline_nonnil_expr_against_nil_ret_rejected() {
    // A non-`()` inline expr against an explicit `-> ()` is a soundness hole if accepted: the
    // engine emits Return(10) for a void-typed fn. Reject it with the same diagnostic the
    // multiline path uses.
    rejects(
        "fn a() -> (): 10\nfn main() {\n    a()\n}\nmain()\n",
        "expected return type (), found int",
    );
    // A void fn whose inline expr is itself `()` stays legal, with the type written or not.
    ok("fn a() -> (): print(\"x\")\nfn main() {\n    a()\n}\nmain()\n");
    ok("fn a(): print(\"x\")\nfn main() {\n    a()\n}\nmain()\n");
}

// ===== user-callable panic(msg) builtin (raises a recoverable RuntimeError; bottom-typed) =====

#[test]
fn panic_typechecks_in_tail_position_no_missing_return() {
    // A fn body ending in `panic(...)` diverges — no explicit `return` required.
    ok("fn f() -> int {\n    panic(\"x\")\n}\nfn main() {\n    print(\"ok\")\n}\nmain()\n");
    // A branch ending in `panic(...)` satisfies the all-paths-return rule.
    ok(
        "fn f(b: bool) -> int {\n    if b {\n        return 1\n    }\n    panic(\"x\")\n}\nfn main() {\n    print(\"ok\")\n}\nmain()\n",
    );
}

#[test]
fn panic_typechecks_in_value_position_as_bottom() {
    // `if cond: a else: panic(...)` types as `a`'s type (bottom absorbs into the concrete branch).
    ok("fn main() {\n    x := if true: 1 else: panic(\"no\")\n    print(x + 1)\n}\nmain()\n");
    // Bare-statement and value-binding forms both type-check.
    ok("fn main() {\n    panic(\"boom\")\n}\nmain()\n");
}

#[test]
fn int_comparison_chain_typechecks() {
    // TICKET-077: `0 <= i < n` is a chained comparison, Python-style.
    ok("fn main() {\n    i := 2\n    n := 5\n    print(0 <= i < n)\n}\nmain()\n");
}

#[test]
fn a_mixed_type_link_in_a_chain_is_rejected() {
    // TICKET-077: chaining makes `1 < 2 == true` a chain over `(1<2)` and `true`, an int/bool link.
    rejects(
        "fn main() {\n    print(1 < 2 == true)\n}\nmain()\n",
        "cannot compare int and bool for equality",
    );
}

#[test]
fn an_else_block_ending_in_os_exit_leaves() {
    // TICKET-266: `os.exit` is declared `-> never`, so an `else` block that ends in it leaves.
    let head = "import std.os\nfn f() -> int!str {\n    return !\"bad\"\n}\n";
    entry_ok(&format!(
        "{head}v := f() else e {{\n    print(e)\n    os.exit(5)\n}}\nprint(v)\n"
    ));
}

#[test]
fn os_exit_in_value_position_is_bottom() {
    // TICKET-266: a `match` arm that calls `os.exit` takes the type of the other arms, qualified or
    // imported, as one that calls `panic` does (above).
    for call in ["os.exit(2)", "exit(2)"] {
        let import = if call == "exit(2)" {
            "import exit from std.os"
        } else {
            "import std.os"
        };
        entry_ok(&format!(
            "{import}\nfn main() {{\n    r: int!str = !\"boom\"\n    x := match r {{\n        ?v: v\n        !e: {call}\n    }}\n    x_int: int = x\n    print(x_int)\n}}\nmain()\n"
        ));
    }
}

/// TICKET-266 — a call leaves its block when the callee's declared return type is `never`, and it
/// fits every expected type. One grid: callee form x context; no cell names a builtin.
#[test]
fn never_call_leaves_its_block_grid() {
    // (form, head of the program, parameters of `f`, the call)
    let forms = [
        ("os.exit", "import std.os\n", "", "os.exit(3)"),
        ("imported", "import exit from std.os\n", "", "exit(3)"),
        (
            "import alias",
            "import exit as quit from std.os\n",
            "",
            "quit(3)",
        ),
        ("panic", "", "", "panic(\"no\")"),
        (
            "fn",
            "fn die(m: str) -> never {\n    panic(m)\n}\n",
            "",
            "die(\"no\")",
        ),
        (
            "generic fn",
            "fn die[T](m: T) -> never {\n    panic(\"{m}\")\n}\n",
            "",
            "die(1)",
        ),
        (
            "method",
            "struct S {\n    fn die(self, m: str) -> never {\n        panic(m)\n    }\n}\n",
            "s: S, ",
            "s.die(\"no\")",
        ),
        (
            "static method",
            "struct S {\n    fn die(m: str) -> never {\n        panic(m)\n    }\n}\n",
            "",
            "S.die(\"no\")",
        ),
        (
            "protocol method",
            "protocol P {\n    fn die(self, m: str) -> never\n}\n",
            "s: P, ",
            "s.die(\"no\")",
        ),
        (
            "bound method",
            "protocol P {\n    fn die(self, m: str) -> never\n}\nstruct S (P) {\n    fn die(self, m: str) -> never {\n        panic(m)\n    }\n}\nfn g[T: P](s: T, x: int) -> int {\n    if x > 0 {\n        return x\n    }\n    s.die(\"no\")\n}\nprint(g(S(), 1))\n",
            "s: S, ",
            "s.die(\"no\")",
        ),
        ("fn value", "", "d: fn(str) -> never, ", "d(\"no\")"),
        (
            "fn field",
            "struct S {\n    d: fn(str) -> never\n}\n",
            "s: S, ",
            "s.d(\"no\")",
        ),
        (
            "closure",
            "c := fn(m: str) -> never {\n    panic(m)\n}\n",
            "",
            "c(\"no\")",
        ),
        (
            "fn alias type",
            "type D = fn(str) -> never\n",
            "d: D, ",
            "d(\"no\")",
        ),
    ];
    // (context, body of `fn f(<params>x: int, o: int?) -> int`, `{C}` is the call)
    let contexts = [
        ("else guard", "v := r(x) else {\n{C}\n}\nreturn v"),
        ("match arm", "match x {\n1 {\nreturn 1\n}\n_: {C}\n}"),
        ("if and else", "if x > 0 {\nreturn x\n} else {\n{C}\n}"),
        ("fn end", "if x > 0 {\nreturn x\n}\n{C}"),
        ("if value", "v := if x > 0: 1 else: {C}\nreturn v"),
        ("match value", "v := match x {\n1: 1\n_: {C}\n}\nreturn v"),
        ("?? value", "return o ?? {C}"),
        ("typed let", "v: int = {C}\nreturn v"),
        (
            "inline recover",
            "v := recover: {C}\nw: int! = v\nreturn w ?? 1",
        ),
        (
            "closure end",
            "k := fn(y: int) -> int {\nif y > 0 {\nreturn y\n}\n{C}\n}\nreturn k(x)",
        ),
        ("never fn end", "fn inner() -> never {\n{C}\n}\ninner()"),
    ];
    let mut wrong = Vec::new();
    for (form, head, params, call) in forms {
        for (context, body) in contexts {
            let body = body.replace("{C}", call);
            let src = format!(
                "{head}fn r(n: int) -> int! {{\n    return ?n\n}}\nfn f({params}x: int, o: int?) -> int {{\nif x > 9 {{\nprint(r(x), o)\n}}\n{body}\n}}\nprint(f)\n"
            );
            let errs = check_entry(&src);
            if errs.is_empty() {
                entry_no_warn(&src);
            } else {
                wrong.push(format!("{form} x {context}: {errs:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// TICKET-266 — a fn, a method and a closure declared `-> never` must not come back: no `return`,
/// no end that control can reach (Rust E0308 on a `-> !` fn).
#[test]
fn never_fn_must_not_return_or_fall_off() {
    let (end, ret) = ("can reach its end", "cannot `return`");
    for (body, want) in [
        ("print(x)", end),
        ("", end),
        ("if x > 0 {\n    panic(\"x\")\n}", end),
        ("while x > 0 {\n    panic(\"x\")\n}", end),
        ("while true {\n    break\n}", end),
        ("if x > 0 {\n    return\n}\npanic(\"x\")", ret),
        ("return 1", ret),
        ("return ()", ret),
        ("return panic(\"x\")", ret),
    ] {
        entry_rejects(
            &format!("fn bad(x: int) -> never {{\n{body}\n}}\nbad(1)\n"),
            want,
        );
        entry_rejects(
            &format!(
                "struct S {{\n    fn bad(self, x: int) -> never {{\n{body}\n}}\n}}\nS().bad(1)\n"
            ),
            want,
        );
        entry_rejects(
            &format!("bad := fn(x: int) -> never {{\n{body}\n}}\nbad(1)\n"),
            // An empty closure block is the value `()`.
            if body.is_empty() { "never" } else { want },
        );
    }
    for body in ["1", "()", "print(\"x\")", "None"] {
        entry_rejects(&format!("fn bad() -> never: {body}\nbad()\n"), "never");
        entry_rejects(&format!("bad := fn() -> never: {body}\nbad()\n"), "never");
    }
    for ok in [
        "fn die() -> never: panic(\"x\")\ndie()\n",
        "die := fn() -> never: panic(\"x\")\ndie()\n",
        "fn serve() -> never {\n    while true {\n        print(1)\n    }\n}\nserve()\n",
    ] {
        entry_ok(ok);
    }
}

/// "A `never` fn fits a fn slot with any return" goes one way, and only for a value that nobody
/// writes through. A container's type argument is invariant: `gs.push(five)` through an alias of a
/// `List[fn() -> never]` would make `fs[1]()` return. One grid: container x direction.
#[test]
fn never_does_not_make_a_type_argument_covariant() {
    // (name, the type with `{F}` as its argument)
    let containers = [
        ("list", "List[{F}]"),
        ("map value", "Map[str, {F}]"),
        ("channel", "Channel[{F}]"),
        ("shared", "Shared[{F}]"),
        ("rwshared", "RwShared[{F}]"),
        ("struct", "B[{F}]"),
        ("enum", "E[{F}]"),
        ("list of lists", "List[List[{F}]]"),
        ("list of options", "List[({F})?]"),
        ("list of tuples", "List[(int, {F})]"),
        ("struct of lists", "B[List[{F}]]"),
        ("option of list", "List[{F}]?"),
        ("tuple of list", "(int, List[{F}])"),
        ("fn param", "fn({F})"),
        ("fn returning a list", "fn() -> List[{F}]"),
    ];
    let head = "import Shared from std.concurrency\nimport RwShared from std.concurrency\nstruct B[T] {\n    v: T\n}\nenum E[T] {\n    A(T)\n}\n";
    let mut wrong = Vec::new();
    for (name, ty) in containers {
        for (from, to, ok) in [
            ("fn() -> never", "fn() -> int", false),
            ("fn() -> int", "fn() -> never", false),
            ("fn() -> never", "fn() -> never", true),
            ("fn() -> int", "fn() -> int", true),
        ] {
            let (from_ty, to_ty) = (ty.replace("{F}", from), ty.replace("{F}", to));
            for (slot, body) in [
                (
                    "let",
                    format!("fn f(a: {from_ty}) {{\n    b: {to_ty} = a\n    print(b)\n}}\n"),
                ),
                (
                    "argument",
                    format!(
                        "fn g(b: {to_ty}) {{\n    print(b)\n}}\nfn f(a: {from_ty}) {{\n    g(a)\n}}\n"
                    ),
                ),
                (
                    "return",
                    format!("fn f(a: {from_ty}) -> {to_ty} {{\n    return a\n}}\n"),
                ),
            ] {
                let errs = check_entry(&format!("{head}{body}print(f)\n"));
                if errs.is_empty() != ok {
                    wrong.push(format!("{name} x {slot}, {from} to {to}: {errs:?}"));
                }
            }
        }
    }
    let fns = "fn die() -> never { panic(\"die\") }\nfn five() -> int { return 5 }\n";
    // The element type an open literal took from its first value is the same argument.
    for src in [
        "fs := [die]\ngs: List[fn() -> int] = fs\nprint(gs)\n",
        "b := B(die)\nc: B[fn() -> int] = b\nprint(c)\n",
        "fs := []\nfs.push(die)\ngs: List[fn() -> int] = fs\nprint(gs)\n",
        "fs := [die]\nfs.push(five)\nprint(fs)\n",
        "print([[five], [die]])\n",
        "enum O {\n    X(fn() -> int)\n    Y(fn() -> never)\n}\nmatch O.X(five) {\n    O.Y(f) | O.X(f): print(f())\n}\n",
        "ks := [five]\nds := [die]\nprint([ks, ds])\n",
        "ks := [five]\nds := [die]\nv := if ks.len() > 0: ks else: ds\nprint(v)\n",
        "d := die\nd = five\nprint(d)\n",
    ] {
        if check_entry(&format!("{head}{fns}{src}")).is_empty() {
            wrong.push(format!("must be rejected: {src}"));
        }
    }
    // A protocol that promises `never` is not met by a method that returns.
    for (promised, given, ok) in [
        ("never", "int", false),
        ("int", "never", true),
        ("never", "never", true),
    ] {
        let end = if given == "never" {
            "panic(\"x\")"
        } else {
            "return 1"
        };
        let errs = check_entry(&format!(
            "protocol P {{\n    fn m(self) -> {promised}\n}}\nstruct S (P) {{\n    fn m(self) -> {given} {{\n        {end}\n    }}\n}}\np: P = S()\nprint(p)\n"
        ));
        if errs.is_empty() != ok {
            wrong.push(format!("protocol {promised}, method {given}: {errs:?}"));
        }
    }
    for src in [
        "f: fn() -> int = die\nprint(f)\n",
        "fn g(f: fn() -> int) {\n    print(f)\n}\ng(die)\n",
        "struct H {\n    f: fn() -> int\n}\nh := H(die)\nh.f = die\nprint(h)\n",
        "fn g() -> fn() -> int {\n    return die\n}\nprint(g)\n",
        "fs: List[fn() -> int] = [die, five]\nfs.push(die)\nfs[0] = die\nprint(fs)\n",
        "f: (fn() -> int)? = ?die\nprint(f)\n",
        "enum O {\n    X(fn() -> int)\n    Y(fn() -> never)\n}\nmatch O.X(five) {\n    O.X(f) | O.Y(f): print(f())\n}\n",
        "print([five, die], [five] + [die])\n",
        "ys: List[int] = [1].map(fn(n): panic(\"{n}\"))\nprint(ys)\n",
        "b: B[fn() -> int] = B(die)\nprint(b)\n",
    ] {
        let errs = check_entry(&format!("{head}{fns}{src}"));
        if !errs.is_empty() {
            wrong.push(format!("must be accepted: {src} {errs:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// TICKET-266 — `never` is only a whole return type.
#[test]
fn never_is_legal_only_as_a_whole_return() {
    let mut wrong = Vec::new();
    for src in [
        "x: never = 1\nprint(x)\n",
        "x: never = panic(\"x\")\nprint(x)\n",
        "fn f(x: never) {\n    print(x)\n}\n",
        "fn f(...x: never) {\n    print(x)\n}\n",
        "c := fn(x: never) {\n    print(x)\n}\n",
        "struct S {\n    f: never\n}\n",
        "enum E {\n    A(never)\n}\n",
        "fn f() -> List[never] {\n    return []\n}\n",
        "fn f() -> Map[str, never] {\n    return {}\n}\n",
        "fn f() -> (int, never) {\n    return (1, panic(\"x\"))\n}\n",
        "fn f() -> never? {\n    return None\n}\n",
        "fn f() -> never!str {\n    return !\"x\"\n}\n",
        "fn f() -> never! {\n    panic(\"x\")\n}\n",
        "fn f() -> int!never {\n    return ?1\n}\n",
        "fn f(d: fn(never)) {\n    print(d)\n}\n",
        "fn f(d: fn() -> never?) {\n    print(d)\n}\n",
        "protocol P {\n    fn m(self, x: never)\n}\n",
        "type N = never\n",
        "type N = never\nfn f() -> N: panic(\"x\")\n",
        "type L = List[never]\n",
        "type F = fn(never)\n",
        "fn id[T](x: T) -> T {\n    return x\n}\nprint(id[never](1))\n",
        "c := Channel[never](1)\nprint(c)\n",
        "struct B[T] {\n    v: T\n}\nfn f(b: B[never]) {\n    print(b)\n}\n",
        "import Iterator from std.iter\nfn f() -> Iterator[never] {\n    yield 1\n}\n",
    ] {
        let errs = check_src(src);
        if !errs
            .iter()
            .any(|e| e.message.contains("'never' is only a return type"))
        {
            wrong.push(format!("{src:?}: {errs:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    // C has no `never`: an extern fn and a C callback keep the marshalling error.
    for sig in ["fn abort() -> never", "fn atexit(f: fn() -> never) -> int"] {
        let errs = check_src(&format!("extern \"libc.so.6\" {{\n    {sig}\n}}\n"));
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(errs[0].message.contains("not C-marshallable"), "{errs:?}");
    }
}

/// TICKET-266 — a fn that never returns stands in for one that returns a value (Rust coerces `!` to
/// every type), and not the reverse.
#[test]
fn never_fn_value_fits_every_return_and_only_never_fits_never() {
    let head = "fn die(m: str) -> never {\n    panic(m)\n}\nfn k(m: str) -> int {\n    return m.len()\n}\n";
    for ok in [
        "g: fn(str) -> int = die\nprint(g)\n",
        "g: fn(str) = die\nprint(g)\n",
        "g: fn(str) -> never = die\nprint(g)\n",
        "g: fn(str) -> never = panic\nprint(g)\n",
        "g: fn(str) -> int = fn(m): panic(m)\nprint(g)\n",
        "g := fn(m: str) -> int: panic(m)\nprint(g)\n",
        "g: fn(str) -> never = fn(m): panic(m)\nprint(g)\n",
        "print([\"a\"].map(die).len())\n",
        "print([k, die][0](\"a\") + 1)\n",
        "g := if k(\"a\") > 1: k else: die\nprint(g(\"a\") + 1)\n",
        "print(die == k, k == die)\n",
        "for x in [\"a\"].map(die) {\n    print(x)\n}\n",
        "protocol P {\n    fn m(self) -> int\n}\nstruct S (P) {\n    fn m(self) -> never {\n        panic(\"m\")\n    }\n}\np: P = S()\nprint(p.m())\n",
    ] {
        entry_ok(&format!("{head}{ok}"));
    }
    for bad in [
        "g: fn(str) -> never = k\nprint(g)\n",
        "g: fn(str) -> never = print\nprint(g)\n",
        "g: fn(str) -> never = fn(m): print(m)\nprint(g)\n",
        "g: fn(str) -> never = fn(m) {\n    print(m)\n}\nprint(g)\n",
        "protocol P {\n    fn m(self) -> never\n}\nstruct S (P) {\n    fn m(self) -> int {\n        return 1\n    }\n}\nprint(S())\n",
    ] {
        entry_rejects(&format!("{head}{bad}"), "never");
    }
}

/// Only keywords are reserved: a type, a type parameter or a value named `never` that the program
/// declares is that name, as for every builtin type.
#[test]
fn a_declared_never_shadows_the_builtin_type() {
    for src in [
        "struct never {\n    x: int\n}\nfn f(n: never) -> List[never] {\n    return [n]\n}\nprint(f(never(1)))\n",
        "type never = int\nx: never = 1\nprint(x)\n",
        "fn id[never](x: never) -> never {\n    return x\n}\nprint(id(1) + 1)\n",
        "never := 1\nprint(never + 1)\n",
    ] {
        ok(src);
    }
}

#[test]
fn panic_requires_a_str_argument() {
    rejects(
        "fn main() {\n    panic(123)\n}\nmain()\n",
        "panic() expects a str",
    );
}

#[test]
fn panic_arity_is_exactly_one() {
    rejects("fn main() {\n    panic()\n}\nmain()\n", "panic");
    rejects("fn main() {\n    panic(\"a\", \"b\")\n}\nmain()\n", "panic");
}

#[test]
fn inline_diverging_body_infers_nil() {
    // L3-1: a fn whose SOLE body is a diverging call (`fn f(): panic(...)`) has no annotation and
    // no `return` — its inline-expr type is bottom (Unknown). It must default to `()` (matching
    // a void body), NOT trip "cannot infer return type". The caller can't use a value anyway.
    ok("fn boom(): panic(\"x\")\nfn main() {\n    boom()\n}\nmain()\n");
    // Regression: a void body still infers nil; an annotated diverging body still ok.
    ok("fn v(): print(\"x\")\nfn main() {\n    v()\n}\nmain()\n");
    ok("fn b() -> int: panic(\"x\")\nfn main() {\n    print(\"ok\")\n}\nmain()\n");
    // panic's arg checks still fire through the inline body (Unknown-default doesn't skip pass 2).
    rejects(
        "fn boom(): panic(123)\nfn main() {\n    boom()\n}\nmain()\n",
        "panic() expects a str",
    );
}

#[test]
fn user_method_named_panic_does_not_suppress_missing_return() {
    // A user method literally named `panic` compiles to CallMethod and RETURNS normally — it does
    // NOT diverge. A `-> int` body whose tail is `p.panic(...)` must still be rejected for falling
    // off the end (only the bare builtin call `panic(...)` is a divergence).
    rejects(
        "struct P {\n    x: int\n    fn panic(self, m: str) -> int {\n        return -1\n    }\n}\nfn f(p: P, ok: bool) -> int {\n    if ok {\n        return 100\n    }\n    p.panic(\"bad\")\n}\nfn main() {\n    print(\"ok\")\n}\nmain()\n",
        "can fall off the end",
    );
}

// ===== enum methods =====

#[test]
fn enum_method_call_typechecks() {
    ok(
        "enum Color {\n    Red\n    Green\n    fn area(self) -> int {\n        match self {\n            Color.Red { return 1 }\n            Color.Green { return 2 }\n        }\n    }\n}\nfn main() {\n    c := Color.Red\n    x: int = c.area()\n    print(x)\n}\nmain()\n",
    );
}

#[test]
fn enum_method_missing_rejected() {
    rejects(
        "enum Color {\n    Red\n    Green\n}\nfn main() {\n    c := Color.Red\n    c.foo()\n}\nmain()\n",
        "no method 'foo'",
    );
}

#[test]
fn enum_method_returns_new_variant_ok() {
    ok(
        "enum Sw {\n    On\n    Off\n    fn flip(self) -> Sw {\n        match self {\n            Sw.On { return Sw.Off }\n            Sw.Off { return Sw.On }\n        }\n    }\n}\nfn main() {\n    s := Sw.On\n    print(s.flip().flip() == s)\n}\nmain()\n",
    );
}

#[test]
fn generic_enum_method_uses_type_param_ok() {
    ok(
        "enum Box[T] {\n    Val(T)\n    fn get(self) -> T {\n        match self {\n            Box.Val(x) { return x }\n        }\n    }\n}\nfn main() {\n    b := Box.Val(5)\n    n: int = b.get()\n    print(n)\n}\nmain()\n",
    );
}

#[test]
fn enum_str_satisfies_stringable_ok() {
    ok(
        "enum Color {\n    Red\n    Green\n    fn str(self) -> str {\n        match self {\n            Color.Red { return \"red\" }\n            Color.Green { return \"green\" }\n        }\n    }\n}\nfn main() {\n    print(Color.Red)\n}\nmain()\n",
    );
}

#[test]
fn enum_add_bound_into_generic_fn_ok() {
    ok(
        "import Add from std.ops\nenum Money(Add) {\n    Cents(int)\n    fn add(self, other: Money) -> Money {\n        match self {\n            Money.Cents(a) {\n                match other {\n                    Money.Cents(b) { return Money.Cents(a + b) }\n                }\n            }\n        }\n    }\n}\nfn twice[T: Add](x: T) -> T {\n    return x + x\n}\nfn main() {\n    m := twice(Money.Cents(3))\n    print(m.add(m) == Money.Cents(12))\n}\nmain()\n",
    );
}

#[test]
fn a_fallible_void_success_is_a_bare_return_or_a_wrapped_unit() {
    // W8-30: a `!E` is returned all over the stdlib; its success is a bare `return` or `return ?()`.
    ok("fn f() -> !str {\n    return ?()\n}\nfn main() {}\nmain()\n");
    ok("fn f() -> !str {\n    return\n}\nfn main() {}\nmain()\n");
}

#[test]
fn match_unreachable_arm_after_wildcard_not_warned() {
    // W8-40: a `match` arm made unreachable by an earlier `_` wildcard is silently accepted today
    // (no diagnostic at all) — rustc rejects the analogous shape with `unreachable pattern`. This
    // pins the fix: `warns` requires a clean type-check PLUS a matching warning, so it fails today
    // because the checker emits no warning at all for this shape.
    warns(
        "fn main() {\n    x := 1\n    match x {\n        _ {\n            print(\"any\")\n        }\n        1 {\n            print(\"one\")\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
}

#[test]
fn match_unreachable_arm_table() {
    // W8-40: every arm after a prior unguarded irrefutable arm is unreachable, not just the
    // `_`-then-literal shape. Table measured in TICKET-017 `## Digest`.
    warns(
        "enum C {\n    Red\n    Green\n}\nfn main() {\n    c := C.Red\n    match c {\n        _ {\n            print(\"any\")\n        }\n        C.Red {\n            print(\"red\")\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
    warns(
        "fn main() {\n    x := 1\n    match x {\n        _ {\n            print(\"a\")\n        }\n        _ {\n            print(\"b\")\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
    warns(
        "fn main() {\n    x := 1\n    match x {\n        _ {\n            print(\"a\")\n        }\n        n {\n            print(n)\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
    warns(
        "fn main() {\n    x := 1\n    match x {\n        n {\n            print(n)\n        }\n        1 {\n            print(\"one\")\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
    warns(
        "fn main() {\n    o: int? = ?1\n    match o {\n        _ {\n            print(\"any\")\n        }\n        ?v {\n            print(v)\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
    warns(
        "fn main() {\n    x := 1\n    r := match x {\n        _: \"any\"\n        1: \"one\"\n    }\n    print(r)\n}\nmain()\n",
        "unreachable",
    );
    warns(
        "fn main() {\n    t := (1, 2)\n    match t {\n        (a, b) {\n            print(a)\n        }\n        (1, 2) {\n            print(\"onetwo\")\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
    warns(
        "fn main() {\n    x := 1\n    match x {\n        1 | _ {\n            print(\"a\")\n        }\n        2 {\n            print(\"b\")\n        }\n    }\n}\nmain()\n",
        "unreachable",
    );
}

#[test]
fn match_reachable_arms_do_not_warn() {
    // W8-40 neighbours: a literal-then-wildcard, a guarded catch-all, and range subsumption all
    // stay silent — see `## Decisions`.
    no_warn(
        "fn main() {\n    x := 1\n    match x {\n        1 {\n            print(\"one\")\n        }\n        _ {\n            print(\"other\")\n        }\n    }\n}\nmain()\n",
    );
    no_warn(
        "fn main() {\n    x := 1\n    c := true\n    match x {\n        _ if c {\n            print(\"a\")\n        }\n        1 {\n            print(\"b\")\n        }\n        _ {\n            print(\"c\")\n        }\n    }\n}\nmain()\n",
    );
    no_warn(
        "fn main() {\n    x := 5\n    match x {\n        0..10 {\n            print(\"lo\")\n        }\n        5 {\n            print(\"five\")\n        }\n        _ {\n            print(\"hi\")\n        }\n    }\n}\nmain()\n",
    );
}

#[test]
fn raw_string_is_str_type() {
    // A raw string is plain `str` everywhere a normal string is — annotating it `str` is clean.
    ok("fn main() {\n    s: str = r\"\\d+\"\n    print(s)\n}\nmain()\n");
    // ...and using it where an `int` is expected is rejected (proves it's classified `str`, not int).
    rejects("fn main() {\n    n: int = r\"x\"\n}\nmain()\n", "str");
}

#[test]
fn generator_ban_messages_do_not_say_experimental() {
    // The generator ban on `defer` / `spawn` / `parallel` is a rule, not an experiment.
    for body in [
        "defer print(0)",
        "parallel {\n        spawn print(0)\n}",
        "spawn print(0)",
    ] {
        let src = format!(
            "import Iterator from std.iter\nfn g() -> Iterator[int] {{\n    {body}\n    yield 1\n}}\n"
        );
        let errs = check_src(&src);
        assert!(
            errs.iter()
                .any(|e| e.message.contains("inside a generator")),
            "expected a generator ban error for {body:?}, got: {errs:?}"
        );
        assert!(
            !errs.iter().any(|e| e.message.contains("experimental")),
            "generator ban message calls the ban experimental for {body:?}: {errs:?}"
        );
    }
}
