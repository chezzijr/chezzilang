#![allow(clippy::wildcard_enum_match_arm)]
//! TICKET-239 — the expected type of an expression has ONE channel, so every slot kind gives a
//! value the same verdict, at module scope and in a fn body. Three generated grids, one program
//! per cell, run through the built binary:
//!
//! 1. `expected_type_slot_grid` — slot kind x value x scope. Every accepted cell RUNS and is read
//!    through a `fn show(x: T)` that takes the stored value apart BY PATTERN (`?v`, `!e`, `None`,
//!    a call of the closure, a `len`), so a missed or doubled wrap faults instead of printing the
//!    same text. A plain value at a carrier slot is rejected at every slot with the `?x` fix-it;
//!    its written `?x` twin runs.
//! 2. `join_grid` — construct x pair of sibling values. An accepted cell is two programs: a type
//!    probe (`zz: bool = x` names the joined type in its rejection) and a run.
//! 3. `void_chain_grid` — `x?.m()` where `m` returns nothing, receiver x position.
//! 4. `sibling_form_grid` — a generic call under an annotation: return shape x annotation x the
//!    form of the argument that solves `T`. Every accepted cell RUNS and is read by pattern.
//! 5. `box_ctor_grid` — a one-field generic struct and the 3 task boxes x where the constructor
//!    sits. One verdict per position: a box takes its element type from the slot as the struct does.
//! 6. `call_form_grid` — argument shapes x the 5 spellings of a generic call (fn, constructor,
//!    `m.` constructor, enum variant, static method). One verdict per argument shape.
//! 7. `type_children_grid` — a slot that holds `P[T]` x the type constructor around it.
//! 8. `enclosing_param_grid` — a declared type that holds the enclosing fn's own `T` x the place
//!    that reads it.
//! 9. `literal_at_protocol_grid` — a list, map or set literal at a protocol its type lists, and the
//!    values that keep their own type there.
//! 10. `coalesce_right_grid` — the right side of `??` takes the type of the left side's payload, for
//!     a `T?` and a `T!E` left side.

#[path = "support/grid_cell.rs"]
mod grid_cell;

use grid_cell::{Cell, Expect, run_grid};

fn main_only(name: String, src: String, expect: Expect) -> Cell {
    Cell {
        name,
        files: vec![("main.chz".to_string(), src)],
        expect,
    }
}

fn leak(s: String) -> &'static str {
    Box::leak(s.into_boxed_str())
}

// ===== grid I: slot kind x value x scope =====

/// One typed slot. `decls` go at top level; `stmt` goes at top level or inside `fn main()`.
/// `{T}` is the slot type, `{v}` the value, `{SEED}` another value of type `{T}`. `stmt` hands
/// the stored value to `show`.
struct Slot {
    name: &'static str,
    decls: &'static str,
    stmt: &'static str,
}

const G: &str = "fn g[T](x: T) -> T {\n    return x\n}\n";
const B: &str = "struct B[T] {\n    v: T\n}\n";
const B_MK: &str =
    "struct B[T] {\n    v: T\n    fn mk(x: T) -> B[T] {\n        return B(x)\n    }\n}\n";

const SLOTS: &[Slot] = &[
    Slot {
        name: "typed_binding",
        decls: "",
        stmt: "x: {T} = {v}\nshow(x)",
    },
    Slot {
        name: "fn_arg",
        decls: "fn take(x: {T}) {\n    show(x)\n}\n",
        stmt: "take({v})",
    },
    Slot {
        name: "generic_fn_turbofish",
        decls: G,
        stmt: "r := g[{T}]({v})\nshow(r)",
    },
    Slot {
        name: "generic_fn_inferred",
        decls: G,
        stmt: "r: {T} = g({v})\nshow(r)",
    },
    Slot {
        name: "struct_ctor",
        decls: "struct S {\n    v: {T}\n}\n",
        stmt: "s := S({v})\nshow(s.v)",
    },
    Slot {
        name: "generic_ctor_type_args",
        decls: B,
        stmt: "b := B[{T}]({v})\nshow(b.v)",
    },
    Slot {
        name: "generic_ctor_annotation",
        decls: B,
        stmt: "b: B[{T}] = B({v})\nshow(b.v)",
    },
    Slot {
        name: "static_type_args",
        decls: B_MK,
        stmt: "b := B[{T}].mk({v})\nshow(b.v)",
    },
    Slot {
        name: "static_annotation",
        decls: B_MK,
        stmt: "b: B[{T}] = B.mk({v})\nshow(b.v)",
    },
    Slot {
        name: "non_generic_static",
        decls: "struct S {\n    v: {T}\n    fn mk(x: {T}) -> S {\n        return S(x)\n    }\n}\n",
        stmt: "s := S.mk({v})\nshow(s.v)",
    },
    Slot {
        name: "method",
        decls: "struct M {\n    n: int\n    fn put(self, x: {T}) {\n        show(x)\n    }\n}\n",
        stmt: "m := M(0)\nm.put({v})",
    },
    Slot {
        name: "method_on_generic_receiver",
        decls: "struct C[T] {\n    v: T\n    fn put(self, x: T) {\n        self.v = x\n    }\n}\n",
        stmt: "c := C[{T}]({SEED})\nc.put({v})\nshow(c.v)",
    },
    Slot {
        name: "generic_method",
        decls: "struct M {\n    n: int\n    fn gm[U](self, x: U) -> U {\n        return x\n    }\n}\n",
        stmt: "m := M(0)\nr := m.gm[{T}]({v})\nshow(r)",
    },
    Slot {
        name: "field_assign",
        decls: "struct S {\n    v: {T}\n}\n",
        stmt: "s := S({SEED})\ns.v = {v}\nshow(s.v)",
    },
    Slot {
        name: "tuple_element",
        decls: "",
        stmt: "t: ({T}, int) = ({v}, 1)\nshow(t.0)",
    },
    Slot {
        name: "list_element",
        decls: "",
        stmt: "xs: List[{T}] = [{v}]\nshow(xs[0])",
    },
    Slot {
        name: "map_value",
        decls: "",
        stmt: "m: Map[str, {T}] = {\"k\": {v}}\nshow(m[\"k\"])",
    },
    Slot {
        name: "return",
        decls: "fn mk() -> {T} {\n    return {v}\n}\n",
        stmt: "show(mk())",
    },
    Slot {
        name: "default_param",
        decls: "fn dp(x: {T} = {v}) {\n    show(x)\n}\n",
        stmt: "dp()",
    },
];

