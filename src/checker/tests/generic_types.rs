// Checker tests: generic structs and enums, method type parameters, parameterized protocols.

use super::*;

// ----- generic structs (G2) -----

const PAIR: &str = "\
struct Pair[A, B] {
    first: A
    second: B
    fn left(self) -> A {
        return self.first
    }
}
";

#[test]
fn generic_struct_field_type_substituted() {
    // first is A=int; assigning it to a str binding must be rejected.
    rejects(
        &format!("{PAIR}p := Pair(1, \"x\")\nn: str = p.first\n"),
        "cannot assign int",
    );
}

#[test]
fn generic_struct_construction_and_field_ok() {
    ok(&format!(
        "{PAIR}p := Pair(1, \"x\")\nn: int = p.first\ns: str = p.second\n"
    ));
}

#[test]
fn generic_struct_method_return_substituted() {
    ok(&format!("{PAIR}p := Pair(7, \"x\")\nn: int = p.left()\n"));
    rejects(
        &format!("{PAIR}p := Pair(7, \"x\")\nn: str = p.left()\n"),
        "cannot assign int",
    );
}

#[test]
fn generic_struct_explicit_type_args_ok() {
    ok(&format!("{PAIR}p: Pair[str, int] = Pair(\"k\", 9)\n"));
}

#[test]
fn generic_struct_wrong_arity_rejected() {
    rejects(
        &format!("{PAIR}p: Pair[int] = Pair(1, 2)\n"),
        "expects 2 type argument(s)",
    );
}

#[test]
fn generic_struct_method_arg_checked_against_type_arg() {
    let src = "\
struct Box[T] {
    val: T
    fn set(self, x: T) -> T {
        return x
    }
}
b := Box(5)
y := b.set(\"nope\")
";
    rejects(src, "expected int");
}

#[test]
fn generic_struct_method_arg_ok() {
    let src = "\
struct Box[T] {
    val: T
    fn set(self, x: T) -> T {
        return x
    }
}
b := Box(5)
y := b.set(9)
";
    ok(src);
}

// ----- method-level type parameters (F1) -----

// A method introducing its own fresh `[U]` beyond the struct's `[T]`.
const BOXMAP: &str = "\
struct Box[T] {
    v: T
    fn map_to[U](self, f: fn(T) -> U) -> U {
        return f(self.v)
    }
}
";

#[test]
fn method_type_param_inferred_from_closure_ok() {
    // U is inferred from the closure's return type (str); the call type-checks and yields str.
    ok(&format!(
        "{BOXMAP}b := Box(5)\ns: str = b.map_to(fn(x: int) -> str: \"n{{x}}\")\n"
    ));
}

#[test]
fn method_type_param_result_type_substituted() {
    // U=str, so binding the result to an int must be rejected (proves U flowed into the return).
    rejects(
        &format!("{BOXMAP}b := Box(5)\nn: int = b.map_to(fn(x: int) -> str: \"n{{x}}\")\n"),
        "cannot assign str",
    );
}

#[test]
fn method_type_param_bound_satisfied_ok() {
    let src = "\
import Comparable from std.cmp
struct Box[T] {
    v: T
    fn biggest[U: Comparable](self, a: U, b: U) -> U {
        if a < b {
            return b
        }
        return a
    }
}
b := Box(0)
r: int = b.biggest(3, 7)
";
    ok(src);
}

#[test]
fn method_type_param_bound_enforced() {
    // U: Comparable, but Plain isn't Comparable — the method bound must be enforced at the call.
    let src = "\
import Comparable from std.cmp
struct Plain {
    n: int
}
struct Box[T] {
    v: T
    fn biggest[U: Comparable](self, a: U, b: U) -> U {
        if a < b {
            return b
        }
        return a
    }
}
b := Box(0)
r := b.biggest(Plain(1), Plain(2))
";
    rejects(src, "does not satisfy Comparable");
}

#[test]
fn method_type_param_arity_checked() {
    let src = "\
struct Box[T] {
    v: T
    fn one[U](self, a: U) -> U {
        return a
    }
}
b := Box(0)
r := b.one(1, 2)
";
    rejects(src, "expects");
}

