//! "Is this value a `P`, and with which argument": the refused half of the grid whose accepted half
//! runs in `tests/chz/spec/protocol_grid_test.chz`. Each cell is one program, a wrong value or a
//! wrong use in one position, and the checker refuses it: a cell that checks and then faults, or
//! that runs, is red. Each position also runs with a right value, so a cell cannot be refused for a
//! mistake in its template.
//!
//! The owner is `protocol_args` (`src/checker/hooks.rs`).

#[path = "support/grid_cell.rs"]
mod grid_cell;
#[path = "support/grid_tests.rs"]
#[macro_use]
mod grid_tests;

use grid_cell::{Cell, Expect, run_grid};

const LIB: &str = "\
protocol P[T] {
    fn get(self) -> T
    fn first(self) -> T { return self.get() }
}
protocol Kid[T](P[T]) {
    fn kid(self) -> T { return self.get() }
}
struct Far(P[int], Kid[int]) {
    n: int
    fn get(self) -> int { return self.n }
}
";

const HEAD: &str = "\
import P, Kid, Far from lib
import std.meta
import Item from std.meta
protocol Gen {
    @generated_by(one)
    fn made(self) -> int
}
@macro
fn one(sig: std.meta.Member, item: Item) -> std.meta.Expr { return @quote: 1 }
struct Str(P[int], Kid[int]) {
    n: int
    fn get(self) -> int { return self.n }
}
enum En(P[int], Kid[int]) {
    V
    fn get(self) -> int { return 1 }
}
struct Gn[T](P[T], Kid[T]) {
    v: T
    fn get(self) -> T { return self.v }
}
struct Der(Gen, P[int], Kid[int]) {
    n: int
    fn get(self) -> int { return self.made() }
}
struct Unlisted {
    n: int
    fn get(self) -> int { return self.n }
    fn first(self) -> int { return self.n }
    fn kid(self) -> int { return self.n }
}
struct OfStr(P[str], Kid[str]) {
    n: int
    fn get(self) -> str { return \"s\" }
}
struct Box[T] { p: P[T] }
struct KidBox[T] { p: Kid[T] }
enum Pay[T] { W(P[T]) }
struct Hold[T] {
    t: T
    fn meth(self, p: P[T]) -> T { return p.get() }
    fn own[U](self, p: P[U]) -> U { return p.get() }
    fn call[U](self, f: fn() -> P[U]) -> U { return f().get() }
}
struct Deep[T] { v: T }
fn two_deep[T](p: Deep[Deep[P[T]]]) -> T { return p.v.v.get() }
fn three_deep[T](p: List[Deep[Deep[P[T]]]]) -> T { return p[1].v.v.get() }
fn list_deep[T](p: Deep[List[P[T]]]) -> T { return p.v[0].get() }
fn one_deep[T](p: Deep[P[T]]) -> T { return p.v.get() }
struct Duo[A, B] {
    a: A
    b: B
}
fn beside_optional[T](p: Duo[P[T], T?]) -> T { return p.a.get() }
fn beside_open[U](p: Duo[U, P[int]]) -> int { return p.b.get() }
fn tuple_list[T](p: List[(T, P[int])]) -> int {
    a, b := p[0]
    return b.get()
}
fn closure_deep[T](p: Deep[fn(int) -> P[T]]) -> T { return p.v(1).get() }
fn closure_list[T](p: List[fn(int) -> P[T]]) -> T { return p[0](1).get() }
fn run[T](f: fn() -> T) -> T { return f() }
fn option_deep[T](p: Deep[Deep[P[T]]]?) -> T { return (p ?? panic(\"none\")).v.v.get() }
struct FnBox[T] { f: fn() -> P[T] }
enum FnPay[T] { G(fn() -> P[T]) }
fn fixed(p: P[int]) -> int { return p.get() }
fn any_of[T](p: P[T]) -> T { return p.get() }
fn any_kid[T](p: Kid[T]) -> T { return p.kid() }
fn bound[S: P[T], T](p: S) -> T { return p.get() }
fn bound_kid[S: Kid[T], T](p: S) -> T { return p.kid() }
fn in_option[T](p: P[T]?) -> T { return (p ?? panic(\"none\")).get() }
fn in_list[T](p: List[P[T]]) -> T { return p[0].get() }
fn in_map[T](p: Map[str, P[T]]) -> T { return p[\"a\"].get() }
fn twice[T](a: P[T], b: P[T]) -> T { return b.get() }
fn pack[T](...a: P[T]) -> T { return a[0].get() }
fn called[T](f: fn() -> P[T]) -> T { return f().get() }
fn payload(p: Pay[int]) -> int {
    match p {
        Pay.W(x) { return x.get() }
    }
}
fn fn_payload(p: FnPay[int]) -> int {
    match p {
        FnPay.G(f) { return f().get() }
    }
}
fn inside[S: P[int]](s: S) -> int { return P.first(s) }
fn pr(x: int) { print(x + 0) }
fn p_value() -> P[int] { return Str(1) }
fn kid_value() -> Kid[int] { return Str(1) }
";

/// The positions that take a `P`; `$` is the value. Each prints 1 for a right one.
const POSITIONS: &[(&str, &str)] = &[
    ("slot", "x: P[int] = $\npr(x.get())"),
    ("return", "fn f() -> P[int] { return $ }\npr(f().get())"),
    ("parameter", "pr(fixed($))"),
    ("inferred", "pr(any_of($))"),
    ("inferred, no hint", "x := any_of($)\npr(x)"),
    ("bound", "pr(bound($))"),
    ("bound, no hint", "x := bound($)\npr(x)"),
    ("option", "pr(in_option(?$))"),
    ("list", "pr(in_list([$]))"),
    ("mixed list", "pr(in_list([Str(1), $]))"),
    ("map", "pr(in_map({\"a\": $}))"),
    ("second argument", "pr(twice(Str(1), $))"),
    ("pack", "pr(pack($))"),
    ("mixed pack", "pr(pack(Str(1), $))"),
    ("closure", "pr(called(fn(): $))"),
    ("closure, no hint", "x := called(fn(): $)\npr(x)"),
    ("closure of a method", "pr(Hold(1).call(fn(): $))"),
    ("closure in a field", "b := FnBox(fn(): $)\npr(b.f().get())"),
    ("closure in a payload", "pr(fn_payload(FnPay.G(fn(): $)))"),
    ("field", "b := Box($)\npr(b.p.get())"),
    ("field, written", "b := Box[int]($)\npr(b.p.get())"),
    ("payload", "pr(payload(Pay.W($)))"),
    ("method", "pr(Hold(1).meth($))"),
    ("method, inferred", "pr(Hold(\"a\").own($))"),
    ("protocol name", "pr(P.get($))"),
    ("protocol name, default", "pr(P.first($))"),
    ("protocol name, no hint", "x := P.first($)\npr(x)"),
    ("under a bound", "pr(inside($))"),
    ("protocol name, written", "pr(P[int].get($))"),
    ("protocol name, written, default", "pr(P[int].first($))"),
    ("protocol name, deferred", "defer P[int].get($)\npr(1)"),
    (
        "protocol name, spawned",
        "parallel { spawn P[int].first($) }\npr(1)",
    ),
    (
        "comprehension",
        "xs: List[P[int]] = [$ for i in 0..2]\npr(xs[1].get())",
    ),
    ("comprehension, inferred", "pr(in_list([$ for i in 0..2]))"),
    ("comprehension, map", "pr(in_map({k: $ for k in [\"a\"]}))"),
    (
        "comprehension, return",
        "fn f() -> List[P[int]] { return [$ for i in 0..2] }\npr(f()[0].get())",
    ),
    ("two levels", "pr(two_deep(Deep(Deep($))))"),
    (
        "three levels",
        "pr(three_deep([Deep(Deep(Str(1))), Deep(Deep($))]))",
    ),
    ("list in a struct", "pr(list_deep(Deep([$])))"),
    ("option of a struct", "pr(option_deep(?Deep(Deep($))))"),
    ("beside an open optional", "pr(beside_optional(Duo($, ?3)))"),
    ("beside an open type", "pr(beside_open(Duo(\"a\", $)))"),
    ("tuple in a list", "pr(tuple_list([(\"a\", $)]))"),
    ("closure in a struct", "pr(closure_deep(Deep(fn(x): $)))"),
    (
        "closure with an if",
        "pr(called(fn(): if false: Str(2) else: $))",
    ),
    (
        "closure with an if, in a struct",
        "pr(closure_deep(Deep(fn(x): if x == 2: Str(2) else: $)))",
    ),
    ("closure in a list", "pr(closure_list([fn(x): $]))"),
    (
        "closure in a comprehension",
        "pr(closure_list([fn(x): $ for i in 0..2]))",
    ),
    ("if, inferred", "pr(any_of(if false: Str(2) else: $))"),
    (
        "if in a comprehension",
        "pr(in_list([if i == 1: Str(2) else: $ for i in 0..2]))",
    ),
    ("through a generic call", "pr(one_deep(run(fn(): Deep($))))"),
];

/// The positions that take a `Kid`, where a plain `P` is wrong too.
const KID_POSITIONS: &[(&str, &str)] = &[
    ("kid slot", "x: Kid[int] = $\npr(x.kid())"),
    ("kid inferred", "pr(any_kid($))"),
    ("kid bound", "pr(bound_kid($))"),
    ("kid field", "b := KidBox($)\npr(b.p.kid())"),
    ("kid name, default", "pr(Kid.kid($))"),
    ("kid name, inherited", "pr(Kid.get($))"),
    ("kid name, inherited default", "pr(Kid.first($))"),
    ("kid name, written", "pr(Kid[int].first($))"),
    ("kid name, deferred", "defer Kid[int].first($)\npr(1)"),
];

/// Uses that read the `int` of a right value as a `str`.
const WRONG_USES: &[(&str, &str)] = &[
    ("protocol name", "x: str = P.first($)\nprint(x.upper())"),
    (
        "protocol name, return",
        "fn w() -> str { return P.get($) }\nprint(w().upper())",
    ),
    ("inferred", "x: str = any_of($)\nprint(x.upper())"),
    ("protocol name, written", "print(P[str].get($).upper())"),
    ("protocol name, unknown type", "pr(P[Nope].get($))"),
    ("protocol name, two arguments", "pr(P[int, str].get($))"),
    ("protocol name, deferred", "defer P[str].get($)"),
    (
        "comprehension",
        "xs: List[P[str]] = [$ for i in 0..2]\nprint(xs[0].get().upper())",
    ),
    (
        "two levels",
        "x: str = two_deep(Deep(Deep($)))\nprint(x.upper())",
    ),
    ("bound", "x: str = bound($)\nprint(x.upper())"),
    ("written", "print(any_of[str]($).upper())"),
    ("slot", "x: P[str] = $\nprint(x.get().upper())"),
    ("field", "b: Box[str] = Box($)\nprint(b.p.get().upper())"),
    ("closure", "x: str = called(fn(): $)\nprint(x.upper())"),
    ("second type", "pr(twice(OfStr(1), $))"),
];

fn cell(name: &str, head: &str, body: &str, expect: Expect) -> Cell {
    Cell {
        name: name.to_string(),
        files: vec![
            ("lib.chz".to_string(), LIB.to_string()),
            ("main.chz".to_string(), format!("{head}{body}\n")),
        ],
        expect,
    }
}

/// The checker refuses it; a run-time fault says `runtime error`.
fn refused() -> Expect {
    Expect::Rejects("type error")
}

grid_tests!(ROWS in cells: [right, int_value, unlisted, other_argument, parent_value,
    r#struct, r#enum, generic, derived, imported, protocol_value, child_value] => crate::row);

fn row(name: &str) {
    let all = || POSITIONS.iter().chain(KID_POSITIONS);
    let put = |body: &str, v: &str| body.replace('$', v);
    let wrong_uses = |v: &str| -> Vec<Cell> {
        WRONG_USES
            .iter()
            .map(|(n, b)| cell(n, HEAD, &put(b, v), refused()))
            .collect()
    };
    let wrong_value = |v: &str| -> Vec<Cell> {
        all()
            .map(|(n, b)| cell(n, HEAD, &put(b, v), refused()))
            .collect()
    };
    let cells = match name {
        "right" => all()
            .map(|(n, b)| cell(n, HEAD, &put(b, "Str(1)"), Expect::Prints("1".to_string())))
            .collect(),
        "int_value" => wrong_value("5"),
        "unlisted" => wrong_value("Unlisted(1)"),
        "other_argument" => wrong_value("OfStr(1)"),
        "parent_value" => KID_POSITIONS
            .iter()
            .map(|(n, b)| cell(n, HEAD, &put(b, "p_value()"), refused()))
            .collect(),
        "struct" => wrong_uses("Str(1)"),
        "enum" => wrong_uses("En.V"),
        "generic" => wrong_uses("Gn(1)"),
        "derived" => wrong_uses("Der(1)"),
        "imported" => wrong_uses("Far(1)"),
        "protocol_value" => wrong_uses("p_value()"),
        "child_value" => wrong_uses("kid_value()"),
        other => panic!("no row '{other}'"),
    };
    run_grid(&format!("protocol-args-{name}"), &cells, &[]);
}

const STD: &str = "\
import Iterator, Iterable from std.iter
import Sized, Collection from std.collections
import Add, Arithmetic, Index, Contains from std.ops
import Eq, Comparable, Hashable from std.cmp
struct Plain { n: int }
struct Up(Iterator[int]) {
    n: int
    fn next(self) -> int? { return None }
}
struct Take[T](Iterator[T]) {
    src: Iterator[T]
    fn next(self) -> T? { return self.src.next() }
}
fn at[K, V](p: Index[K, V], k: K) -> V { return p[k] }
fn step[T](p: Iterator[T]) -> T? { return p.next() }
fn size[T](p: Collection[T]) -> int { return p.len() }
";

#[test]
fn a_std_protocol_refuses_a_value_that_is_none() {
    let calls = [
        "Sized.is_empty(5)",
        "Sized.len(5)",
        "Sized.len(?[1])",
        "Iterable.iter(5)",
        "Iterable.iter(fn(): 1)",
        "Iterator.next([1])",
        "Iterator.iter([1])",
        "Iterator.iter(5)",
        "Error.error(5)",
        "Error.origin(5)",
        "Index.index(5, 0)",
        "Index.index([1], \"a\")",
        "Contains.contains(5, 1)",
        "Comparable.compare(Plain(1), Plain(1))",
        "Add.add(Plain(1), Plain(1))",
        "Arithmetic.add(\"a\", \"b\")",
        "Eq.eq(1, \"a\")",
        "Hashable.hash([1])",
        "at([1], \"a\")",
        "at(5, 0)",
        "step([1])",
        "size(5)",
        "size(Up(0))",
        "Take([1]).next()",
    ];
    let bodies = [
        "x: Any = [1]\nprint(Sized.len(x))",
        "parallel { spawn Sized.len(5) }",
        "fn f() { defer Sized.len(5) }\nf()",
        "fn f[T](a: T) -> int { return Sized.len(a) }\nprint(f([1]))",
        "fn f[T](g: fn() -> List[T]) -> T { return g()[0] }\nprint(f(fn(): 5))",
    ];
    let cells: Vec<Cell> = calls
        .iter()
        .map(|c| cell(c, STD, &format!("print({c})"), refused()))
        .chain(bodies.iter().map(|b| cell(b, STD, b, refused())))
        .chain([cell(
            "declarations",
            STD,
            "print(1)",
            Expect::Prints("1".to_string()),
        )])
        .collect();
    run_grid("protocol-args-std", &cells, &[]);
}

const SHAPES: &str = "\
import Comparable from std.cmp
import Add from std.ops
import P from lib
protocol Sh[T] {
    fn z(self) -> int
    fn show(self, x: T) -> str { return \"d\" }
    fn list(self) -> List[T] { return [] }
}
struct Two(Sh[int], Sh[str]) {
    fn z(self) -> int { return 1 }
}
fn tag_of[T](a: Sh[T]) -> int { return a.z() }
fn tag_bound[S: Sh[T], T](a: S) -> int { return a.z() }
fn map_of[T](a: Map[str, Sh[T]]) -> int { return a.len() }
fn pair_of[T](a: (int, Sh[T])) -> int { return 1 }
fn opt_of[T](a: Sh[T]?) -> int { return 1 }
fn call_of[T](a: fn() -> Sh[T]) -> int { return a().z() }
struct ByRet(P[int], P[str]) {
    fn get(self) -> int { return 1 }
    fn get(self) -> str { return \"s\" }
}
fn by_bound[S: P[int]](s: S) -> int { return s.get() }
fn by_slot(s: P[int]) -> int { return s.get() }
protocol Dot(Add) {
    fn dot(self, o: Self) -> int
}
struct V1(Add, Dot) {
    n: int
    fn add(self, other: V1) -> V1 { return V1(self.n + other.n) }
    fn dot(self, o: V1) -> int { return self.n * o.n }
}
struct V2(Add, Dot) {
    s: str
    fn add(self, other: V2) -> V2 { return V2(self.s + other.s) }
    fn dot(self, o: V2) -> int { return o.s.len() }
}
struct Cond[T](P[int]) {
    t: T
    fn get(self) -> int where T: Comparable { return 1 }
}
struct Plain { n: int }
struct One(P[int]) {
    n: int
    fn get(self) -> int { return self.n }
}
fn any_of[T](p: P[T]) -> T { return p.get() }
fn count[T](a: List[P[T]]) -> int { return a.len() }
fn beside[T](a: P[T], b: T) -> T { return b }
";

/// `(program, the fragment that names the rule)`: two listings, overloads by result, `Self` through a protocol value, a
/// `where` that this instantiation fails, a conflict and an invariant list.
#[test]
fn a_use_with_no_single_answer_names_its_rule() {
    let values = "a: Dot = V1(2)\nb: Dot = V2(\"ab\")\n";
    let cells: Vec<Cell> = [
        (
            "print(tag_of(Two()))",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "print(tag_bound(Two()))",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "print(Sh.show(Two(), 1))",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "print(map_of({\"a\": Two()}))",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "print(pair_of((1, Two())))",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "print(opt_of(?Two()))",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "print(call_of(fn(): Two()))",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "x := Two().list()",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        (
            "x := Sh.list(Two())",
            "in one way (Two lists Sh[int], Sh[str])",
        ),
        ("f := Two.list", "in one way (Two lists Sh[int], Sh[str])"),
        (
            "print(by_bound(ByRet()))",
            "its get is picked by the target type",
        ),
        (
            "print(by_slot(ByRet()))",
            "its get is picked by the target type",
        ),
        (
            "x: P[int] = ByRet()",
            "its get is picked by the target type",
        ),
        (
            "x: int = any_of[int](ByRet())",
            "its get is picked by the target type",
        ),
        (
            "xs: List[P[str]] = [ByRet()]",
            "its get is picked by the target type",
        ),
        ("a: Sh[str] = Two()\nprint(Sh.show(a, 1))", "expected str"),
        ("a: Sh[float] = Two()", "(Two lists Sh[int], Sh[str])"),
        (
            &format!("{values}print(Dot.dot(a, b))"),
            "not callable through the protocol value",
        ),
        (
            &format!("{values}print(Add.add(a, b))"),
            "not callable through the protocol value",
        ),
        (
            &format!("{values}print(a.dot(b))"),
            "not callable through the protocol value",
        ),
        ("print(Dot.dot(V1(2), V2(\"a\")))", "expected V1"),
        ("print(P.get(Cond(Plain(1))))", "Comparable"),
        ("print(any_of(Cond(Plain(1))))", "type error"),
        ("print(beside(One(1), \"x\"))", "expected int"),
        ("xs := [One(1)]\nprint(count(xs))", "expected List[P[int]]"),
    ]
    .iter()
    .map(|(body, why): &(&str, &'static str)| cell(body, SHAPES, body, Expect::Rejects(why)))
    // The declarations alone are right.
    .chain([cell(
        "declarations",
        SHAPES,
        "print(1)",
        Expect::Prints("1".to_string()),
    )])
    .collect();
    run_grid("protocol-args-shapes", &cells, &[]);
}