#[derive(Clone, Copy)]
enum Out {
    Prints(&'static str),
    Rejects(&'static str),
}

/// One value column: the slot type it is written into, and the uniform verdict for every slot.
struct Val {
    name: &'static str,
    ty: &'static str,
    v: &'static str,
    seed: &'static str,
    /// The `fn show(x: T)` every accepted cell of this column is read through.
    show: &'static str,
    out: Out,
}

const SHOW_OPT: &str = "fn show(x: int?) {\n    match x {\n        ?v {\n            print(\"some {v + 0}\")\n        }\n        None {\n            print(\"none\")\n        }\n    }\n}\n";
const SHOW_RES: &str = "fn show(x: int!str) {\n    match x {\n        ?v {\n            print(\"ok {v + 0}\")\n        }\n        !e {\n            print(\"err {e.upper()}\")\n        }\n    }\n}\n";
const SHOW_FN: &str = "fn show(f: fn(int) -> int) {\n    print(f(4))\n}\n";
const SHOW_OPT_FN: &str = "fn show(x: (fn(int) -> int)?) {\n    match x {\n        ?f {\n            print(f(4))\n        }\n        None {\n            print(\"none\")\n        }\n    }\n}\n";
const SHOW_W: &str = "fn show(x: int8) {\n    print(x)\n}\n";
const SHOW_OPT_W: &str = "fn show(x: int8?) {\n    match x {\n        ?v {\n            print(\"some {v}\")\n        }\n        None {\n            print(\"none\")\n        }\n    }\n}\n";
const SHOW_LIST: &str = "fn show(x: List[int]) {\n    print(x.len())\n}\n";
const SHOW_OPT_LIST: &str = "fn show(x: List[int]?) {\n    match x {\n        ?v {\n            print(\"some {v.len()}\")\n        }\n        None {\n            print(\"none\")\n        }\n    }\n}\n";

const WIDTH: Out = Out::Rejects("describes the C boundary only");
/// The slot note: a plain value where a carrier is expected.
const FIX: &str = "write ?x (a plain value is never wrapped on its own)";
/// A plain value at a carrier slot: never wrapped on its own, the message names `?x`.
const NO_WRAP: Out = Out::Rejects(FIX);

const VALS: &[Val] = &[
    Val {
        name: "plain",
        ty: "int?",
        v: "5",
        seed: "None",
        show: SHOW_OPT,
        out: NO_WRAP,
    },
    Val {
        name: "present",
        ty: "int?",
        v: "?5",
        seed: "None",
        show: SHOW_OPT,
        out: Out::Prints("some 5"),
    },
    Val {
        name: "err",
        ty: "int!str",
        v: "!\"e\"",
        seed: "?0",
        show: SHOW_RES,
        out: Out::Prints("err E"),
    },
    Val {
        name: "none",
        ty: "int?",
        v: "None",
        seed: "?0",
        show: SHOW_OPT,
        out: Out::Prints("none"),
    },
    Val {
        name: "untyped_closure",
        ty: "fn(int) -> int",
        v: "fn(a): a + 1",
        seed: "fn(a: int) -> int: a",
        show: SHOW_FN,
        out: Out::Prints("5"),
    },
    Val {
        name: "untyped_closure_into_optional",
        ty: "(fn(int) -> int)?",
        v: "fn(a): a + 1",
        seed: "None",
        show: SHOW_OPT_FN,
        out: NO_WRAP,
    },
    Val {
        name: "written_untyped_closure_into_optional",
        ty: "(fn(int) -> int)?",
        v: "?fn(a): a + 1",
        seed: "None",
        show: SHOW_OPT_FN,
        out: Out::Prints("5"),
    },
    Val {
        name: "typed_closure_into_optional",
        ty: "(fn(int) -> int)?",
        v: "fn(a: int) -> int: a + 1",
        seed: "None",
        show: SHOW_OPT_FN,
        out: NO_WRAP,
    },
    Val {
        name: "written_typed_closure_into_optional",
        ty: "(fn(int) -> int)?",
        v: "?fn(a: int) -> int: a + 1",
        seed: "None",
        show: SHOW_OPT_FN,
        out: Out::Prints("5"),
    },
    Val {
        name: "width",
        ty: "int8",
        v: "300",
        seed: "1",
        show: SHOW_W,
        out: WIDTH,
    },
    Val {
        name: "width_into_optional",
        ty: "int8?",
        v: "300",
        seed: "None",
        show: SHOW_OPT_W,
        out: WIDTH,
    },
    Val {
        name: "empty_list",
        ty: "List[int]",
        v: "[]",
        seed: "[1]",
        show: SHOW_LIST,
        out: Out::Prints("0"),
    },
    Val {
        name: "empty_list_into_optional",
        ty: "List[int]?",
        v: "[]",
        seed: "None",
        show: SHOW_OPT_LIST,
        out: NO_WRAP,
    },
    Val {
        name: "written_empty_list_into_optional",
        ty: "List[int]?",
        v: "?[]",
        seed: "None",
        show: SHOW_OPT_LIST,
        out: Out::Prints("some 0"),
    },
];

/// The verdict of `val` at `slot`. A slot that checks the whole value against its annotation (a
/// generic ctor or static under `B[T]`, a tuple) rejects a plain value as the whole type, with no
/// fix-it.
fn slot_verdict(slot: &Slot, val: &Val) -> Expect {
    match val.out {
        Out::Prints(s) => Expect::Prints(s.to_string()),
        Out::Rejects(f) if f == FIX => {
            let found = match val.name {
                "plain" => "int",
                "empty_list_into_optional" => "List[?]",
                _ => "fn(int) -> int",
            };
            let ty = val.ty;
            match slot.name {
                "generic_ctor_annotation" | "static_annotation" => Expect::Rejects(leak(format!(
                    "cannot assign B[{found}] to variable of type B[{ty}]"
                ))),
                "tuple_element" => Expect::Rejects(leak(format!(
                    "cannot assign ({found}, int) to variable of type ({ty}, int)"
                ))),
                _ => Expect::Rejects(f),
            }
        }
        Out::Rejects(f) => Expect::Rejects(f),
    }
}

fn slot_program(slot: &Slot, val: &Val, in_fn: bool) -> String {
    let fill = |s: &str| {
        s.replace("{T}", val.ty)
            .replace("{v}", val.v)
            .replace("{SEED}", val.seed)
    };
    let mut src = String::new();
    if val.ty.contains("int8") {
        src.push_str("import int8 from std.ffi\n");
    }
    src.push_str(val.show);
    src.push_str(&fill(slot.decls));
    let stmt = fill(slot.stmt);
    if in_fn {
        src.push_str("fn main() {\n");
        for l in stmt.lines() {
            src.push_str("    ");
            src.push_str(l);
            src.push('\n');
        }
        src.push_str("}\nmain()\n");
    } else {
        src.push_str(&stmt);
        src.push('\n');
    }
    src
}

/// 19 slots x 2 scopes x 14 values. Red before TICKET-239 in 107 cells: an untyped closure into
/// `(fn)?` at every slot, a typed one at all but three, a plain value and `[]` into an optional at
/// the six generic slots, `!e` at five generic slots at module scope, and `300` at an annotation-
/// only generic slot (accepted, or rejected with the wrong text).
#[test]
fn expected_type_slot_grid() {
    let mut cells = Vec::new();
    for slot in SLOTS {
        for val in VALS {
            for (scope, in_fn) in [("module", false), ("fn_body", true)] {
                cells.push(main_only(
                    format!("{}/{}/{scope}", slot.name, val.name),
                    slot_program(slot, val, in_fn),
                    slot_verdict(slot, val),
                ));
            }
        }
    }
    assert_eq!(cells.len(), 19 * 14 * 2);
    run_grid("expected-type-slot", &cells, &[]);
}

// ===== grid II: construct x pair =====

/// The join note (owner, 2026-10-10): a carrier, or a bare `None`, beside a plain int does not
/// join; the plain side never wraps, so the message names `?x`.
const NOTE: &str = "write ?x for the plain int";
const HASHABLE: &str = "set element type must implement Hashable";

/// What a pair of sibling values joins to, before the construct wraps it.
#[derive(Clone, Copy)]
enum Join {
    /// The joined element type.
    Ty(&'static str),
    /// No join; `Some(extra)` is a second fragment the message carries beside the construct's own.
    No(Option<&'static str>),
}

struct Pair {
    name: &'static str,
    vs: &'static [&'static str],
    /// The type of the `??` left operand that makes this pair; `None` when `??` cannot spell it.
    coalesce_lhs: Option<&'static str>,
    join: Join,
}

const PAIRS: &[Pair] = &[
    Pair {
        name: "T+T",
        vs: &["1", "2"],
        coalesce_lhs: Some("int?"),
        join: Join::Ty("int"),
    },
    Pair {
        name: "T?+T",
        vs: &["w", "5"],
        coalesce_lhs: Some("int??"),
        join: Join::No(Some(NOTE)),
    },
    Pair {
        name: "T?+?T",
        vs: &["w", "?5"],
        coalesce_lhs: Some("int??"),
        join: Join::Ty("int?"),
    },
    // `??` has two operands: no three-operand cell.
    Pair {
        name: "T?+T+None",
        vs: &["w", "5", "None"],
        coalesce_lhs: None,
        join: Join::No(Some(NOTE)),
    },
    Pair {
        name: "T?+?T+None",
        vs: &["w", "?5", "None"],
        coalesce_lhs: None,
        join: Join::Ty("int?"),
    },
    Pair {
        name: "T!E+T!E",
        vs: &["a()", "b()"],
        coalesce_lhs: Some("(int!str)?"),
        join: Join::Ty("int!str"),
    },
    Pair {
        name: "T!E+T!F",
        vs: &["a()", "f()"],
        coalesce_lhs: Some("(int!str)?"),
        join: Join::No(None),
    },
    Pair {
        name: "T!E+T",
        vs: &["a()", "5"],
        coalesce_lhs: Some("(int!str)?"),
        join: Join::No(Some(NOTE)),
    },
    Pair {
        name: "T!E+?T",
        vs: &["a()", "?5"],
        coalesce_lhs: Some("(int!str)?"),
        join: Join::Ty("int!str"),
    },
    Pair {
        name: "int+float",
        vs: &["1", "2.0"],
        coalesce_lhs: Some("int?"),
        join: Join::No(Some("write 1.0")),
    },
    // The `??` payload is never a written `None`: no `None`-first cell.
    Pair {
        name: "None+T",
        vs: &["None", "5"],
        coalesce_lhs: None,
        join: Join::No(Some(NOTE)),
    },
    Pair {
        name: "None+?T",
        vs: &["None", "?5"],
        coalesce_lhs: None,
        join: Join::Ty("int?"),
    },
    Pair {
        name: "T!E+!e",
        vs: &["a()", "!\"e\""],
        coalesce_lhs: Some("(int!str)?"),
        join: Join::Ty("int!str"),
    },
    // The `??` payload is never a bare `!e`: no `!e`-first cell.
    Pair {
        name: "!e+T!E",
        vs: &["!\"e\"", "a()"],
        coalesce_lhs: None,
        join: Join::Ty("int!str"),
    },
];

const CONSTRUCTS: &[&str] = &["if", "match", "list", "set", "map", "??", "recover"];

/// The statements that bind `x` to the construct over the pair, or `None` when it has no spelling.
fn construct(k: &str, p: &Pair) -> Option<Vec<String>> {
    let (a, b) = (p.vs[0], p.vs[1]);
    let c = p.vs.get(2);
    Some(match k {
        "if" => match c {
            None => vec![format!("x := if c: {a} else: {b}")],
            Some(c) => vec![format!("x := if c: {a} elif n == 1: {b} else: {c}")],
        },
        "match" => {
            let mut s = vec!["x := match n {".to_string(), format!("    0: {a}")];
            match c {
                None => s.push(format!("    _: {b}")),
                Some(c) => {
                    s.push(format!("    1: {b}"));
                    s.push(format!("    _: {c}"));
                }
            }
            s.push("}".to_string());
            s
        }
        "list" => vec![format!("x := [{}]", p.vs.join(", "))],
        "set" => vec![format!("x := {{{}}}", p.vs.join(", "))],
        "map" => {
            let kv: Vec<String> =
                p.vs.iter()
                    .enumerate()
                    .map(|(i, v)| format!("\"k{i}\": {v}"))
                    .collect();
            vec![format!("x := {{{}}}", kv.join(", "))]
        }
        "??" => {
            let lhs = p.coalesce_lhs?;
            vec![format!("o: {lhs} = None"), format!("x := o ?? {b}")]
        }
        "recover" => match c {
            None => vec![format!("x := recover: if c: {a} else: {b}")],
            Some(c) => vec![format!(
                "x := recover: if c: {a} elif n == 1: {b} else: {c}"
            )],
        },
        _ => unreachable!(),
    })
}

/// The verdict of construct `k` over pair `p`: the type `x` gets, or the fragments of its rejection.
fn verdict(k: &str, p: &Pair) -> Result<String, Vec<&'static str>> {
    let own = match k {
        "if" | "match" | "recover" => "branches have incompatible types",
        "list" => "list elements differ",
        "map" => "map values differ",
        "??" => "'??' sides have incompatible types",
        _ => "",
    };
    // A `None` beside the carrier types a list / map / set as `int?` first; the plain `5` then
    // meets that element slot (a set's element check names no fix-it).
    let open_none = p.vs.contains(&"None");
    match (k, p.join) {
        ("list", Join::No(Some(NOTE))) if open_none => {
            Err(vec!["list element: expected int?, found int", FIX])
        }
        ("map", Join::No(Some(NOTE))) if open_none => {
            Err(vec!["map value: expected int?, found int", FIX])
        }
        // A set of anything but plain ints is rejected at the element, whatever the pair joins to.
        ("set", _) if p.name != "T+T" => Err(match p.join {
            Join::No(Some(NOTE)) if open_none => {
                vec![HASHABLE, "set element: expected int?, found int"]
            }
            Join::No(Some(NOTE)) => vec![HASHABLE, NOTE],
            _ => vec![HASHABLE],
        }),
        ("set", Join::Ty(t)) => Ok(format!("Set[{t}]")),
        ("list", Join::Ty(t)) => Ok(format!("List[{t}]")),
        ("map", Join::Ty(t)) => Ok(format!("Map[str, {t}]")),
        // An inline `recover` body is `T!`; the body is one `if` expression, so a failed join is the `if` rejection.
        ("recover", Join::Ty(t)) if t.contains('!') => Ok(format!("({t})!")),
        ("recover", Join::Ty(t)) => Ok(format!("{t}!")),
        (_, Join::Ty(t)) => Ok(t.to_string()),
        (_, Join::No(extra)) => Err(std::iter::once(own).chain(extra).collect()),
    }
}

const JOIN_DECLS: &str = "struct JErr(Error) {\n    fn error(self) -> str {\n        return \"j\"\n    }\n}\nfn a() -> int!str {\n    return !\"bad\"\n}\nfn b() -> int!str {\n    return ?5\n}\nfn f() -> int!JErr {\n    return ?5\n}\n";

fn join_program(body: &[String], last: &str, in_fn: bool) -> String {
    let mut src = JOIN_DECLS.to_string();
    // `w` is only bound for the pairs that use it (`T? + T`); binding it for the others is an
    // unused-variable warning, which the run harness treats as a failure.
    let uses_w = body.iter().any(|l| l.contains('w')) || last.contains('w');
    let (head, indent, tail) = if in_fn {
        (
            &format!(
                "fn main(c: bool, n: int) {{\n{}",
                if uses_w { "    w: int? = ?5\n" } else { "" }
            ),
            "    ",
            "}\nmain(true, 0)\n",
        )
    } else {
        (
            &format!(
                "c := true\nn := 0\n{}",
                if uses_w { "w: int? = ?5\n" } else { "" }
            ),
            "",
            "",
        )
    };
    src.push_str(head);
    for l in body.iter().map(String::as_str).chain([last]) {
        src.push_str(indent);
        src.push_str(l);
        src.push('\n');
    }
    src.push_str(tail);
    src
}

/// 7 constructs x 14 pairs in a fn body, and the two `!e` pairs at module scope too. Red before
/// TICKET-239: `T!E + T!E` typed `int!` in `if` / `match` / `??`; `T!E + !e` rejected in `if` /
/// `match` / `??` and in every construct at module scope; no rejection carried the note or named
/// `??`.
#[test]
fn join_grid() {
    let mut cells = Vec::new();
    for k in CONSTRUCTS {
        for p in PAIRS {
            let Some(body) = construct(k, p) else {
                continue;
            };
            let scopes: &[(&str, bool)] = if p.name.contains("!e") {
                &[("fn_body", true), ("module", false)]
            } else {
                &[("fn_body", true)]
            };
            for (scope, in_fn) in scopes {
                let name = format!("{k}/{}/{scope}", p.name);
                match verdict(k, p) {
                    Ok(ty) => {
                        let probe = leak(format!("cannot assign {ty} to variable of type bool"));
                        cells.push(main_only(
                            format!("{name}/type"),
                            join_program(&body, "zz: bool = x", *in_fn),
                            Expect::Rejects(probe),
                        ));
                        cells.push(main_only(
                            format!("{name}/run"),
                            join_program(&body, "print(\"ran\")", *in_fn),
                            Expect::Prints("ran".to_string()),
                        ));
                    }
                    Err(frags) => {
                        for frag in frags {
                            cells.push(main_only(
                                format!("{name}/rejects {frag}"),
                                join_program(&body, "print(\"ran\")", *in_fn),
                                Expect::Rejects(frag),
                            ));
                        }
                    }
                }
            }
        }
    }
    run_grid("expected-type-join", &cells, &[]);
}

// ===== grid III: `x?.m()` where `m` returns nothing =====

const VOID_C: &str = "struct C {\n    n: int\n    fn bump(self) {\n        self.n += 1\n    }\n}\n";

/// receiver x position, each cell RUN and read through the receiver printed after the call; then
/// the three value positions, where the call is a `()?`.
#[test]
fn void_chain_grid() {
    let positions: &[(&str, &str)] = &[
        ("module_statement", "c: C? = {R}\nc?.bump()\nprint(c)\n"),
        (
            "fn_body_statement",
            "fn main() {\n    c: C? = {R}\n    c?.bump()\n    print(c)\n}\nmain()\n",
        ),
        (
            "inline_fn_body",
            "fn poke(c: C?): c?.bump()\nc: C? = {R}\npoke(c)\nprint(c)\n",
        ),
        (
            "closure_body",
            "c: C? = {R}\nf := fn(): c?.bump()\nf()\nprint(c)\n",
        ),
        ("if_tail", "c: C? = {R}\nif true: c?.bump()\nprint(c)\n"),
        (
            "match_arm_tail",
            "c: C? = {R}\nmatch 1 {\n    1: c?.bump()\n    _ {}\n}\nprint(c)\n",
        ),
        (
            "for_body",
            "xs: List[C?] = [{R}]\nfor x in xs: x?.bump()\nprint(xs[0])\n",
        ),
    ];
    let mut cells = Vec::new();
    for (recv, printed) in [("?C(0)", "C(n=1)"), ("None", "None")] {
        for (pos, prog) in positions {
            cells.push(main_only(
                format!("{pos}/{recv}"),
                format!("{VOID_C}{}", prog.replace("{R}", recv)),
                Expect::Prints(printed.to_string()),
            ));
        }
    }
    for (recv, unit) in [("?C(0)", "()"), ("None", "None")] {
        for (value_use, printed) in [
            ("x := c?.bump()\nprint(x)", unit.to_string()),
            ("print(c?.bump())", unit.to_string()),
            ("xs := [c?.bump()]\nprint(xs)", format!("[{unit}]")),
        ] {
            cells.push(main_only(
                format!("value_position/{recv}/{value_use}"),
                format!("{VOID_C}c: C? = {recv}\n{value_use}\n"),
                Expect::Prints(printed),
            ));
        }
        cells.push(main_only(
            format!("value_position/{recv}/no unit"),
            format!("{VOID_C}c: C? = {recv}\nx: () = c?.bump()\n"),
            Expect::Rejects("cannot assign ()? to variable of type ()"),
        ));
    }
    run_grid("expected-type-void-chain", &cells, &[]);
}

// ===== grid IV: return shape x annotation x sibling argument form =====

/// The types the sibling grid writes: `int` under carriers, `List` and `Box`.
enum Ty {
    Int,
    Opt(Box<Ty>),
    Res(Box<Ty>),
    List(Box<Ty>),
    Bx(Box<Ty>),
}

fn opt(t: Ty) -> Ty {
    Ty::Opt(Box::new(t))
}
fn res(t: Ty) -> Ty {
    Ty::Res(Box::new(t))
}
fn list(t: Ty) -> Ty {
    Ty::List(Box::new(t))
}
fn bx(t: Ty) -> Ty {
    Ty::Bx(Box::new(t))
}

impl Ty {
    fn spell(&self) -> String {
        match self {
            Ty::Int => "int".to_string(),
            Ty::Opt(t) if matches!(**t, Ty::Res(_)) => format!("({})?", t.spell()),
            Ty::Opt(t) => format!("{}?", t.spell()),
            Ty::Res(t) => format!("{}!str", t.spell()),
            Ty::List(t) => format!("List[{}]", t.spell()),
            Ty::Bx(t) => format!("Box[{}]", t.spell()),
        }
    }

    fn tag(&self) -> String {
        match self {
            Ty::Int => "i".to_string(),
            Ty::Opt(t) => format!("o{}", t.tag()),
            Ty::Res(t) => format!("r{}", t.tag()),
            Ty::List(t) => format!("l{}", t.tag()),
            Ty::Bx(t) => format!("b{}", t.tag()),
        }
    }

    /// Append one `fn s_<tag>(x: <type>) -> str` per layer to `decls`, innermost first, and
    /// return the outermost name. Every layer is read BY PATTERN (`?v`, `!e`, `None`, `x[0]`,
    /// `x.v`, `x + 0`), so a missed or doubled wrap is a type error or a fault, not the same text.
    fn show(&self, decls: &mut String) -> String {
        let name = format!("s_{}", self.tag());
        let body = match self {
            Ty::Int => "    return \"{x + 0}\"\n".to_string(),
            Ty::Opt(t) => {
                let i = t.show(decls);
                format!(
                    "    match x {{\n        ?v {{\n            return \"some {{{i}(v)}}\"\n        }}\n        None {{\n            return \"none\"\n        }}\n    }}\n"
                )
            }
            Ty::Res(t) => {
                let i = t.show(decls);
                format!(
                    "    match x {{\n        ?v {{\n            return \"ok {{{i}(v)}}\"\n        }}\n        !e {{\n            return \"err {{e.upper()}}\"\n        }}\n    }}\n"
                )
            }
            Ty::List(t) => {
                let i = t.show(decls);
                format!("    return \"list {{{i}(x[0])}}\"\n")
            }
            Ty::Bx(t) => {
                let i = t.show(decls);
                format!("    return \"box {{{i}(x.v)}}\"\n")
            }
        };
        decls.push_str(&format!(
            "fn {name}(x: {}) -> str {{\n{body}}}\n",
            self.spell()
        ));
        name
    }
}

/// One sibling argument form: the generic fn's params, the call's arguments, the body that reads
/// a `T` named `e` out of them, and a statement the call needs first. The collection forms carry
/// a second `d: T` argument (`9`), the review's `find([1, 2], 2)` shape; it is also the value an
/// empty list leaves in `e`.
struct Form {
    name: &'static str,
    params: &'static str,
    args: &'static str,
    body: &'static str,
    prelude: &'static str,
}

const FROM_LIST: &str = "    e := d\n    if xs.len() > 0 {\n        e = xs[0]\n    }\n";
const FROM_X: &str = "    e := x\n";

const FORMS: &[Form] = &[
    Form {
        name: "identifier",
        params: "x: T",
        args: "n",
        body: FROM_X,
        prelude: "n := 7\n",
    },
    Form {
        name: "int_constant",
        params: "x: T",
        args: "7",
        body: FROM_X,
        prelude: "",
    },
    Form {
        name: "list_literal",
        params: "xs: List[T], d: T",
        args: "[7, 8], 9",
        body: FROM_LIST,
        prelude: "",
    },
    Form {
        name: "empty_list",
        params: "xs: List[T], d: T",
        args: "[], 9",
        body: FROM_LIST,
        prelude: "",
    },
    Form {
        name: "map_literal",
        params: "m: Map[str, T], d: T",
        args: "{\"k\": 7}, 9",
        body: "    e := d\n    for k in m.keys() {\n        e = m[k]\n    }\n",
        prelude: "",
    },
    Form {
        name: "comprehension",
        params: "xs: List[T], d: T",
        args: "[i + 6 for i in [1, 2]], 9",
        body: FROM_LIST,
        prelude: "",
    },
    Form {
        name: "call_result",
        params: "x: T",
        args: "one()",
        body: FROM_X,
        prelude: "",
    },
    Form {
        name: "struct_ctor",
        params: "b: Box[T]",
        args: "Box(7)",
        body: "    e := b.v\n",
        prelude: "",
    },
    Form {
        name: "closure",
        params: "x: T, f: fn(T) -> T",
        args: "6, fn(a): a + 1",
        body: "    e := f(x)\n",
        prelude: "",
    },
    Form {
        name: "none",
        params: "x: T",
        args: "None",
        body: FROM_X,
        prelude: "",
    },
    Form {
        name: "some",
        params: "x: T",
        args: "?7",
        body: FROM_X,
        prelude: "",
    },
];

/// One return shape under one annotation, with its four verdicts. `plain` covers the eight forms
/// that hand over a plain `int` (`{v}` is `7`, or `9` for the empty list). A `seeded` row's
/// annotation solves `T` as a carrier, so the elements of a list or map literal meet it and are
/// rejected there with the `?x` fix-it; its other plain forms are rejected at the binding.
struct SiblingRow {
    shape: &'static str,
    ann_name: &'static str,
    ret: &'static str,
    wrap: &'static str,
    ann: Ty,
    seeded: bool,
    plain: Out,
    closure: Out,
    none: Out,
    some: Out,
}

const PLUS_OPT: Out = Out::Rejects("cannot apply + to int? and int");
const PLUS_RES: Out = Out::Rejects("cannot apply + to int!str and int");

/// The four return shapes under `R`, `R?`, `R!str` (the carrier around the declared result) and
/// `R[T?]`, `R[T!str]` (the carrier inside it). For a bare `T` the inside pair is the around
/// pair, and `T?` with `T = int?` spells the same `int??` as `T??`, so 17 rows, not 20.
fn sibling_rows() -> Vec<SiblingRow> {
    let mut rows = vec![
        SiblingRow {
            shape: "bare",
            ann_name: "R",
            ret: "T",
            wrap: "e",
            ann: Ty::Int,
            seeded: false,
            plain: Out::Prints("{v}"),
            closure: Out::Prints("7"),
            none: Out::Rejects("cannot assign int? to variable of type int"),
            some: Out::Rejects("cannot assign int? to variable of type int"),
        },
        // The seed rows: `T` is solved from the arguments and the plain result is never wrapped
        // at the binding; the written `?7` runs.
        SiblingRow {
            shape: "bare",
            ann_name: "R?",
            ret: "T",
            wrap: "e",
            ann: opt(Ty::Int),
            seeded: false,
            plain: NO_WRAP,
            closure: NO_WRAP,
            none: Out::Prints("none"),
            some: Out::Prints("some 7"),
        },
        SiblingRow {
            shape: "bare",
            ann_name: "R!str",
            ret: "T",
            wrap: "e",
            ann: res(Ty::Int),
            seeded: false,
            plain: NO_WRAP,
            closure: NO_WRAP,
            none: Out::Rejects("to variable of type int!str"),
            some: Out::Prints("ok 7"),
        },
        SiblingRow {
            shape: "opt",
            ann_name: "R",
            ret: "T?",
            wrap: "?e",
            ann: opt(Ty::Int),
            seeded: false,
            plain: Out::Prints("some {v}"),
            closure: Out::Prints("some 7"),
            none: Out::Rejects("cannot assign int?? to variable of type int?"),
            some: Out::Rejects("cannot assign int?? to variable of type int?"),
        },
        SiblingRow {
            shape: "opt",
            ann_name: "R?",
            ret: "T?",
            wrap: "?e",
            ann: opt(opt(Ty::Int)),
            seeded: true,
            plain: Out::Rejects("cannot assign int? to variable of type int??"),
            closure: PLUS_OPT,
            none: Out::Prints("some none"),
            some: Out::Prints("some some 7"),
        },
        // An `int?` value does not wrap into `int?!str` at any slot, generic or not (main too).
        SiblingRow {
            shape: "opt",
            ann_name: "R!str",
            ret: "T?",
            wrap: "?e",
            ann: res(opt(Ty::Int)),
            seeded: false,
            plain: Out::Rejects("cannot assign int? to variable of type int?!str"),
            closure: Out::Rejects("cannot assign int? to variable of type int?!str"),
            none: Out::Rejects("to variable of type int?!str"),
            some: Out::Rejects("cannot assign int?? to variable of type int?!str"),
        },
        SiblingRow {
            shape: "opt",
            ann_name: "R[T!str]",
            ret: "T?",
            wrap: "?e",
            ann: opt(res(Ty::Int)),
            seeded: true,
            plain: Out::Rejects("cannot assign int? to variable of type (int!str)?"),
            closure: PLUS_RES,
            none: Out::Rejects("to variable of type (int!str)?"),
            some: Out::Prints("some ok 7"),
        },
    ];
    type Mk = fn(Ty) -> Ty;
    let outer: [(&'static str, &'static str, &'static str, Mk, &str, &str); 2] = [
        ("list", "List[T]", "[e]", list, "list", "List"),
        ("box", "Box[T]", "Box(e)", bx, "box", "Box"),
    ];
    for (shape, ret, wrap, mk, word, ty) in outer {
        let p = |s: String| Out::Prints(leak(s));
        let r = |s: String| Out::Rejects(leak(s));
        let mut row = |ann_name, ann, plain, closure, none, some| {
            rows.push(SiblingRow {
                shape,
                ann_name,
                ret,
                wrap,
                ann,
                seeded: matches!(ann_name, "R[T?]" | "R[T!str]"),
                plain,
                closure,
                none,
                some,
            })
        };
        row(
            "R",
            mk(Ty::Int),
            p(format!("{word} {{v}}")),
            p(format!("{word} 7")),
            r(format!(
                "cannot assign {ty}[int?] to variable of type {ty}[int]"
            )),
            r(format!(
                "cannot assign {ty}[int?] to variable of type {ty}[int]"
            )),
        );
        row(
            "R?",
            opt(mk(Ty::Int)),
            NO_WRAP,
            NO_WRAP,
            r(format!("to variable of type {ty}[int]?")),
            r(format!("to variable of type {ty}[int]?")),
        );
        row(
            "R!str",
            res(mk(Ty::Int)),
            NO_WRAP,
            NO_WRAP,
            r(format!("to variable of type {ty}[int]!str")),
            r(format!("to variable of type {ty}[int]!str")),
        );
        // The written `T` is the carrier, so every argument owns a carrier slot and a plain one is
        // never wrapped; the closure's parameter is the carrier too.
        row(
            "R[T?]",
            mk(opt(Ty::Int)),
            r(format!(
                "cannot assign {ty}[int] to variable of type {ty}[int?]"
            )),
            PLUS_OPT,
            p(format!("{word} none")),
            p(format!("{word} some 7")),
        );
        row(
            "R[T!str]",
            mk(res(Ty::Int)),
            r(format!(
                "cannot assign {ty}[int] to variable of type {ty}[int!str]"
            )),
            PLUS_RES,
            r(format!("to variable of type {ty}[int!str]")),
            p(format!("{word} ok 7")),
        );
    }
    rows
}

fn sibling_program(row: &SiblingRow, form: &Form) -> String {
    let mut src = "struct Box[T] {\n    v: T\n}\nfn one() -> int {\n    return 7\n}\n".to_string();
    let show = row.ann.show(&mut src);
    src.push_str(&format!(
        "fn f[T]({}) -> {} {{\n{}    return {}\n}}\n{}r: {} = f({})\nprint({show}(r))\n",
        form.params,
        row.ret,
        form.body,
        row.wrap,
        form.prelude,
        row.ann.spell(),
        form.args,
    ));
    src
}

/// A generic call under an annotation: whatever form the argument beside the `T` takes, `T` is
/// solved from the arguments and a plain result is never wrapped at the binding. 17 rows x 11
/// forms. Every cell main `959cbaf1` accepts prints the same value here, except a plain value at
/// a carrier slot, now rejected; the others are measured on the branch.
/// Red before the seed rule in the `bare/R?` and `bare/R!str` rows at `list_literal`,
/// `map_literal` and `comprehension`: the seed was substituted into `List[T]` and owned the
/// elements (`argument to 'f' has type int, expected int?`).
#[test]
fn sibling_form_grid() {
    let rows = sibling_rows();
    let mut cells = Vec::new();
    for row in &rows {
        for form in FORMS {
            let out = match form.name {
                "closure" => &row.closure,
                "none" => &row.none,
                "some" => &row.some,
                "list_literal" | "map_literal" | "comprehension" if row.seeded => &NO_WRAP,
                _ => &row.plain,
            };
            let v = if form.name == "empty_list" { "9" } else { "7" };
            let expect = match out {
                Out::Prints(s) => Expect::Prints(s.replace("{v}", v)),
                Out::Rejects(f) => Expect::Rejects(f),
            };
            cells.push(main_only(
                format!("{}/{}/{}", row.shape, row.ann_name, form.name),
                sibling_program(row, form),
                expect,
            ));
        }
    }
    assert_eq!(cells.len(), 17 * 11);
    run_grid("expected-type-sibling", &cells, &[]);
}

// ===== grid V: one-field generic struct and the task boxes x constructor position =====

/// The user struct is the twin: a box must give each row the verdict the struct gives.
const BOXES: &[(&str, &str)] = &[
    (
        "struct",
        "struct H[T] {\n    v: T\n    fn get(self) -> T {\n        return self.v\n    }\n}\n",
    ),
    ("Shared", ""),
    ("RwShared", ""),
    ("Atomic", ""),
];

/// The declarations a row may use, each added only to the rows that name it.
const BOX_DECLS: &[(&str, &str)] = &[
    (
        "E1(",
        "struct E1(Error) {\n    m: str\n    fn error(self) -> str {\n        return self.m\n    }\n}\n",
    ),
    ("W(", "struct W {\n    h: H[Error]\n}\n"),
    ("D(", "struct D {\n    h: H[Error] = H(E1(\"a\"))\n}\n"),
    (
        "take(",
        "fn take(h: H[Error]) -> str {\n    return h.get().error()\n}\n",
    ),
    ("mk(", "fn mk() -> H[Error] {\n    return H(E1(\"a\"))\n}\n"),
    ("wrap(", "fn wrap[T](v: T) -> H[T] {\n    return H(v)\n}\n"),
];

/// (position, statements, verdict). `H` is the constructor's name, in the message too.
const BOX_ROWS: &[(&str, &str, Out)] = &[
    (
        "let",
        "x: H[Error] = H(E1(\"a\"))\nprint(take(x))",
        Out::Prints("a"),
    ),
    (
        "let_list",
        "x: H[List[Error]] = H([E1(\"a\")])\nprint(x.get()[0].error())",
        Out::Prints("a"),
    ),
    (
        "let_optional_element",
        "x: H[Error?] = H(?E1(\"a\"))\ne := x.get()\nmatch e {\n    ?v {\n        print(v.error())\n    }\n    None {\n        print(\"none\")\n    }\n}",
        Out::Prints("a"),
    ),
    (
        "optional_box",
        "x: H[Error]? = ?H(E1(\"a\"))\nmatch x {\n    ?h {\n        print(take(h))\n    }\n    None {\n        print(\"none\")\n    }\n}",
        Out::Prints("a"),
    ),
    (
        "list_literal",
        "xs: List[H[Error]] = [H(E1(\"a\"))]\nprint(take(xs[0]))",
        Out::Prints("a"),
    ),
    ("fn_arg", "print(take(H(E1(\"a\"))))", Out::Prints("a")),
    ("return", "print(take(mk()))", Out::Prints("a")),
    (
        "struct_field",
        "w := W(H(E1(\"a\")))\nprint(take(w.h))",
        Out::Prints("a"),
    ),
    ("field_default", "print(take(D().h))", Out::Prints("a")),
    (
        "reassign",
        "x := H[Error](E1(\"b\"))\nx = H(E1(\"a\"))\nprint(take(x))",
        Out::Prints("a"),
    ),
    (
        "closure",
        "x: H[fn(int) -> int] = H(fn(a): a + 1)\nf := x.get()\nprint(f(4))",
        Out::Prints("5"),
    ),
    (
        "nested_box",
        "x: H[H[Error]] = H(H(E1(\"a\")))\nprint(take(x.get()))",
        Out::Prints("a"),
    ),
    (
        "empty_list",
        "x: H[List[int]] = H([])\nprint(x.get().len())",
        Out::Prints("0"),
    ),
    (
        "none",
        "x: H[int?] = H(None)\nprint(x.get() ?? 3)",
        Out::Prints("3"),
    ),
    (
        "type_args",
        "x := H[Error](E1(\"a\"))\nprint(take(x))",
        Out::Prints("a"),
    ),
    ("in_generic_fn", "print(wrap(7).get())", Out::Prints("7")),
    ("no_slot", "x := H(5)\nprint(x.get() + 1)", Out::Prints("6")),
    (
        "protocol_slot",
        "x: Any = H(5)\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "wrong_type",
        "x: H[str] = H(5)",
        Out::Rejects("cannot assign H[int] to variable of type H[str]"),
    ),
    (
        "int_into_float",
        "x: H[float] = H(5)",
        Out::Rejects("write 1.0 (or x.to_float())"),
    ),
    (
        "plain_into_optional",
        "x: H[int?] = H(5)",
        Out::Rejects("cannot assign H[int] to variable of type H[int?]"),
    ),
    (
        "written_args_are_invariant",
        "x: H[Error] = H[E1](E1(\"a\"))",
        Out::Rejects("cannot assign H[E1] to variable of type H[Error]"),
    ),
    (
        "value_is_no_retype",
        "zs := [E1(\"a\")]\nx: H[List[Error]] = H(zs)",
        Out::Rejects("cannot assign H[List[E1]] to variable of type H[List[Error]]"),
    ),
    (
        "type_args_wrong_value",
        "x := H[str](0)",
        Out::Rejects("argument to 'H' has type int, expected str"),
    ),
    (
        "type_args_count",
        "x := H[int, str](0)",
        Out::Rejects("'H' expects 1 type argument(s), found 2"),
    ),
    ("no_argument", "x := H[int]()", Out::Rejects("argument")),
    (
        "two_arguments",
        "x := H(1, 2)",
        Out::Rejects("'H' expects 1 argument(s), got 2"),
    ),
    (
        "unknown_name",
        "x: H[Error] = H(nope)",
        Out::Rejects("unknown name 'nope'"),
    ),
];

/// Red before the boxes were solved as a generic call: the 12 rows from `let` to `nested_box` and
/// the 2 `type_args_*` rejections, for each of the 3 boxes.
#[test]
fn box_ctor_grid() {
    let mut cells = Vec::new();
    for (kind, decl) in BOXES {
        for (name, stmt, out) in BOX_ROWS {
            let spell = |s: &str| {
                if decl.is_empty() {
                    let s = s.replace("H[", &format!("{kind}["));
                    let s = s.replace("H(", &format!("{kind}("));
                    s.replace("'H'", &format!("'{kind}'"))
                } else {
                    s.to_string()
                }
            };
            let mut src = String::new();
            if decl.is_empty() {
                src.push_str(&format!("import {kind} from std.concurrency\n"));
            }
            let mut body = format!("{stmt}\n");
            // Last first: a declaration may use an earlier one.
            for (key, text) in BOX_DECLS.iter().rev() {
                if body.contains(key) {
                    body.insert_str(0, text);
                }
            }
            if *kind == "Atomic" {
                src.push_str("import StructuralEq from std.concurrency\n");
                body = body.replace("[T](", "[T: StructuralEq](");
                body = body.replace(".get()", ".load()");
            }
            src.push_str(decl);
            src.push_str(&spell(&body));
            let expect = match out {
                Out::Prints(p) => Expect::Prints(p.to_string()),
                Out::Rejects(f) => Expect::Rejects(leak(spell(f))),
            };
            cells.push(main_only(format!("{kind}/{name}"), src, expect));
        }
    }
    assert_eq!(cells.len(), 4 * 28);
    run_grid("box-ctor", &cells, &[]);
}

// ===== grid VI: argument shape x spelling of a generic call =====

/// (type params, parameter types) of the callee shapes. Shape `i` is `struct S{i}`, `fn g{i}`,
/// `enum N{i}` and the static `Z{i}.mk`, each over the same parameters.
const SHAPES: &[(&str, &[&str])] = &[
    ("T, U", &["T", "fn(T) -> U"]),
    ("U", &["fn(int) -> U", "fn(int) -> U"]),
    ("U", &["fn() -> U", "fn(U) -> U"]),
    ("U, T", &["fn(T) -> U", "T"]),
    ("U", &["U", "fn(int) -> U"]),
    ("T", &["T", "T"]),
    ("T", &["List[T]", "fn(T) -> bool"]),
    ("T", &["List[T]", "fn(T, T) -> bool"]),
];

/// (shape, arguments, verdict): `Ok(targs)` is the solved `R[targs]`, `Err` a rejection.
type FormRow = (usize, &'static str, Result<&'static str, &'static str>);
const FORM_ROWS: &[FormRow] = &[
    (0, "1, fn(x): x * 2", Ok("int, int")),
    (0, "1, fn(x): [x]", Ok("int, List[int]")),
    (0, "1, ident", Ok("int, int")),
    (0, "1, fn(x): ident(x)", Ok("int, int")),
    (0, "1, fn(x): nope", Err("unknown name 'nope'")),
    (0, "1", Err("expects 2 argument(s), got 1")),
    (
        1,
        "fn(x): x * 2, fn(x): \"{x}\"",
        Err("returns int, expected str"),
    ),
    (1, "fn(x): x, ident", Ok("int")),
    (1, "fn(x): [], fn(x): [x]", Ok("List[int]")),
    (2, "fn(): 5, fn(x): x + 1", Ok("int")),
    (2, "fn(): 5, fn(x): \"a\"", Err("returns str, expected int")),
    (3, "fn(x): x + 1, 1", Ok("int, int")),
    (3, "ident, 1", Ok("int, int")),
    (4, "\"a\", fn(x): x", Err("returns int, expected str")),
    (
        4,
        "2.5, fn(x): x",
        Err("returns int, expected float \u{2014} write 1.0 (or x.to_float())"),
    ),
    (4, "5, ident", Ok("int")),
    (5, "1, \"a\"", Err("has type str, expected int")),
    (5, "[], [1]", Ok("List[int]")),
    (5, "None, ?1", Ok("int?")),
    (6, "[1], fn(a): true", Ok("int")),
    (
        6,
        "[], fn(a): true",
        Err("cannot infer the type arguments of `a`"),
    ),
    (
        7,
        "[], fn(a, b): a < b",
        Err("write the type arguments or annotate the closure parameters"),
    ),
];

fn shape_decls() -> String {
    let mut src = "fn ident[A](a: A) -> A {\n    return a\n}\n".to_string();
    for (i, (tps, params)) in SHAPES.iter().enumerate() {
        let list = |f: &dyn Fn(usize, &str) -> String, sep: &str| {
            let v: Vec<String> = params.iter().enumerate().map(|(j, p)| f(j, p)).collect();
            v.join(sep)
        };
        let fields = list(&|j, p| format!("    a{j}: {p}\n"), "");
        let decl = list(&|j, p| format!("a{j}: {p}"), ", ");
        let pass = list(&|j, _| format!("a{j}"), ", ");
        let payload = list(&|_, p| p.to_string(), ", ");
        src.push_str(&format!(
            "struct S{i}[{tps}] {{\n{fields}}}\nfn g{i}[{tps}]({decl}) -> S{i}[{tps}] {{\n    return S{i}[{tps}]({pass})\n}}\nenum N{i}[{tps}] {{\n    V({payload})\n}}\nstruct Z{i}[{tps}] {{\n    z: int\n    fn mk({decl}) -> S{i}[{tps}] {{\n        return S{i}[{tps}]({pass})\n    }}\n}}\n"
        ));
    }
    src
}

/// Red before the five spellings shared one solver: `m.` constructor, enum variant and static
/// method in the 6 rows whose `U` only a closure body gives, and in the 5 rows where a closure
/// returns another type than the solved one. Two such closures were accepted (`N1.V(fn(x): x * 2,
/// fn(x): "{x}")` was an `N1[str]`). The unsolved row was an `S6[T]`, the callee's own `T`, in all
/// five.
#[test]
fn call_form_grid() {
    let mut cells = Vec::new();
    for (shape, args, want) in FORM_ROWS {
        let i = shape;
        for (form, head, made) in [
            ("fn", format!("g{i}"), "S"),
            ("ctor", format!("S{i}"), "S"),
            ("module_ctor", format!("m.S{i}"), "S"),
            ("variant", format!("N{i}.V"), "N"),
            ("static", format!("Z{i}.mk"), "S"),
        ] {
            let use_it = format!("a := {head}({args})\nzz: bool = a\n");
            let files = if form == "module_ctor" {
                vec![
                    ("m.chz".to_string(), shape_decls()),
                    (
                        "main.chz".to_string(),
                        format!("import m\nimport ident from m\n{use_it}"),
                    ),
                ]
            } else {
                vec![("main.chz".to_string(), format!("{}{use_it}", shape_decls()))]
            };
            let frag = match want {
                Ok(t) => format!("cannot assign {made}{i}[{t}] to variable of type bool"),
                Err(e) => e.to_string(),
            };
            cells.push(Cell {
                name: format!("{form}/{shape}/{args}"),
                files,
                expect: Expect::Rejects(leak(frag)),
            });
        }
    }
    assert_eq!(cells.len(), 22 * 5);
    run_grid("call-form", &cells, &[]);
}

// ===== grid VII: what is inside a type, per type constructor =====

const PROTO: &str = "protocol P[T] {\n    fn get(self) -> T\n}\nstruct S(P[int]) {\n    v: int\n    fn get(self) -> int {\n        return self.v\n    }\n}\n";

/// (constructor, its spelling over `%`, a value that holds an `S`, does a value fit another slot
/// without a copy). `Channel()` has no value to read, so its literal is typed.
const HEADS: &[(&str, &str, &str, bool)] = &[
    ("List", "List[%]", "[S(1)]", false),
    ("Map", "Map[str, %]", "{\"k\": S(1)}", false),
    ("Option", "%?", "?S(1)", true),
    ("Tuple", "(%, int)", "(S(1), 1)", true),
    ("Channel", "Channel[%]", "Channel[S](1)", false),
    ("Shared", "Shared[%]", "Shared(S(1))", false),
    ("RwShared", "RwShared[%]", "RwShared(S(1))", false),
    ("Atomic", "Atomic[%]", "Atomic(S(1))", false),
];

/// A generic call reads `T` of a slot that holds `P[T]` from what the argument holds, whatever type
/// constructor is around it. Red before `Ty::children`: the 4 handle types, whose rejection showed
/// the callee's own `T`, and whose constructor at the slot was refused.
#[test]
fn type_children_grid() {
    let mut cells = Vec::new();
    for (head, ty, val, copies) in HEADS {
        let of = |t: &str| ty.replace('%', t);
        let import = if ["Shared", "RwShared", "Atomic"].contains(head) {
            format!("import {head} from std.concurrency\n")
        } else {
            String::new()
        };
        let callee = format!("fn f[T](p: {}) {{\n    print(\"ok\")\n}}\n", of("P[T]"));
        let ok = || Expect::Prints("ok".to_string());
        let refused = |pre: &str| {
            Expect::Rejects(leak(format!(
                "has type {pre}{}, expected {pre}{}",
                of("S"),
                of("P[int]")
            )))
        };
        // A typed `Channel[S](1)` is no literal of another element type.
        let literal = if *head == "Channel" {
            refused("")
        } else {
            ok()
        };
        let rows = [
            ("literal", format!("f({val})\n"), literal),
            (
                "variable",
                format!("x := {val}\nf(x)\n"),
                if *copies { ok() } else { refused("") },
            ),
            (
                "fn_result",
                format!(
                    "fn g[T](p: fn() -> {}) {{\n    print(\"ok\")\n}}\nfn mk() -> {} {{\n    return {val}\n}}\ng(mk)\n",
                    of("P[T]"),
                    of("S")
                ),
                if *copies { ok() } else { refused("fn() -> ") },
            ),
        ];
        for (name, body, expect) in rows {
            cells.push(main_only(
                format!("{head}/{name}"),
                format!("{import}{PROTO}{callee}{body}"),
                expect,
            ));
        }
    }
    // A slot that still holds the callee's `T` is no expected type, inside a handle too.
    cells.push(main_only(
        "Channel/open_slot".to_string(),
        "fn h[T](c: Channel[T], v: T) -> T {\n    return v\n}\nprint(h(Channel(), 3))\n"
            .to_string(),
        Expect::Rejects("Channel() needs an element type"),
    ));
    assert_eq!(cells.len(), 8 * 3 + 1);
    run_grid("type-children", &cells, &[]);
}

// ===== grid VIII: a type that holds the enclosing item's own type parameter =====

const OWN_PRE: &str = r#"import Shared from std.concurrency
struct E1(Error) {
    m: str
    fn error(self) -> str {
        return self.m
    }
}
struct Er[T](Error) {
    h: T
    fn error(self) -> str {
        return "e"
    }
}
struct Pair[A, B] {
    a: A
    b: B
}
enum Ei[A, B] {
    L(A)
    R(B)
}
protocol Z {
    fn z() -> Self
}
struct Bx[T](Z) {
    v: List[T]
    fn z() -> Bx[T] {
        return Bx([])
    }
}
fn mkp[A, B](a: A, b: B) -> Pair[A, B] {
    return Pair(a, b)
}
fn made[S: Z](a: S) -> S {
    return S.z()
}
fn call[T](f: fn() -> T) -> T {
    return f()
}
"#;

/// (place, what `f[T](c: H)` returns, its body, what `f(..)` prints).
const OWN_ROWS: &[(&str, &str, &str, &str)] = &[
    (
        "widen_ctor",
        "str",
        "p: Pair[Error, {H}] = Pair(E1(\"a\"), c)\n    return p.a.error()",
        "a",
    ),
    (
        "widen_fn",
        "str",
        "p: Pair[Error, {H}] = mkp(E1(\"a\"), c)\n    return p.a.error()",
        "a",
    ),
    (
        "widen_variant",
        "bool",
        "p: Ei[Error, {H}] = Ei.L(E1(\"a\"))\n    return match p {\n        Ei.L(e): e.error() == \"a\"\n        Ei.R(_): false\n    }",
        "true",
    ),
    (
        "closure_result",
        "str",
        "g: fn() -> Pair[Error, {H}] = fn(): Pair(E1(\"a\"), c)\n    return g().a.error()",
        "a",
    ),
    (
        "if_branches",
        "str",
        "x: Pair[Error, {H}] = if true: Pair(E1(\"a\"), c) else: Pair(E1(\"b\"), c)\n    return x.a.error()",
        "a",
    ),
    (
        "present_payload",
        "str",
        "x: Pair[Error, {H}]? = ?Pair(E1(\"a\"), c)\n    return match x {\n        ?p: p.a.error()\n        None: \"none\"\n    }",
        "a",
    ),
    (
        "list_element",
        "str",
        "x: List[Pair[Error, {H}]] = [Pair(E1(\"a\"), c)]\n    return x[0].a.error()",
        "a",
    ),
    (
        "none_sibling",
        "int",
        "x := [None, ?c]\n    return x.len()",
        "2",
    ),
    (
        "static_witness",
        "int",
        "x := made(Bx([c]))\n    return x.v.len()",
        "0",
    ),
    (
        "bare_return",
        "!Er[{H}]",
        "if true {\n        return\n    }\n    return !Er(c)",
        "()",
    ),
    (
        "end_of_fn",
        "!Er[{H}]",
        "if false {\n        return !Er(c)\n    }",
        "()",
    ),
    (
        "callee_with_the_same_name",
        "int",
        "return call(fn(): 5)",
        "5",
    ),
];

/// The enclosing fn's own `T` is a type in its body, so `Pair[Error, T]` is as known there as
/// `Pair[Error, int]`: every place that reads a declared type accepts it, bare or inside a handle.
/// Red before `known_here`: every row but the last.
#[test]
fn enclosing_param_grid() {
    let mut cells = Vec::new();
    for (hold, value) in [("T", "1"), ("List[T]", "[1]"), ("Shared[T]", "Shared(1)")] {
        for (name, ret, body, out) in OWN_ROWS {
            let def =
                format!("fn f[T](c: {{H}}) -> {ret} {{\n    {body}\n}}\n").replace("{H}", hold);
            cells.push(main_only(
                format!("{hold}/{name}"),
                format!("{OWN_PRE}{def}print(f({value}))\n"),
                Expect::Prints(out.to_string()),
            ));
        }
    }
    assert_eq!(cells.len(), 3 * 12);
    run_grid("enclosing-param", &cells, &[]);
}

// ===== grid IX: a literal at a protocol that its type lists =====

const LIT_PRE: &str = "import Iterable, Iterator from std.iter\nimport Contains, Index, IndexSet, Slice from std.ops\nimport Collection from std.collections\nimport Comparable, Hashable from std.cmp\nstruct E1(Error) {\n    m: str\n    fn error(self) -> str {\n        return self.m\n    }\n}\nstruct E2(Error) {\n    n: int\n    fn error(self) -> str {\n        return \"two\"\n    }\n}\nprotocol Tag(Hashable) {\n    fn tag(self) -> str\n}\nstruct K1(Tag, Hashable) {\n    n: int\n    fn tag(self) -> str {\n        return \"k\"\n    }\n    fn hash(self) -> int {\n        return self.n\n    }\n    fn eq(self, o: K1) -> bool {\n        return self.n == o.n\n    }\n}\nfn gi[T](xs: Iterable[T]) -> List[T] {\n    return [x for x in xs]\n}\nstruct Bx[T] {\n    v: List[T]\n    fn from(xs: Iterable[T]) -> Bx[T] {\n        return Bx([x for x in xs])\n    }\n}\nstruct Bag[T](Iterable[T]) {\n    v: List[T]\n    fn iter(self) -> Iterator[T] {\n        return self.v.iter()\n    }\n}\nfn first_or[T, S: Iterable[T]](xs: S, d: T) -> (T, int) {\n    for x in xs {\n        return (x, 1)\n    }\n    return (d, 0)\n}\nfn thunk[T, S: Iterable[T]](xs: S, d: T) -> fn() -> T {\n    return fn(): d\n}\nfn ends[T: Comparable, S: Iterable[T]](xs: S) -> (T, T) {\n    ys := [x for x in xs]\n    return (ys[0], ys[-1])\n}\nfn own[T, S: Iterable[T]](xs: S, d: T) -> List[T] {\n    return List.from_iter(xs) + [d]\n}\nfn two[S: Iterable[Error]](a: S, b: S) -> int {\n    return cnt(a) + cnt(b)\n}\nfn pair[T, S: Iterable[T]](a: S, b: S) -> List[T] {\n    return List.from_iter(a) + List.from_iter(b)\n}\nfn has[S: Contains[str] + IndexSet[str, Error]](m: S) -> bool {\n    return \"k\" in m\n}\nfn one[S: Iterable[Error]](xs: S) -> E1 {\n    return E1(\"r\")\n}\nfn cnt[S: Iterable[Error]](xs: S) -> int {\n    return [e.error() for e in xs].len()\n}\nfn gen() -> Iterator[E1] {\n    yield E1(\"a\")\n}\n";

const LIT_ROWS: &[(&str, &str, Out)] = &[
    (
        "list/Iterable",
        "x: Iterable[Error] = [E1(\"a\")]\nfor e in x {\n    print(e.error())\n}",
        Out::Prints("a"),
    ),
    (
        "list/Iterable_mixed",
        "x: Iterable[Error] = [E1(\"a\"), E2(1)]\nprint([e.error() for e in x])",
        Out::Prints("['a', 'two']"),
    ),
    (
        "list/Contains",
        "x: Contains[Error] = [E1(\"a\")]\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "list/Collection",
        "x: Collection[Error] = [E1(\"a\")]\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "list/Index",
        "x: Index[int, Error] = [E1(\"a\")]\nprint(x[0].error())",
        Out::Prints("a"),
    ),
    (
        "list/IndexSet",
        "x: IndexSet[int, Error] = [E1(\"a\")]\nx[0] = E2(1)\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "list/Slice",
        "x: Slice[List[Error]] = [E1(\"a\")]\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "list/Iterable_optional",
        "x: Iterable[Error]? = ?[E1(\"a\")]\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "list/nested",
        "x: Iterable[List[Error]] = [[E1(\"a\")]]\nfor e in x {\n    print(e[0].error())\n}",
        Out::Prints("a"),
    ),
    (
        "list/same_element",
        "x: Iterable[E1] = [E1(\"a\")]\nfor e in x {\n    print(e.m)\n}",
        Out::Prints("a"),
    ),
    (
        "list/empty",
        "x: Iterable[Error] = []\nprint([e.error() for e in x].len())",
        Out::Prints("0"),
    ),
    (
        "list/comprehension",
        "x: Iterable[Error] = [E1(\"{i}\") for i in 0..2]\nprint([e.error() for e in x])",
        Out::Prints("['0', '1']"),
    ),
    (
        "list/closure_element",
        "x: Iterable[fn(int) -> int] = [fn(a): a + 1]\nfor f in x {\n    print(f(1))\n}",
        Out::Prints("2"),
    ),
    (
        "list/no_argument_protocol",
        "x: Any = [1]\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "list/other_key",
        "x: Index[str, Error] = [E1(\"a\")]",
        Out::Rejects("cannot assign List[E1] to variable of type Index[str, Error]"),
    ),
    (
        "list/wrong_element",
        "x: Iterable[str] = [1]",
        Out::Rejects("list element: expected str, found int"),
    ),
    (
        "list/int_into_float",
        "x: Iterable[float] = [1]",
        Out::Rejects("write 1.0 (or x.to_float())"),
    ),
    (
        "list/variable",
        "ys := [E1(\"a\")]\nx: Iterable[Error] = ys",
        Out::Rejects("cannot assign List[E1] to variable of type Iterable[Error]"),
    ),
    (
        "set/Iterable",
        "x: Iterable[Tag] = {K1(1)}\nfor e in x {\n    print(e.tag())\n}",
        Out::Prints("k"),
    ),
    (
        "set/Contains",
        "x: Contains[Tag] = {K1(1)}\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "set/twin",
        "x: Set[Tag] = {K1(1)}\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "map/Index",
        "x: Index[str, Error] = {\"k\": E1(\"a\")}\nprint(x[\"k\"].error())",
        Out::Prints("a"),
    ),
    (
        "map/IndexSet",
        "x: IndexSet[str, Error] = {\"k\": E1(\"a\")}\nx[\"j\"] = E2(1)\nprint(\"ok\")",
        Out::Prints("ok"),
    ),
    (
        "map/Iterable",
        "x: Iterable[(str, Error)] = {\"k\": E1(\"a\")}\nfor k, v in x {\n    print(k, v.error())\n}",
        Out::Prints("k a"),
    ),
    (
        "map/Contains_key_only",
        "x: Contains[str] = {\"k\": 1}\nprint(\"k\" in x)",
        Out::Prints("true"),
    ),
    (
        "call/from_iter",
        "x: List[Error] = List.from_iter([E1(\"a\")])\nprint(x[0].error())",
        Out::Prints("a"),
    ),
    (
        "call/map_from_iter",
        "x: Map[str, Error] = Map.from_iter([(\"k\", E1(\"a\"))])\nprint(x[\"k\"].error())",
        Out::Prints("a"),
    ),
    (
        "call/type_args",
        "x := List[Error].from_iter([E1(\"a\"), E2(1)])\nprint(x[1].error())",
        Out::Prints("two"),
    ),
    (
        "call/user_fn",
        "x: List[Error] = gi([E1(\"a\")])\nprint(x[0].error())",
        Out::Prints("a"),
    ),
    (
        "call/user_static",
        "x: Bx[Error] = Bx.from([E1(\"a\")])\nprint(x.v[0].error())",
        Out::Prints("a"),
    ),
    (
        "call/no_annotation",
        "x := gi([1, 2])\nprint(x[0] + 1)",
        Out::Prints("2"),
    ),
    (
        "call/variable",
        "ys := [E1(\"a\")]\nx: List[Error] = gi(ys)",
        Out::Rejects("cannot assign List[E1] to variable of type List[Error]"),
    ),
    (
        "bound/literal",
        "print(cnt([E1(\"a\"), E2(1)]))",
        Out::Prints("2"),
    ),
    (
        "bound/comprehension",
        "print(cnt([E1(\"{i}\") for i in 0..3]))",
        Out::Prints("3"),
    ),
    (
        "bound/set_wrong_element",
        "x: List[str] = List.from_iter({1})",
        Out::Rejects("cannot assign List[int] to variable of type List[str]"),
    ),
    (
        "bound/sibling_gives_T",
        "x: List[Error] = own([E1(\"a\")], E1(\"b\"))\nprint(x.len())",
        Out::Prints("2"),
    ),
    (
        "bound/nested_list",
        "x: List[List[Error]] = List.from_iter([[E1(\"a\")]])\nprint(x[0][0].error())",
        Out::Prints("a"),
    ),
    (
        "bound/tuple_result",
        "x: (Error, int) = first_or([E1(\"a\")], E1(\"b\"))\nprint(x.0.error(), x.1)",
        Out::Prints("a 1"),
    ),
    (
        "bound/fn_result",
        "x: fn() -> Any = thunk([1, 2], 3)\nprint(x())",
        Out::Prints("3"),
    ),
    (
        "bound/T_keeps_its_own_bound",
        "x: (Any, Any) = ends([1, 2])\nprint(x)",
        Out::Prints("(1, 2)"),
    ),
    (
        "bound/two_literals",
        "print(two([E1(\"a\")], [E2(1)]))",
        Out::Prints("2"),
    ),
    (
        "bound/two_literals_annotated",
        "x: List[Error] = pair([E1(\"a\")], [E1(\"b\")])\nprint(x.len())",
        Out::Prints("2"),
    ),
    (
        "bound/second_bound_decides",
        "print(has({\"k\": E1(\"a\")}))",
        Out::Prints("true"),
    ),
    (
        "bound/written_S_stays",
        "print(cnt[List[E1]]([E1(\"a\")]))",
        Out::Rejects("type List[E1] does not satisfy Iterable"),
    ),
    (
        "map/key_not_hashable",
        "x: IndexSet[Any, int] = {1: 2}",
        Out::Rejects("cannot assign Map[int, int] to variable of type IndexSet[Any, int]"),
    ),
    (
        "set/element_not_hashable",
        "x: Iterable[Any] = {1, 2}",
        Out::Rejects("cannot assign Set[int] to variable of type Iterable[Any]"),
    ),
    (
        "bound/variable",
        "ys := [E1(\"a\")]\nprint(cnt(ys))",
        Out::Rejects("type List[E1] does not satisfy Iterable"),
    ),
    (
        "list/Iterable_Any",
        "x: Iterable[Any] = [1, \"a\"]\nfor e in x {\n    print(e)\n}",
        Out::Prints("1\na"),
    ),
    (
        "list/Any_keeps_its_type",
        "x: Any = [1, \"a\"]",
        Out::Rejects("list elements differ: int vs str"),
    ),
    (
        "list/Iterator",
        "x: Iterator[Error] = [E1(\"a\")]",
        Out::Rejects("cannot assign List[E1] to variable of type Iterator[Error]"),
    ),
    (
        "list/iter_call",
        "x: Iterator[Error] = [E1(\"a\")].iter()",
        Out::Rejects("cannot assign Iterator[E1] to variable of type Iterator[Error]"),
    ),
    (
        "generator",
        "x: Iterator[Error] = gen()",
        Out::Rejects("cannot assign Iterator[E1] to variable of type Iterator[Error]"),
    ),
    (
        "user_struct",
        "x: Iterable[Error] = Bag([E1(\"a\")])",
        Out::Rejects("cannot assign Bag[E1] to variable of type Iterable[Error]"),
    ),
    (
        "call/fn_type_args",
        "x := gi[Error]([E1(\"a\"), E2(1)])\nprint(x[1].error())",
        Out::Prints("two"),
    ),
];

/// A literal takes its element type from the protocol of its slot, read through the listing of the
/// literal's own type (`List[T]` lists `Iterable[T]`). A variable has its type already: Go refuses a
/// `[]E1` at `[]error` and Rust a `Vec<Box<E1>>` at `Item = Box<dyn Error>`.
#[test]
fn literal_at_protocol_grid() {
    // One read per level: two would make 2^40 of them, and the cell would not end.
    let nest = |leaf: &str| format!("print({}{leaf}{}.m)\n", "one([".repeat(40), "])".repeat(40));
    let mut cells: Vec<Cell> = LIT_ROWS
        .iter()
        .map(|(name, stmt, out)| {
            let expect = match out {
                Out::Prints(p) => Expect::Prints(p.to_string()),
                Out::Rejects(f) => Expect::Rejects(f),
            };
            main_only(name.to_string(), format!("{LIT_PRE}{stmt}\n"), expect)
        })
        .collect();
    cells.push(main_only(
        "bound/deep_nest".to_string(),
        format!("{LIT_PRE}{}", nest("E1(\"a\")")),
        Expect::Prints("r".to_string()),
    ));
    cells.push(main_only(
        "bound/deep_nest_wrong_leaf".to_string(),
        format!("{LIT_PRE}{}", nest("1")),
        Expect::Rejects("iterator element type int does not match"),
    ));
    assert_eq!(cells.len(), 56);
    run_grid("literal-at-protocol", &cells, &[]);
}

// ===== grid X: the right side of `??` =====

const COALESCE_PRE: &str = r#"import Iterable from std.iter
struct E1(Error) {
    m: str
    fn error(self) -> str {
        return self.m
    }
}
struct E2(Error) {
    n: int
    fn error(self) -> str {
        return "two"
    }
}
struct Pair[A, B] {
    a: A
    b: B
}
enum Ei[A, B] {
    L(A)
    R(B)
}
fn mkp[A, B](a: A, b: B) -> Pair[A, B] {
    return Pair(a, b)
}
"#;

/// (row, the left side's `T`, the statements over `o`, a `T?` or a `T!str` with no value, verdict).
const COALESCE_ROWS: &[(&str, &str, &str, Out)] = &[
    (
        "ctor",
        "Pair[Error, int]",
        r#"print((o ?? Pair(E1("b"), 3)).a.error())"#,
        Out::Prints("b"),
    ),
    (
        "call",
        "Pair[Error, int]",
        r#"print((o ?? mkp(E1("b"), 3)).a.error())"#,
        Out::Prints("b"),
    ),
    (
        "variant",
        "Ei[Error, int]",
        "s := match o ?? Ei.L(E1(\"b\")) {\n    Ei.L(e): e.error()\n    Ei.R(_): \"r\"\n}\nprint(s)",
        Out::Prints("b"),
    ),
    (
        "list",
        "List[Error]",
        r#"print([e.error() for e in o ?? [E1("b"), E2(1)]])"#,
        Out::Prints("['b', 'two']"),
    ),
    (
        "map",
        "Map[str, Error]",
        r#"print((o ?? {"k": E1("b")})["k"].error())"#,
        Out::Prints("b"),
    ),
    (
        "tuple",
        "(Error, int)",
        r#"print((o ?? (E1("b"), 3)).0.error())"#,
        Out::Prints("b"),
    ),
    (
        "closure",
        "fn(int) -> int",
        "print((o ?? fn(a): a + 1)(1))",
        Out::Prints("2"),
    ),
    (
        "literal_at_protocol",
        "Iterable[Error]",
        r#"print([e.error() for e in o ?? [E1("b")]])"#,
        Out::Prints("['b']"),
    ),
    (
        "value",
        "Error",
        "e := E1(\"b\")\nprint((o ?? e).error())",
        Out::Prints("b"),
    ),
    (
        "chain",
        "Pair[Error, int]",
        r#"print((o ?? o ?? Pair(E1("b"), 3)).a.error())"#,
        Out::Prints("b"),
    ),
    (
        "if_value",
        "Pair[Error, int]",
        r#"print((o ?? (if true: Pair(E1("b"), 3) else: Pair(E1("c"), 3))).a.error())"#,
        Out::Prints("b"),
    ),
    (
        "annotated",
        "Pair[Error, int]",
        "r: Pair[Error, int] = o ?? Pair(E1(\"b\"), 3)\nprint(r.a.error())",
        Out::Prints("b"),
    ),
    (
        "if_under_wider_annotation",
        "List[Error]",
        "r: Any = o ?? (if true: [E1(\"b\"), E2(1)] else: [])\nprint(r)",
        Out::Prints("[E1(m='b'), E2(n=1)]"),
    ),
    (
        "if_values_differ_under_wider_annotation",
        "List[Error]",
        "r: Any = o ?? (if false: [E1(\"b\")] else: 7)\nprint(r)",
        Out::Prints("7"),
    ),
    (
        "wider_annotation",
        "E1",
        "r: Error = o ?? E2(1)\nprint(r.error())",
        Out::Prints("two"),
    ),
    (
        "wider_annotation_chain",
        "E1",
        "r: Error = o ?? o ?? E2(1)\nprint(r.error())",
        Out::Prints("two"),
    ),
    (
        "wider_annotation_list",
        "List[int]",
        "r: Any = o ?? [\"a\"]\nprint(r)",
        Out::Prints("['a']"),
    ),
    (
        "variable_is_no_retype",
        "List[Error]",
        "ys := [E1(\"b\")]\nx := o ?? ys\nprint(x)",
        Out::Rejects("'??' sides have incompatible types: List[Error] and List[E1]"),
    ),
    (
        "left_is_narrower",
        "E1",
        "e: Error = E2(1)\nx := o ?? e\nprint(x)",
        Out::Rejects("'??' sides have incompatible types: E1 and Error"),
    ),
    (
        "int_into_float",
        "float",
        "x := o ?? 1\nprint(x)",
        Out::Rejects("'??' sides have incompatible types: float and int"),
    ),
    (
        "plain_into_optional",
        "int?",
        "x := o ?? 5\nprint(x)",
        Out::Rejects("'??' sides have incompatible types: int? and int"),
    ),
    (
        "wrong_element",
        "List[int]",
        "x := o ?? [\"a\"]\nprint(x)",
        Out::Rejects("list element: expected int, found str"),
    ),
];

/// Rust's `x.unwrap_or(v)` reads `v` at the option's `T`: `Pair { a: Box::new(E1), .. }` and a
/// `Box<E1>` fit a `Box<dyn Error>`, a `Vec<Box<E1>>` does not fit a `Vec<Box<dyn Error>>`. Red before
/// the right side had that slot: the rows from `ctor` to `annotated`, and the chain with a wider
/// annotation.
#[test]
fn coalesce_right_grid() {
    let mut cells = Vec::new();
    for (carrier, none) in [("?", "None"), ("!str", "!\"no\"")] {
        for (name, ty, body, out) in COALESCE_ROWS {
            let expect = match out {
                Out::Prints(p) => Expect::Prints(p.to_string()),
                Out::Rejects(f) => Expect::Rejects(f),
            };
            let src = format!("{COALESCE_PRE}o: ({ty}){carrier} = {none}\n{body}\n");
            cells.push(main_only(format!("{carrier}/{name}"), src, expect));
        }
    }
    // One failed read per right side: one per read of the `??` around it would make 2^40 of them, and
    // the cell would not end.
    let chain = "i ?? s ?? ".repeat(20);
    let nest = |open: &str, close: &str| {
        let (open, close) = (open.repeat(40), close.repeat(40));
        format!(
            "fn h(a: Any) -> str {{\n    return \"s\"\n}}\nx: List[int]? = None\nprint({open}\"z\"{close})\n"
        )
    };
    for (name, src, out) in [
        (
            "long_chain_of_two_types",
            format!("i: int? = None\ns: str? = None\nprint({chain}\"end\")\n"),
            "end",
        ),
        ("deep_calls", nest("h(x ?? [", "])"), "s"),
        (
            "deep_calls_in_if",
            nest("h(x ?? (if true: [", "] else: []))"),
            "s",
        ),
    ] {
        cells.push(main_only(
            name.to_string(),
            src,
            Expect::Prints(out.to_string()),
        ));
    }
    assert_eq!(cells.len(), 2 * 22 + 3);
    run_grid("coalesce-right", &cells, &[]);
}