#[test]
fn method_type_param_shadowing_struct_param_rejected() {
    // A method type param reusing the struct's `T` is a confusing double-binding — reject it.
    let src = "\
struct Box[T] {
    v: T
    fn weird[T](self, x: T) -> T {
        return x
    }
}
";
    rejects(src, "shadows");
}

// ----- user-defined parameterized protocols (F3, concrete-arg bounds) -----

// A user protocol with its own type param `T`, plus a struct conforming at `Container[int]`.
const CONTAINER: &str = "\
protocol Container[T] {
    fn get(self, i: int) -> T
    fn put(self, x: T)
}
struct IntBox(Container[int]) {
    items: List[int]
    fn get(self, i: int) -> int {
        return self.items[i]
    }
    fn put(self, x: int) {
        self.items.push(x)
    }
}
";

#[test]
fn param_protocol_decl_ok() {
    ok("protocol Container[T] {\n    fn get(self, i: int) -> T\n}\n");
}

#[test]
fn param_protocol_bound_conformance_ok() {
    // IntBox satisfies Container[int] (T substituted to int), so first(b) type-checks.
    let src = format!(
        "{CONTAINER}fn first[X: Container[int]](c: X) -> int {{\n    return c.get(0)\n}}\nb := IntBox([10, 20])\nn: int = first(b)\n"
    );
    ok(&src);
}

#[test]
fn param_protocol_body_return_substituted() {
    // Inside `first`, `c.get(0)` is `T` = int (from the bound's arg). Returning it as str is wrong.
    let src = format!(
        "{CONTAINER}fn first[X: Container[int]](c: X) -> str {{\n    return c.get(0)\n}}\n"
    );
    rejects(&src, "int");
}

#[test]
fn param_protocol_bound_arity_mismatch_rejected() {
    // Container takes one type argument; a bare `Container` bound is an arity error.
    let src =
        format!("{CONTAINER}fn first[X: Container](c: X) -> int {{\n    return c.get(0)\n}}\n");
    rejects(&src, "type argument");
}

#[test]
fn param_protocol_missing_method_rejected() {
    // A struct missing `put` does not satisfy Container[int].
    let src = "\
protocol Container[T] {
    fn get(self, i: int) -> T
    fn put(self, x: T)
}
struct Half {
    items: List[int]
    fn get(self, i: int) -> int {
        return self.items[i]
    }
}
fn first[X: Container[int]](c: X) -> int {
    return c.get(0)
}
b := Half([1])
n := first(b)
";
    rejects(src, "does not satisfy Container");
}

#[test]
fn param_protocol_wrong_substituted_signature_rejected() {
    // `get` returns str, but Container[int] requires it return int.
    let src = "\
protocol Container[T] {
    fn get(self, i: int) -> T
}
struct StrBox {
    items: List[str]
    fn get(self, i: int) -> str {
        return self.items[i]
    }
}
fn first[X: Container[int]](c: X) -> int {
    return 0
}
b := StrBox([\"a\"])
n := first(b)
";
    rejects(src, "does not satisfy Container");
}

#[test]
fn param_protocol_forwarding_wrong_arg_rejected() {
    // Review-panel CRITICAL: forwarding a `Container[str]` value into a `Container[int]` bound must
    // be rejected — the bound's type args have to match, not just the protocol name.
    let src = "\
protocol Container[T] {
    fn get(self, i: int) -> T
    fn size(self) -> int
}
struct StrBox(Container[str]) {
    items: List[str]
    fn get(self, i: int) -> str {
        return self.items[i]
    }
    fn size(self) -> int {
        return self.items.len()
    }
}
fn total[X: Container[int]](c: X) -> int {
    return c.size()
}
fn forward[Y: Container[str]](c: Y) -> int {
    return total(c)
}
n := forward(StrBox([\"a\"]))
";
    rejects(src, "does not satisfy Container");
}

#[test]
fn param_protocol_forwarding_matching_arg_ok() {
    // The same forward with matching args (`Container[int]` → `Container[int]`) must still be accepted.
    let src = "\
protocol Container[T] {
    fn get(self, i: int) -> T
    fn size(self) -> int
}
struct IntBox(Container[int]) {
    items: List[int]
    fn get(self, i: int) -> int {
        return self.items[i]
    }
    fn size(self) -> int {
        return self.items.len()
    }
}
fn total[X: Container[int]](c: X) -> int {
    return c.size()
}
fn forward[Y: Container[int]](c: Y) -> int {
    return total(c)
}
n := forward(IntBox([1]))
";
    ok(src);
}

#[test]
fn generic_method_without_receiver_rejected() {
    // Review-panel IMPORTANT: a method whose first param isn't a receiver must NOT silently bind the
    // receiver to the first declared param. Under the "no self ⇒ static" rule, a no-`self` method is
    // a STATIC method — calling it on an INSTANCE (`b.ident()`) is rejected (it is reached only as
    // `Box.ident(...)`). (`ident` here also declares its own `[U]`, but the instance-call rejection
    // fires first.)
    let src = "\
struct Box[T] {
    v: T
    fn ident[U]() -> U {}
}
b := Box(5)
r := b.ident()
";
    rejects(src, "is a static method");
}

#[test]
fn param_protocol_as_value_type_accepted() {
    // A parameterized protocol is now a first-class value/annotation type (Q1). The carried arg is
    // witnessed at every store/pass boundary; a method returning the protocol's param recovers to the
    // carried concrete type (`c.get(0)` on a `Container[int]` yields `int`).
    let src = "\
protocol Container[T] {
    fn get(self, i: int) -> T
}
fn good(c: Container[int]) -> int {
    return c.get(0)
}
";
    ok(src);
}

// ----- review-panel regressions (G1/G2) -----

#[test]
fn bounded_type_param_forwards_to_bounded_call_ok() {
    // Review #1: a `T: Comparable` value must satisfy Comparable when forwarded to another
    // `[U: Comparable]` call (generic composition).
    let src = "\
import Comparable from std.cmp
fn max[T: Comparable](a: T, b: T) -> T {
    if a < b {
        return b
    }
    return a
}
fn pick[T: Comparable](a: T, b: T) -> T {
    return max(a, b)
}
print(pick(3, 7))
";
    ok(src);
}

#[test]
fn generic_struct_bound_enforced_at_construction() {
    // Review C1: a struct type-param bound must be enforced, not just on generic fns.
    let src = "\
import Comparable from std.cmp
struct Plain {
    n: int
}
struct Box[T: Comparable] {
    a: T
}
b := Box(Plain(1))
";
    rejects(src, "does not satisfy Comparable");
}

#[test]
fn generic_struct_bound_enforced_on_explicit_type_arg() {
    let src = "\
import Comparable from std.cmp
struct Plain {
    n: int
}
struct Box[T: Comparable] {
    a: T
}
b: Box[Plain] = Box(Plain(1))
";
    rejects(src, "does not satisfy Comparable");
}

#[test]
fn generic_struct_bound_satisfied_ok() {
    let src = "\
import Comparable from std.cmp
struct Box[T: Comparable] {
    a: T
}
b := Box(5)
c: Box[str] = Box(\"hi\")
";
    ok(src);
}

#[test]
fn type_param_shadows_same_named_struct() {
    // Review I2: an in-scope type parameter shadows a same-named type.
    let src = "\
struct T {
    n: int
}
fn id[T](x: T) -> T {
    return x
}
y := id(5)
";
    ok(src);
}

#[test]
fn bare_generic_struct_without_args_rejected() {
    // Review I3: using a generic struct as a type without its arguments is an error.
    let src = "\
struct Box[T] {
    v: T
}
fn unwrap(b: Box) -> int {
    return 0
}
";
    rejects(src, "expects 1 type argument(s), got 0");
}

// ----- generic enums (type-erased) -----

/// A generic binary tree, the workhorse fixture for the generic-enum tests.
const TREE: &str = "\
enum Tree[T] {
    Leaf
    Node(T, Tree[T], Tree[T])
}
";

#[test]
fn generic_enum_construction_infers_type_arg_ok() {
    // Node(1, Leaf, Leaf) infers T=int; the value flows into a `Tree[int]` slot.
    ok(&format!(
        "{TREE}t: Tree[int] = Tree.Node(1, Tree.Leaf, Tree.Leaf)\n"
    ));
}

#[test]
fn generic_enum_construction_type_mismatch_rejected() {
    // First payload is T; an int and a str in the two Node arms can't both be T.
    rejects(
        &format!("{TREE}t := Tree.Node(1, Tree.Node(\"x\", Tree.Leaf, Tree.Leaf), Tree.Leaf)\n"),
        "expected",
    );
}

#[test]
fn generic_enum_annotation_arg_mismatch_rejected() {
    // A Tree[str] slot can't hold a Node whose payload infers T=int.
    rejects(
        &format!("{TREE}t: Tree[str] = Tree.Node(1, Tree.Leaf, Tree.Leaf)\n"),
        "cannot assign",
    );
}

#[test]
fn generic_enum_match_substitutes_payload_ok() {
    // The `v` bound by `Node(v, ...)` of a `Tree[int]` is int.
    let src = format!(
        "{TREE}fn first(t: Tree[int]) -> int {{\n    match t {{\n        Tree.Leaf {{ return 0 }}\n        Tree.Node(v, l, r) {{ return v }}\n    }}\n}}\n"
    );
    ok(&src);
}

#[test]
fn generic_enum_match_payload_type_enforced() {
    // The `v` bound by `Node(v, ...)` of a `Tree[int]` is int, not str.
    let src = format!(
        "{TREE}fn bad(t: Tree[int]) {{\n    match t {{\n        Tree.Leaf: print(\"l\")\n        Tree.Node(v, l, r) {{\n            s: str = v\n        }}\n    }}\n}}\n"
    );
    rejects(&src, "cannot assign int");
}

#[test]
fn generic_enum_wrong_arity_rejected() {
    rejects(
        &format!("{TREE}t: Tree[int, str] = Tree.Leaf\n"),
        "expects 1 type argument(s)",
    );
}

#[test]
fn bare_generic_enum_without_args_rejected() {
    rejects(
        &format!("{TREE}fn f(t: Tree) -> int {{\n    return 0\n}}\n"),
        "expects 1 type argument(s), got 0",
    );
}

#[test]
fn generic_enum_multi_param_ok() {
    let src = "\
enum Either[A, B] {
    Left(A)
    Right(B)
}
fn fst(e: Either[int, str]) -> int {
    match e {
        Either.Left(a) { return a }
        Either.Right(b) { return 0 }
    }
}
";
    ok(src);
}

#[test]
fn generic_enum_nested_self_referential_ok() {
    // Cons holds T and a nested LinkedList[T]? — the payload references the enum's own param.
    let src = "\
enum LinkedList[T] {
    Nil
    Cons(T, LinkedList[T]?)
}
fn len(l: LinkedList[int]) -> int {
    match l {
        LinkedList.Nil { return 0 }
        LinkedList.Cons(h, t) { return 1 }
    }
}
";
    ok(src);
}

#[test]
fn generic_enum_bound_enforced_at_construction() {
    let src = "\
import Comparable from std.cmp
struct Plain {
    n: int
}
enum Box[T: Comparable] {
    Empty
    Has(T)
}
b := Box.Has(Plain(1))
";
    rejects(src, "does not satisfy Comparable");
}

#[test]
fn generic_enum_bound_satisfied_ok() {
    let src = "\
import Comparable from std.cmp
enum Box[T: Comparable] {
    Empty
    Has(T)
}
b: Box[int] = Box.Has(5)
";
    ok(src);
}

#[test]
fn generic_enum_unknown_bound_rejected() {
    rejects(
        "enum Box[T: Nope] {\n    Has(T)\n}\n",
        "unknown protocol 'Nope'",
    );
}

#[test]
fn struct_and_enum_sharing_a_name_rejected() {
    // Review (Solidity lens): a struct and enum with the same name both registered silently,
    // the enum shadowed; with the merged `Name[args]` Display this surfaced as a nonsense
    // "cannot assign Foo[int] to … Foo[int]". Must be a clean "already defined" instead.
    rejects(
        "struct Foo {\n    n: int\n}\nenum Foo {\n    A\n}\n",
        "type 'Foo' is already defined",
    );
    rejects(
        "enum Bar {\n    A\n}\nstruct Bar {\n    n: int\n}\n",
        "type 'Bar' is already defined",
    );
}
