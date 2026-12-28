//! No implicit wrap (reverses D3): one program per (carrier, slot, value). A plain `T` never turns
//! into a `T?` / `T!E` / `T??` on its own, at a defaulted optional parameter or field included: the
//! code writes `?x`, `!e` or `None`. Every accept cell RUNS and is read through a generated
//! `fn show(x: C)` that matches each layer by pattern (`?v`, `!e`, `None`) and uses the payload at
//! its own type. Printed text is not the
//! oracle: a carrier prints as the user writes it, so `5` and `?5` print the same. A missed wrap
//! faults in `show` (`cannot match on int`); a double wrap faults there too.

#[path = "support/grid_cell.rs"]
mod grid_cell;

use grid_cell::{Cell, Expect, run_grid};

fn prints(s: &str) -> Expect {
    Expect::Prints(s.to_string())
}

fn cell(name: String, files: Vec<(&str, String)>, expect: Expect) -> Cell {
    Cell {
        name,
        files: files.into_iter().map(|(p, s)| (p.to_string(), s)).collect(),
        expect,
    }
}

fn main_only(name: String, src: String, expect: Expect) -> Cell {
    cell(name, vec![("main.chz", src)], expect)
}

/// One typed slot: `decls` go at top level, `body` inside `fn main()`. `{C}` is the carrier type,
/// `{v}` the value, `{SEED}` a value of type `{C}`. A multi-line value continues at the indent of
/// the line it lands on.
struct Slot {
    name: &'static str,
    decls: &'static str,
    body: &'static str,
    /// Fragment of the slot's own rejection of a value that does not fit.
    reject: &'static str,
    /// The statement-tail slots, where a `match` value is written.
    tail: bool,
}

/// A static rejection: the checker's summary line. A runtime fault (a missed or double wrap)
/// prints `runtime error`, so it never matches.
const TYPE_ERROR: &str = "type error";

// The slots where a plain value is REJECTED: every typed slot, an optional parameter included.
const SLOTS: &[Slot] = &[
    Slot {
        name: "typed_let",
        decls: "",
        body: "x: {C} = {v}\nshow(x)",
        reject: "cannot assign",
        tail: true,
    },
    Slot {
        name: "assign",
        decls: "",
        body: "x: {C} = {SEED}\nx = {v}\nshow(x)",
        reject: "cannot assign",
        tail: true,
    },
    Slot {
        name: "field_assign",
        decls: "struct S {\n    n: {C}\n}\n",
        body: "s := S(n={SEED})\ns.n = {v}\nshow(s.n)",
        reject: "cannot assign",
        tail: true,
    },
    Slot {
        name: "list_index_assign",
        decls: "",
        body: "xs: List[{C}] = [{SEED}]\nxs[0] = {v}\nshow(xs[0])",
        reject: "cannot assign",
        tail: true,
    },
    Slot {
        name: "map_index_assign",
        decls: "",
        body: "m: Map[str, {C}] = {}\nm[\"k\"] = {v}\nshow(m[\"k\"])",
        reject: "cannot assign",
        tail: true,
    },
    Slot {
        name: "user_index_set",
        decls: "import Index, IndexSet from std.ops\nstruct U(Index[int, {C}], IndexSet[int, {C}]) {\n    val: {C}\n    fn index(self, k: int) -> {C} {\n        return self.val\n    }\n    fn set_index(self, k: int, v: {C}) {\n        self.val = v\n    }\n}\n",
        body: "u := U(val={SEED})\nu[0] = {v}\nshow(u[0])",
        reject: "cannot assign",
        tail: false,
    },
    Slot {
        name: "multi_assign",
        decls: "",
        body: "x: {C} = {SEED}\ny := 0\nx, y = {v}, 0\nshow(x)",
        reject: "cannot assign",
        tail: false,
    },
    Slot {
        name: "multi_index_assign",
        decls: "",
        body: "xs: List[{C}] = [{SEED}]\ny := 0\nxs[0], y = {v}, 0\nshow(xs[0])",
        reject: "cannot assign",
        tail: false,
    },
    Slot {
        name: "positional_arg",
        decls: "fn t(x: {C}) {\n    show(x)\n}\n",
        body: "t({v})",
        reject: "argument 1 of 't'",
        tail: false,
    },
    Slot {
        name: "keyword_arg_required",
        decls: "fn k(a: int, b: {C}) {\n    show(b)\n}\n",
        body: "k(0, b={v})",
        reject: "argument 2 of 'k'",
        tail: false,
    },
    Slot {
        name: "variadic_arg",
        decls: "fn va(...xs: {C}) {\n    show(xs[0])\n}\n",
        body: "va({v})",
        reject: "list element",
        tail: false,
    },
    Slot {
        name: "generic_arg",
        decls: "fn f[T](a: T, b: {C}) {\n    show(b)\n}\n",
        body: "f(0, {v})",
        reject: "argument to 'f'",
        tail: false,
    },
    Slot {
        name: "ctor_field",
        decls: "struct S {\n    n: {C}\n}\n",
        body: "show(S(n={v}).n)",
        reject: "argument 1 of 'S'",
        tail: false,
    },
    Slot {
        name: "variant_payload",
        decls: "enum E {\n    V({C})\n}\n",
        body: "match E.V({v}) {\n    E.V(x) {\n        show(x)\n    }\n}",
        reject: "argument 1 of 'V'",
        tail: false,
    },
    Slot {
        name: "generic_variant_payload",
        decls: "enum G[T] {\n    V(T, {C})\n}\n",
        body: "match G.V(0, {v}) {\n    G.V(_, x) {\n        show(x)\n    }\n}",
        reject: "argument to 'V'",
        tail: false,
    },
    Slot {
        name: "method_arg",
        decls: "struct M {\n    k: int\n    fn put(self, x: {C}) {\n        show(x)\n    }\n}\n",
        body: "M(0).put({v})",
        reject: "argument 1 of 'put'",
        tail: false,
    },
    Slot {
        name: "static_method_arg",
        decls: "struct M {\n    k: int\n    fn mk(x: {C}) {\n        show(x)\n    }\n}\n",
        body: "M.mk({v})",
        reject: "argument 1 of 'mk'",
        tail: false,
    },
    Slot {
        name: "fn_value_arg",
        decls: "fn t(x: {C}) {\n    show(x)\n}\n",
        body: "h := t\nh({v})",
        reject: "argument 1 of 'h'",
        tail: false,
    },
    Slot {
        name: "native_method_arg",
        decls: "",
        body: "xs: List[{C}] = []\nxs.push({v})\nshow(xs[0])",
        reject: "argument 1 of 'push'",
        tail: false,
    },
    Slot {
        name: "generic_static_method_arg",
        decls: "struct H[T] {\n    v: T\n    fn mk(a: T, x: {C}) {\n        show(x)\n    }\n}\n",
        body: "H.mk(0, {v})",
        reject: "argument to 'mk'",
        tail: false,
    },
    Slot {
        name: "channel_send",
        decls: "",
        body: "ch := Channel[{C}](1)\nch.send({v})\nr := ch.recv() else: panic(\"closed\")\nshow(r)",
        reject: "argument 1 of 'send'",
        tail: false,
    },
    Slot {
        name: "wait_send_arm",
        decls: "",
        body: "ch := Channel[{C}](1)\nwait {\n    ch.send({v}) {\n        r := ch.recv() else: panic(\"closed\")\n        show(r)\n    }\n}",
        reject: "argument 1 of 'send'",
        tail: false,
    },
    Slot {
        name: "shared_set",
        decls: "import Shared from std.concurrency\n",
        body: "s := Shared[{C}]({SEED})\ns.set({v})\nshow(s.get())",
        reject: "argument 1 of 'set'",
        tail: false,
    },
    Slot {
        name: "shared_ctor",
        decls: "import Shared from std.concurrency\n",
        body: "s := Shared[{C}]({v})\nshow(s.get())",
        reject: "argument to 'Shared' has type",
        tail: false,
    },
    Slot {
        name: "rwshared_ctor",
        decls: "import RwShared from std.concurrency\n",
        body: "s := RwShared[{C}]({v})\nshow(s.get())",
        reject: "argument to 'RwShared' has type",
        tail: false,
    },
    Slot {
        name: "list_element",
        decls: "",
        body: "xs: List[{C}] = [{v}]\nshow(xs[0])",
        reject: "list element",
        tail: false,
    },
    Slot {
        name: "map_value",
        decls: "",
        body: "m: Map[str, {C}] = {\"k\": {v}}\nshow(m[\"k\"])",
        reject: "map value",
        tail: false,
    },
    Slot {
        name: "tuple_element",
        decls: "",
        body: "t: ({C}, int) = ({v}, 0)\nshow(t.0)",
        reject: "cannot assign",
        tail: false,
    },
    Slot {
        name: "list_comprehension",
        decls: "",
        body: "xs: List[{C}] = [{v} for i in [0]]\nshow(xs[0])",
        reject: "list element",
        tail: false,
    },
    Slot {
        name: "map_comprehension_value",
        decls: "",
        body: "m: Map[str, {C}] = {\"k\": {v} for i in [0]}\nshow(m[\"k\"])",
        reject: "map value",
        tail: false,
    },
    Slot {
        name: "return",
        decls: "fn r() -> {C} {\n    return {v}\n}\n",
        body: "show(r())",
        reject: "expected return type",
        tail: true,
    },
    Slot {
        name: "inline_body",
        decls: "fn r() -> {C}: {v}\n",
        body: "show(r())",
        reject: "expected return type",
        tail: false,
    },
    Slot {
        name: "yield",
        decls: "import Iterator from std.iter\nfn g() -> Iterator[{C}] {\n    yield {v}\n}\n",
        body: "for y in g() {\n    show(y)\n}",
        reject: "expected yield type",
        tail: true,
    },
    Slot {
        name: "annotated_closure",
        decls: "",
        body: "k := fn() -> {C}: {v}\nshow(k())",
        reject: "closure body has type",
        tail: false,
    },
    Slot {
        name: "closure_in_typed_slot",
        decls: "fn g(k: fn() -> {C}) {\n    show(k())\n}\n",
        body: "g(fn(): {v})",
        reject: "argument 1 of 'g'",
        tail: false,
    },
    Slot {
        name: "param_default",
        decls: "fn dflt(x: {C} = {v}) {\n    show(x)\n}\n",
        body: "dflt()",
        reject: "default value for parameter",
        tail: false,
    },
    Slot {
        name: "field_default",
        decls: "struct D {\n    n: {C} = {v}\n}\n",
        body: "show(D().n)",
        reject: "default value for field",
        tail: false,
    },
    Slot {
        name: "if_branch",
        decls: "e := true\n",
        body: "x: {C} = if e: {v} else: {SEED}\nshow(x)",
        reject: TYPE_ERROR,
        tail: false,
    },
    Slot {
        name: "match_branch",
        decls: "e := true\n",
        body: "x: {C} = match e {\n    true: {v}\n    false: {SEED}\n}\nshow(x)",
        reject: TYPE_ERROR,
        tail: false,
    },
];

// The OPTIONAL-parameter slots: a call argument whose parameter or struct field has a default.
// One per call path (fn, keyword, method, static, struct field, fn value, generic fn, generic
// method, generic static, generic struct field). A plain value is rejected here too; the written
// `?x` is the only way in. A protocol method declares no default.
const OPTIONAL_SLOTS: &[Slot] = &[
    Slot {
        name: "opt_fn",
        decls: "fn t(n: int, x: {C} = {SEED}) {\n    show(x)\n}\n",
        body: "t(0, {v})",
        reject: "argument 2 of 't'",
        tail: false,
    },
    Slot {
        name: "opt_keyword",
        decls: "fn k(a: int, b: {C} = {SEED}) {\n    show(b)\n}\n",
        body: "k(0, b={v})",
        reject: "argument 2 of 'k'",
        tail: false,
    },
    Slot {
        name: "opt_method",
        decls: "struct M {\n    k: int\n    fn put(self, x: {C} = {SEED}) {\n        show(x)\n    }\n}\n",
        body: "M(0).put({v})",
        reject: "argument 1 of 'put'",
        tail: false,
    },
    Slot {
        name: "opt_static",
        decls: "struct M {\n    k: int\n    fn mk(x: {C} = {SEED}) {\n        show(x)\n    }\n}\n",
        body: "M.mk({v})",
        reject: "argument 1 of 'mk'",
        tail: false,
    },
    Slot {
        name: "opt_field",
        decls: "struct S {\n    k: int\n    n: {C} = {SEED}\n}\n",
        body: "show(S(0, {v}).n)",
        reject: "argument 2 of 'S'",
        tail: false,
    },
    Slot {
        name: "opt_field_keyword",
        decls: "struct S {\n    k: int\n    n: {C} = {SEED}\n}\n",
        body: "show(S(k=0, n={v}).n)",
        reject: "argument 2 of 'S'",
        tail: false,
    },
    Slot {
        name: "opt_fn_value",
        decls: "fn t(n: int, x: {C} = {SEED}) {\n    show(x)\n}\n",
        body: "h := t\nh(0, {v})",
        reject: "argument 2 of 'h'",
        tail: false,
    },
    Slot {
        name: "opt_generic_fn",
        decls: "fn t[T](a: T, x: {C} = {SEED}) {\n    show(x)\n}\n",
        body: "t(0, {v})",
        reject: "argument to 't'",
        tail: false,
    },
    Slot {
        name: "opt_generic_method",
        decls: "struct M {\n    k: int\n    fn put[T](self, a: T, x: {C} = {SEED}) {\n        show(x)\n    }\n}\n",
        body: "M(0).put(0, {v})",
        reject: "argument to 'put'",
        tail: false,
    },
    Slot {
        name: "opt_generic_static",
        decls: "struct H[T] {\n    v: T\n    fn mk(a: T, x: {C} = {SEED}) {\n        show(x)\n    }\n}\n",
        body: "H.mk(0, {v})",
        reject: "argument to 'mk'",
        tail: false,
    },
    Slot {
        name: "opt_generic_field",
        decls: "struct G[T] {\n    a: T\n    n: {C} = {SEED}\n}\n",
        body: "show(G(0, {v}).n)",
        reject: "argument to 'G'",
        tail: false,
    },
];

/// The structural readers, one per carrier type: each names every layer by pattern and uses the
/// innermost payload in an operation of its own type.
const SHOW_OPT: &str = "fn show(x: int?) {\n    match x {\n        ?v {\n            print(\"some {v + 0}\")\n        }\n        None {\n            print(\"none\")\n        }\n    }\n}\n";
const SHOW_RES: &str = "fn show(x: int!str) {\n    match x {\n        ?v {\n            print(\"ok {v + 0}\")\n        }\n        !e {\n            print(\"err {e.upper()}\")\n        }\n    }\n}\n";
const SHOW_VOID: &str = "fn show(x: !str) {\n    match x {\n        ?_ {\n            print(\"ok\")\n        }\n        !e {\n            print(\"err {e.upper()}\")\n        }\n    }\n}\n";
const SHOW_OPT2: &str = "fn show(x: int??) {\n    match x {\n        ?(?v) {\n            print(\"some some {v + 0}\")\n        }\n        ?None {\n            print(\"some none\")\n        }\n        None {\n            print(\"none\")\n        }\n    }\n}\n";

/// How a value fares at a carrier: the text `show` prints, the slot's own rejection, or a named one.
#[derive(Clone, Copy)]
enum Out {
    Prints(&'static str),
    SlotRejects,
    Rejects(&'static str),
}

const HAVE_OPT: &str = "fn have(n: int) -> int? {\n    return ?n\n}\n";
const HAVE_RES: &str = "fn have(n: int) -> int!str {\n    return ?n\n}\n";
const HAVE_VOID: &str = "fn have() -> !str {\n    return\n}\n";

struct Carrier {
    ty: &'static str,
    /// The `fn show(x: C)` every accept cell of this carrier is read through.
    show: &'static str,
    /// A helper that returns an EXISTING carrier: `have(5)` for the value rows, `have()` for the
    /// void success. For `int??` it returns `int?`, one layer short of the slot.
    have: &'static str,
    seed: &'static str,
    /// `(value, outcome at a plain slot, outcome at an optional-parameter slot)`. `BR` is a branch
    /// of a plain `5` and the carrier's other value; `BRQ` the same branch with the value written.
    values: &'static [(&'static str, Out, Out)],
    /// The `?`-written branch shapes (`None` = no shapes): the carrier-typed branch value, the
    /// other branch value, and the text a shape prints.
    shapes: Option<(&'static str, &'static str, &'static str)>,
}

const ANY_REJECT: Out = Out::Rejects(TYPE_ERROR);

const CARRIERS: &[Carrier] = &[
    Carrier {
        ty: "int?",
        show: SHOW_OPT,
        have: HAVE_OPT,
        seed: "None",
        values: &[
            ("5", Out::SlotRejects, Out::SlotRejects),
            ("None", Out::Prints("none"), Out::Prints("none")),
            ("?5", Out::Prints("some 5"), Out::Prints("some 5")),
            ("!\"e\"", Out::SlotRejects, Out::SlotRejects),
            ("have(5)", Out::Prints("some 5"), Out::Prints("some 5")),
            ("BRQ", Out::Prints("some 5"), Out::Prints("some 5")),
            ("BR", ANY_REJECT, ANY_REJECT),
        ],
        shapes: Some(("have(6)", "None", "some 5")),
    },
    Carrier {
        ty: "int!str",
        show: SHOW_RES,
        have: HAVE_RES,
        seed: "!\"s\"",
        values: &[
            ("5", Out::SlotRejects, Out::SlotRejects),
            ("None", Out::SlotRejects, Out::SlotRejects),
            ("?5", Out::Prints("ok 5"), Out::Prints("ok 5")),
            ("!\"e\"", Out::Prints("err E"), Out::Prints("err E")),
            ("have(5)", Out::Prints("ok 5"), Out::Prints("ok 5")),
            ("BRQ", Out::Prints("ok 5"), Out::Prints("ok 5")),
            ("BR", ANY_REJECT, ANY_REJECT),
        ],
        shapes: Some(("have(6)", "!\"e\"", "ok 5")),
    },
    Carrier {
        ty: "!str",
        show: SHOW_VOID,
        have: HAVE_VOID,
        seed: "have()",
        values: &[
            ("5", Out::SlotRejects, Out::SlotRejects),
            ("None", Out::SlotRejects, Out::SlotRejects),
            (
                "?5",
                Out::Rejects("'?' value: expected (), found int"),
                Out::Rejects("'?' value: expected (), found int"),
            ),
            ("!\"e\"", Out::Prints("err E"), Out::Prints("err E")),
            ("have()", Out::Prints("ok"), Out::Prints("ok")),
            ("BR", ANY_REJECT, ANY_REJECT),
        ],
        shapes: None,
    },
    Carrier {
        ty: "int??",
        show: SHOW_OPT2,
        have: HAVE_OPT,
        seed: "None",
        values: &[
            ("5", Out::SlotRejects, Out::SlotRejects),
            ("None", Out::Prints("none"), Out::Prints("none")),
            (
                "?5",
                Out::Rejects("'?' value: expected int?, found int"),
                Out::Rejects("'?' value: expected int?, found int"),
            ),
            (
                "??5",
                Out::Prints("some some 5"),
                Out::Prints("some some 5"),
            ),
            ("?None", Out::Prints("some none"), Out::Prints("some none")),
            ("!\"e\"", Out::SlotRejects, Out::SlotRejects),
            ("have(5)", Out::SlotRejects, Out::SlotRejects),
            (
                "BRQ",
                Out::Prints("some some 5"),
                Out::Prints("some some 5"),
            ),
            ("BR", ANY_REJECT, ANY_REJECT),
        ],
        shapes: None,
    },
];

/// The source of value `v` at carrier `c`: a branch for `BR` / `BRQ`, else `v` in parens.
fn value_src(c: &Carrier, v: &str) -> String {
    let (plain, written) = match c.ty {
        "int?" => ("5", "?5"),
        "int!str" => ("5", "?5"),
        "!str" => ("5", "have()"),
        _ => ("5", "??5"),
    };
    let alt = match c.ty {
        "int!str" | "!str" => "!\"e\"",
        _ => "None",
    };
    match v {
        "BR" => format!("(if c: {plain} else: {alt})"),
        "BRQ" => format!("(if c: {written} else: {alt})"),
        v => format!("({v})"),
    }
}

/// Substitute `{C}`, `{SEED}` and `{v}` into `tmpl`; a multi-line `v` continues at the indent of
/// the line it lands on.
fn fill(tmpl: &str, c: &Carrier, v: &str) -> String {
    tmpl.lines()
        .map(|line| {
            let line = line.replace("{C}", c.ty).replace("{SEED}", c.seed);
            if !line.contains("{v}") {
                return line;
            }
            let indent: String = line.chars().take_while(|ch| *ch == ' ').collect();
            let v = v.replace('\n', &format!("\n{indent}"));
            line.replace("{v}", &v)
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A whole program: the branch flags, the carrier's `show`, the slot's declarations, and `main`.
fn program(slot: &Slot, c: &Carrier, v: &str, flags: (bool, bool)) -> String {
    let body = fill(slot.body, c, v)
        .lines()
        .map(|l| format!("    {l}"))
        .collect::<Vec<_>>()
        .join("\n");
    let decls = fill(slot.decls, c, v);
    format!(
        "c := {}\nd := {}\n{}{}{decls}\nfn main() {{\n{body}\n}}\nmain()\n",
        flags.0, flags.1, c.show, c.have
    )
}

fn expect(out: Out, slot: &Slot) -> Expect {
    match out {
        Out::Prints(s) => prints(s),
        Out::SlotRejects => Expect::Rejects(slot.reject),
        Out::Rejects(f) => Expect::Rejects(f),
    }
}

fn slot_cells(cells: &mut Vec<Cell>, slots: &[Slot], optional: bool) {
    for slot in slots {
        for c in CARRIERS {
            for &(v, plain_out, opt_out) in c.values {
                let out = if optional { opt_out } else { plain_out };
                cells.push(main_only(
                    format!("{}/{}/{v}", slot.name, c.ty),
                    program(slot, c, &value_src(c, v), (true, false)),
                    expect(out, slot),
                ));
            }
            // Branch shapes with every branch value written: each accepts at every slot.
            if let Some((fit6, alt, shown)) = c.shapes {
                let shapes = [
                    (
                        "ELIF",
                        format!("(if c: {fit6} elif d: ?5 else: ?7)"),
                        (false, true),
                    ),
                    (
                        "NEST_ELSE",
                        format!("(if c: {fit6} else: (if c: ?7 else: ?5))"),
                        (false, false),
                    ),
                    (
                        "NEST_THEN",
                        format!("(if c: (if c: ?5 else: {alt}) else: ?6)"),
                        (true, false),
                    ),
                ];
                for (name, src, flags) in shapes {
                    cells.push(main_only(
                        format!("{}/{}/{name}", slot.name, c.ty),
                        program(slot, c, &src, flags),
                        prints(shown),
                    ));
                }
                if slot.tail {
                    let src = format!("match c {{\n    true: ?5\n    false: {alt}\n}}");
                    cells.push(main_only(
                        format!("{}/{}/MATCH", slot.name, c.ty),
                        program(slot, c, &src, (true, false)),
                        prints(shown),
                    ));
                    let src = format!("match c {{\n    true: 5\n    false: {alt}\n}}");
                    cells.push(main_only(
                        format!("{}/{}/MATCH_PLAIN", slot.name, c.ty),
                        program(slot, c, &src, (true, false)),
                        Expect::Rejects(TYPE_ERROR),
                    ));
                }
            }
        }
    }
}

/// A `wait` arm binds `T!RecvError`; its element, unwrapped, is a plain `int`: assigned into a
/// carrier target it is rejected.
fn wait_recv_assign_cells(cells: &mut Vec<Cell>) {
    let slot = Slot {
        name: "wait_recv_assign",
        decls: "",
        body: "ch := Channel[int](1)\nch.send(5)\nx: {C} = {SEED}\nwait {\n    r := ch.recv() {\n        v := r else: panic(\"ch closed\")\n        x = v\n        show(x)\n    }\n}",
        reject: "cannot assign",
        tail: false,
    };
    for c in CARRIERS {
        cells.push(main_only(
            format!("wait_recv_assign/{}", c.ty),
            program(&slot, c, "", (true, false)),
            expect(Out::SlotRejects, &slot),
        ));
    }
}

/// `T[C].from_iter([v])` is no typed slot: the argument's elements keep their own type, which must
/// be `C` itself, so a plain `5` never wraps into `int?` (Rust E0271 on the same program). A value
/// of type `C` reaches the conversion and runs.
fn conversion_cells(cells: &mut Vec<Cell>) {
    const ELEM: Out = Out::Rejects("iterator element type");
    let rows: [(&str, &[(&str, Out)]); 4] = [
        (
            "int?",
            &[
                ("5", ELEM),
                ("None", Out::Prints("none")),
                ("?5", Out::Prints("some 5")),
                ("!\"e\"", ELEM),
                ("have(5)", Out::Prints("some 5")),
                ("BR", ANY_REJECT),
            ],
        ),
        (
            "int!str",
            &[
                ("5", ELEM),
                ("None", ELEM),
                ("?5", Out::Prints("ok 5")),
                ("!\"e\"", Out::Prints("err E")),
                ("have(5)", Out::Prints("ok 5")),
                ("BR", ANY_REJECT),
            ],
        ),
        (
            "!str",
            &[
                ("5", ELEM),
                ("None", ELEM),
                ("?5", Out::Rejects("'?' value: expected (), found int")),
                ("!\"e\"", Out::Prints("err E")),
                ("have()", Out::Prints("ok")),
            ],
        ),
        (
            "int??",
            &[
                ("5", ELEM),
                ("None", Out::Prints("none")),
                ("?5", Out::Rejects("'?' value: expected int?, found int")),
                ("??5", Out::Prints("some some 5")),
                ("!\"e\"", ELEM),
                ("have(5)", ELEM),
            ],
        ),
    ];
    let forms = [
        (
            "list_conversion",
            "xs := List[{C}].from_iter([{v}])\nshow(xs[0])",
        ),
        (
            "map_conversion",
            "m := Map[str, {C}].from_iter([(\"k\", {v})])\nshow(m[\"k\"])",
        ),
    ];
    for (name, body) in forms {
        let slot = Slot {
            name,
            decls: "",
            body,
            reject: "iterator element type",
            tail: false,
        };
        for (ty, outs) in rows {
            let c = CARRIERS.iter().find(|c| c.ty == ty).expect("a carrier row");
            for &(v, out) in outs {
                cells.push(main_only(
                    format!("{name}/{ty}/{v}"),
                    program(&slot, c, &value_src(c, v), (true, false)),
                    expect(out, &slot),
                ));
            }
        }
    }
}

/// No carrier is `Hashable`: set elements and map keys reject before a wrap matters.
fn hashable_cells(cells: &mut Vec<Cell>) {
    // `Set.from_iter` rejects through its decl's `T: Hashable` bound; the typed slots through the
    // key check.
    let shapes = [
        (
            "s := Set[{C}].from_iter([{v}])",
            "does not satisfy Hashable",
        ),
        ("s: Set[{C}] = {{v}}", "must implement Hashable"),
        ("m: Map[{C}, str] = {{v}: \"a\"}", "must implement Hashable"),
        (
            "s: Set[{C}] = {{v} for i in [0]}",
            "must implement Hashable",
        ),
    ];
    for c in &CARRIERS[..2] {
        for v in ["?5"] {
            for (i, (shape, needle)) in shapes.iter().enumerate() {
                let body = shape
                    .replace("{{v}", &format!("{{{v}"))
                    .replace("{C}", c.ty)
                    .replace("{v}", v);
                cells.push(main_only(
                    format!("hashable{i}/{}/{v}", c.ty),
                    format!("fn main() {{\n    {body}\n}}\nmain()\n"),
                    Expect::Rejects(needle),
                ));
            }
        }
    }
}

/// The generic optional parameter `x: T? = None`: a plain argument of a known type sets `T` and
/// wraps; a carrier argument matches `T?` itself and never wraps; an argument whose type is not
/// known yet is rejected.
fn generic_optional_cells(cells: &mut Vec<Cell>) {
    const PICK: &str = "fn pick[T](x: T? = None) -> str {\n    match x {\n        ?_ {\n            return \"present\"\n        }\n        None {\n            return \"absent\"\n        }\n    }\n}\n";
    const PAIR: &str = "fn f[T](a: T, x: T? = None) -> str {\n    match x {\n        ?v {\n            return \"{a} {v}\"\n        }\n        None {\n            return \"{a} absent\"\n        }\n    }\n}\n";
    let m = |name: &str, decls: &str, body: &str, e: Expect| {
        main_only(name.to_string(), format!("{decls}{body}\n"), e)
    };
    cells.extend([
        m("pick/plain", PICK, "print(pick(5))", Expect::Rejects("argument to 'pick'")),
        m(
            "pick/written_pins_t",
            PICK,
            "fn take[T](x: T? = None) -> T? {\n    return x\n}\nr := take(?5)\nmatch r {\n    ?v {\n        print(v + 1)\n    }\n    None {\n        print(\"absent\")\n    }\n}",
            prints("6"),
        ),
        m(
            "pick/optional_var",
            PICK,
            "y: int? = None\nprint(pick(y))",
            prints("absent"),
        ),
        m("pick/written", PICK, "print(pick(?5))", prints("present")),
        m("pick/none", PICK, "print(pick(None))", prints("absent")),
        m("pick/omitted", PICK, "print(pick())", prints("absent")),
        m(
            "pick/turbofish",
            PICK,
            "print(pick[int](?5))",
            prints("present"),
        ),
        m(
            "pick/unknown_type",
            PICK,
            "print(pick([]))",
            Expect::Rejects(
                "cannot infer type parameter `T` of argument 1 of 'pick': name it explicitly",
            ),
        ),
        m("pick/known_list", PICK, "print(pick([1]))", Expect::Rejects("argument to 'pick'")),
        // A written closure at a GENERIC optional fn-typed slot: annotate its params (the slot is
        // behind a carrier, so it cannot seed them).
        m(
            "generic_optional_closure",
            "fn g[T](cb: (fn(int) -> T)? = None) -> str {\n    match cb {\n        ?f {\n            return \"ok\"\n        }\n        None {\n            return \"none\"\n        }\n    }\n}\n",
            "print(g(?fn(a: int) -> int: a + 1))",
            prints("ok"),
        ),
        // `T` already pinned by a sibling argument: the slot is concrete, and an annotated closure
        // still wraps (it must not be re-wrapped or checked against its unwrapped twin).
        m(
            "generic_optional_closure_pinned",
            "fn g[T](other: T, cb: (fn(int) -> T)? = None) -> str {\n    match cb {\n        ?f {\n            return \"ok\"\n        }\n        None {\n            return \"none\"\n        }\n    }\n}\n",
            "print(g(1, ?fn(a: int) -> int: a + 1))",
            prints("ok"),
        ),
        m("pair/plain", PAIR, "print(f(1, 2))", Expect::Rejects("argument to 'f'")),
        m("pair/written", PAIR, "print(f(1, ?2))", prints("1 2")),
        m("pair/omitted", PAIR, "print(f(1))", prints("1 absent")),
        m(
            "pair/conflict",
            PAIR,
            "print(f(\"s\", 2))",
            Expect::Rejects("argument to 'f'"),
        ),
        // A generic `T?` that is not an optional parameter takes no plain `T`.
        m(
            "required_generic",
            "fn need[T](x: T?) -> str {\n    return \"ok\"\n}\n",
            "print(need(5))",
            Expect::Rejects("argument to 'need'"),
        ),
        // A witness-taking generic keeps its declared optional slot: `min_params` becomes
        // `params.len()` when witness params exist, but the slot's own `= None` still makes it
        // optional, so a supplied plain argument wraps.
        m(
            "pick/witness_optional",
            "protocol Mk {\n    fn mk() -> int\n}\nstruct Sq(Mk) {\n    fn mk() -> int {\n        return 7\n    }\n}\nfn pick[T: Mk](x: int? = None) -> int {\n    match x {\n        ?v {\n            return v\n        }\n        None {\n            return T.mk()\n        }\n    }\n}\n",
            "print(pick[Sq](?5))",
            prints("5"),
        ),
        // A default before the variadic pack: the pack raises `min_params`, but `b` still has its
        // own default, so the supplied plain argument wraps.
        m(
            "default_before_variadic",
            "fn dv(a: int, b: int? = None, ...rest: int) -> int {\n    match b {\n        ?v {\n            return a + v\n        }\n        None {\n            return a\n        }\n    }\n}\n",
            "print(dv(1, ?5))",
            prints("6"),
        ),
    ]);
}

fn extra_cells(cells: &mut Vec<Cell>) {
    let m = |name: &str, src: &str, e: Expect| main_only(name.to_string(), format!("{src}\n"), e);
    // A cell read through `show`: the carrier's reader goes in front of the cell source.
    let ms = |name: &str, show: &str, src: &str, e: Expect| {
        main_only(name.to_string(), format!("{show}{src}\n"), e)
    };
    let r = Expect::Rejects;
    cells.extend([
        ms("q_default_optional", SHOW_OPT, "fn main() {\n    y := ?5\n    show(y)\n}\nmain()", prints("some 5")),
        ms("q_var_bound_unknown", SHOW_OPT, "fn main() {\n    y := ?5\n    ys := [y]\n    ys = []\n    show(y)\n    print(ys)\n}\nmain()", prints("some 5\n[]")),
        // A later `int!str` slot pins the local `?x` value and wraps it as Ok.
        ms("q_pinned_by_result", SHOW_RES, "fn take(r: int!str) {\n    show(r)\n}\nfn main() {\n    z := ?5\n    take(z)\n}\nmain()", prints("ok 5")),
        // A later `int!` return slot pins the local `!e` value's success type.
        m("bang_pinned_by_return", "fn f() -> int! {\n    e := !\"disk\"\n    return e\n}\nmatch f() {\n    ?v {\n        print(\"ok {v + 0}\")\n    }\n    !e {\n        print(\"err {e.error()}\")\n    }\n}", prints("err disk")),
        m("bang_unpinned_fn", "fn main() {\n    w := !\"disk\"\n    print(w)\n}\nmain()", r("a `!` value needs its type from an annotation")),
        m("bang_unpinned_top", "w := !\"disk\"\nprint(w)", r("a `!` value needs its type from an annotation")),
        m("bang_not_error", "fn f() -> int! {\n    return !5\n}\nprint(f())", r("int does not satisfy Error")),
        ms("bang_whole_operand", SHOW_RES, "fn wrap(s: str) -> str {\n    return s + \"!\"\n}\nfn f() -> int!str {\n    return !wrap(\"x\")\n}\nshow(f())", prints("err X!")),
        ms("bang_in_list", SHOW_RES, "rs: List[int!str] = [?1, !\"disk\", ?3]\nfor r in rs {\n    show(r)\n}", prints("ok 1\nerr DISK\nok 3")),
        m("plain_in_bang_list", "rs: List[int!str] = [1, !\"disk\"]\nprint(rs)", r("list element")),
        // A `!E` fn succeeds by falling off the end or by a bare `return`: control flow, no wrap.
        ms("none_bang_falls_off", SHOW_VOID, "fn save(p: str) -> !str {\n    if p == \"\" {\n        return !\"empty\"\n    }\n}\nshow(save(\"a\"))", prints("ok")),
        ms("none_bang_bare_return", SHOW_VOID, "fn save(p: str) -> !str {\n    if p == \"\" {\n        return !\"empty\"\n    }\n    return\n}\nshow(save(\"a\"))\nshow(save(\"\"))", prints("ok\nerr EMPTY")),
        m("none_bang_success_is_a_unit", "fn save() -> !str {\n    return\n}\nfn main() -> !str {\n    x := save()?\n    print(x)\n}\n_ := main()", prints("()")),
        m("none_bang_success_is_no_int", "fn save() -> !str {\n    return\n}\nfn main() -> !str {\n    x: int = save()?\n    print(x)\n}\n_ := main()", r("cannot assign () to variable of type int")),
        m("generic_slot_declines", "fn f[T](x: T) -> T? {\n    return x\n}\nprint(f(1))", r("expected return type")),
        m("no_int_float", "fn f() -> float? {\n    return 1\n}\nprint(f())", r("expected return type")),
        m("no_int_float_optional", "fn f(x: float? = None) {\n    print(x)\n}\nf(1)", r("argument 1 of 'f'")),
        m("operands_never_wrap", "x: int? = 1 + 2\nprint(x)", r("cannot assign")),
        ms("operands_written", SHOW_OPT, "x: int? = ?(1 + 2)\nshow(x)", prints("some 3")),
        m("default_list", "fn f(xs: List[int?] = [5]) {\n    print(xs)\n}\nf()", r("list element")),
        ms("default_list_written", SHOW_OPT, "fn f(xs: List[int?] = [?5]) {\n    show(xs[0])\n}\nf()", prints("some 5")),
        m("default_provider_param", "fn g() -> int {\n    return 5\n}\nfn f(x: int? = g()) {\n    print(x)\n}\nf()", r("default value for parameter")),
        m("default_provider_field", "fn g() -> int {\n    return 5\n}\nstruct S {\n    n: int? = g()\n}\nprint(S().n)", r("default value for field")),
        // A non-`None` default, left out: the callee fills its written value.
        ms("default_q", SHOW_OPT, "fn f(x: int? = ?5) {\n    show(x)\n}\nf()", prints("some 5")),
        ms("default_q_given", SHOW_OPT, "fn f(x: int? = ?5) {\n    show(x)\n}\nf(?7)", prints("some 7")),
        ms("default_q_field", SHOW_OPT, "struct S {\n    n: int? = ?5\n}\nshow(S().n)", prints("some 5")),
        ms("default_bang", SHOW_RES, "fn f(x: int!str = !\"e\") {\n    show(x)\n}\nf()", prints("err E")),
        m("interp_arg", "fn t(x: int?) -> str {\n    match x {\n        ?v {\n            return \"some {v + 0}\"\n        }\n        None {\n            return \"none\"\n        }\n    }\n}\nprint(\"{t(5)}\")", r("argument 1 of 't'")),
        m("interp_optional_arg", "fn t(x: int? = None) -> str {\n    match x {\n        ?v {\n            return \"some {v + 0}\"\n        }\n        None {\n            return \"none\"\n        }\n    }\n}\nprint(\"{t(?5)}\")", prints("some 5")),
        // `??` sides: the right side is the left's payload type, and it never wraps.
        m("coalesce_option", "o: int? = ?5\nx: int? = o ?? 0\nprint(x)", r("cannot assign")),
        m("coalesce_result", "o: int? = ?5\nx: int!str = o ?? 0\nprint(x)", r("cannot assign")),
        m("coalesce_side_plain", "w: int?? = None\nx: int? = w ?? 5\nprint(x)", r("'??' sides have incompatible types")),
        ms("coalesce_side_written", SHOW_OPT, "w: int?? = None\nx: int? = w ?? ?5\nshow(x)", prints("some 5")),
        ms("coalesce_side_none", SHOW_OPT, "w: int?? = None\nx: int? = w ?? None\nshow(x)", prints("none")),
        m("coalesce_none_arm", "fn f(o: int?) -> int? {\n    return o ?? None\n}\nprint(f(None))", r("'??' sides have incompatible types")),
        m("comprehension_barrier", "ys: List[int] = [y for xs in [[1, 2], [3]] for y in xs]\nprint(ys)", prints("[1, 2, 3]")),
        m("inferred_return_not_a_slot", "fn f(c: bool): if c: 1 else: None\nprint(f(true))", r(TYPE_ERROR)),
        m("none_join_plain", "c := true\nx := if c: 5 else: None\nprint(x)", r(TYPE_ERROR)),
        m("none_join_list", "xs: List[int?] = [None, 7]\nprint(xs)", r("list element")),
        ms("none_join_written", SHOW_OPT, "c := true\nx := if c: ?5 else: None\nshow(x)", prints("some 5")),
        m("tuple_call_does_not_split", "fn g() -> (int, int) {\n    return (5, 0)\n}\nx: int? = None\ny := 0\nx, y = g()\nprint(x)", r("cannot assign")),
        m("closure_into_optional_fn", "cb: (fn(int) -> int)? = fn(a): a + 1\nprint(cb)", r(TYPE_ERROR)),
        m("closure_written_optional_fn", "cb: (fn(int) -> int)? = ?fn(a): a + 1\nmatch cb {\n    ?f {\n        print(f(1))\n    }\n    None {\n        print(\"none\")\n    }\n}", prints("2")),
        m("double_layer_written", "x: int?? = ?5\nprint(x)", r("'?' value: expected int?, found int")),
        // `Range.start` / `Range.end` are optional fields: the raw constructor takes `?x`.
        m("range_ctor_step", "xs := [0, 1, 2, 3, 4, 5]\nprint(xs[(0..6).by(2)])", prints("[0, 2, 4]")),
        m("range_ctor_iter", "for i in 1..4 {\n    print(i)\n}", prints("1\n2\n3")),
        m("range_ctor_written", "xs := [0, 1, 2, 3, 4, 5]\nprint(xs[Range(?1, None, 2)])", prints("[1, 3, 5]")),
        m("range_syntax", "xs := [0, 1, 2, 3, 4, 5]\nprint(xs[..4])\nprint(xs[1..])\nprint((..4).start)", prints("[0, 1, 2, 3]\n[1, 2, 3, 4, 5]\nNone")),
    ]);
    // A default compiles as the declaration's node: called across a module boundary too.
    cells.push(cell(
        "default_list_from_lib".to_string(),
        vec![
            (
                "lib.chz",
                format!("{SHOW_OPT}fn f(xs: List[int?] = [?5]) {{\n    show(xs[0])\n}}\n"),
            ),
            ("main.chz", "import lib\nlib.f()\n".to_string()),
        ],
        prints("some 5"),
    ));
    cells.push(cell(
        "default_from_lib".to_string(),
        vec![
            (
                "lib.chz",
                format!("{SHOW_OPT}fn f(x: int? = ?5) {{\n    show(x)\n}}\n"),
            ),
            ("main.chz", "import lib\nlib.f()\n".to_string()),
        ],
        prints("some 5"),
    ));
    // The optional-parameter rule through a module-qualified call and a `from` import.
    for (name, main) in [
        ("opt_module_fn", "import lib\nlib.f(0, ?5)\n"),
        ("opt_from_import", "import f from lib\nf(0, ?5)\n"),
    ] {
        cells.push(cell(
            name.to_string(),
            vec![
                (
                    "lib.chz",
                    format!("{SHOW_OPT}fn f(n: int, x: int? = None) {{\n    show(x)\n}}\n"),
                ),
                ("main.chz", main.to_string()),
            ],
            prints("some 5"),
        ));
    }
    cells.push(cell(
        "opt_module_struct".to_string(),
        vec![
            (
                "lib.chz",
                "struct S {\n    k: int\n    n: int? = None\n}\n".to_string(),
            ),
            (
                "main.chz",
                format!("import lib\n{SHOW_OPT}show(lib.S(0, ?5).n)\n"),
            ),
        ],
        prints("some 5"),
    ));
}

#[test]
fn carrier_slot_grid() {
    let mut cells = Vec::new();
    slot_cells(&mut cells, SLOTS, false);
    slot_cells(&mut cells, OPTIONAL_SLOTS, true);
    conversion_cells(&mut cells);
    wait_recv_assign_cells(&mut cells);
    hashable_cells(&mut cells);
    generic_optional_cells(&mut cells);
    extra_cells(&mut cells);
    run_grid("carrier-slot", &cells, &[]);
}

/// An `if` whose branches are a plain value and a carrier (`if c: 5 else: !"e"`, `if c: 5 else:
/// ?6`) has no carrier type, and nothing wraps its `5`, under any expected type: each such cell
/// rejects. The `?`-written twin (`if c: ?5 else: !"e"`) joins and runs.
/// [`hint_source_cells`] adds the axis of where the expected type comes from.
#[test]
fn open_carrier_join_grid() {
    const DECLS: &str = "import Iterable from std.iter\nstruct Bx[T] {\n    v: List[T]\n    fn from2[S: Iterable[T]](xs: S) -> Bx[T] {\n        out := List[T]()\n        for x in xs {\n            out.push(x)\n        }\n        return Bx(out)\n    }\n}\nfn f[S: Iterable[T], T](xs: S) -> List[T] {\n    out := List[T]()\n    for x in xs {\n        out.push(x)\n    }\n    return out\n}\nc := true\n";
    // (carrier, its reader, the carrier branch beside a plain `5`)
    let kinds: [(&str, &str, &str); 2] =
        [("int!str", SHOW_RES, "!\"e\""), ("int?", SHOW_OPT, "?6")];
    // (site, program body with `{C}` / `{v}`)
    let sites: [(&str, &str); 6] = [
        (
            "bound_static",
            "for x in Bx[{C}].from2([{v}]).v {\n    show(x)\n}",
        ),
        (
            "bound_free_fn",
            "b: List[{C}] = f([{v}])\nfor x in b {\n    show(x)\n}",
        ),
        ("list_sibling", "w: {C} = ?9\nxs := [{v}, w]\nshow(xs[0])"),
        ("if_sibling", "w: {C} = ?9\nx := if c: {v} else: w\nshow(x)"),
        (
            "annotated",
            "xs: List[{C}] = [{v}]\nfor x in xs {\n    show(x)\n}",
        ),
        ("unannotated", "x := {v}\nshow(x)"),
    ];
    let mut cells = Vec::new();
    for (ty, show, carrier) in kinds {
        let ok = if ty == "int?" { "some 5" } else { "ok 5" };
        let shapes = [
            ("if", "(if c: {P} else: {K})", ""),
            ("nested_if", "(if c: (if c: {P} else: {K}) else: ?6)", ""),
            // A multi-line `match` is a block value: it reaches a slot through a binding.
            (
                "match",
                "m",
                "m := match c {\n    true: {P}\n    false: {K}\n}\n",
            ),
        ];
        for (shape, v, pre) in shapes {
            for (site, body) in sites {
                for (plain, p) in [("plain", "5"), ("written", "?5")] {
                    let pre = pre.replace("{K}", carrier).replace("{P}", p);
                    let v = v.replace("{K}", carrier).replace("{P}", p);
                    let src = format!(
                        "{DECLS}{show}{pre}{}\n",
                        body.replace("{C}", ty).replace("{v}", &v)
                    );
                    let expect = if plain == "plain" {
                        Expect::Rejects(TYPE_ERROR)
                    } else {
                        prints(ok)
                    };
                    cells.push(main_only(
                        format!("{ty}/{shape}/{site}/{plain}"),
                        src,
                        expect,
                    ));
                }
            }
        }
        // The annotated binding of the `match` row: the written type does not wrap the plain arm.
        cells.push(main_only(
            format!("{ty}/match/annotated_binding"),
            format!(
                "{DECLS}{show}m: {ty} = match c {{\n    true: 5\n    false: {carrier}\n}}\nfor x in Bx[{ty}].from2([m]).v {{\n    show(x)\n}}\n"
            ),
            Expect::Rejects(TYPE_ERROR),
        ));
    }
    hint_source_cells(&mut cells, DECLS);
    seed_join_and_report_cells(&mut cells);
    run_grid("open-carrier-join", &cells, &[]);
}

/// A seed joins arms that need no wrap as on base: `Any` and a protocol, under `==` and `in`, for
/// each arm (outputs from the base binary). The `!e` report lands on the `!e` arm in either order
/// and in a `match`, once per statement.
fn seed_join_and_report_cells(cells: &mut Vec<Cell>) {
    const P: &str = "protocol P {\n    fn n(self) -> int\n}\nstruct A(P) {\n    x: int\n    fn n(self) -> int {\n        return 1\n    }\n}\nstruct B(P) {\n    x: int\n    fn n(self) -> int {\n        return 2\n    }\n}\n";
    let joins = [
        (
            "any_eq",
            "",
            "a: Any = 1\nprint((if c: 1 else: \"s\") == a)",
        ),
        (
            "any_in",
            "",
            "xs: List[Any] = [1]\nprint((if c: 1 else: \"s\") in xs)",
        ),
        (
            "proto_eq",
            P,
            "p: P = A(1)\nprint((if c: A(1) else: B(2)) == p)",
        ),
        (
            "proto_in",
            P,
            "ps: List[P] = [A(1)]\nprint((if c: A(1) else: B(2)) in ps)",
        ),
    ];
    for (name, decls, body) in joins {
        for c in ["true", "false"] {
            cells.push(main_only(
                format!("seed_join/{name}/{c}"),
                format!("{decls}c := {c}\n{body}\n"),
                prints(c),
            ));
        }
    }
    let m = |name: &str, src: &str, frag: &'static str| {
        main_only(
            name.to_string(),
            format!("c := true\n{src}\n"),
            Expect::Rejects(frag),
        )
    };
    cells.extend([
        m(
            "report/bang_first",
            "x := if c: !\"e\" else: 5\nprint(x)",
            "main.chz:2:12): a `!` value needs",
        ),
        m(
            "report/bang_second",
            "x := if c: 5 else: !\"e\"\nprint(x)",
            "main.chz:2:20): a `!` value needs",
        ),
        m(
            "report/match",
            "m := match c {\n    true: !\"e\"\n    false: 5\n}\nprint(m)",
            "main.chz:3:11): a `!` value needs",
        ),
        m(
            "report/once",
            "xs := [if c: 5 else: !\"e\", !\"f\"]\nprint(xs)",
            "chezzi: 1 type error",
        ),
        // A seed never joins `int` and an unpinned `?6` (its default `int?`): no hint rejects it too.
        m(
            "seed_join/q_default",
            "o: int? = ?5\nprint((if c: 5 else: ?6) == o)",
            "branches have incompatible types: int and int?",
        ),
    ]);
}

/// The hint-source axis of [`open_carrier_join_grid`]: one `if` of a plain `5` and a carrier arm
/// under each source of an expected type. No source wraps the `5`: an owned slot (binding, param,
/// return, collection element), a seed (a generic `T`, an operand of `==` / `!=` / `in`) and no
/// hint at all reject alike. Only an `Any` slot, which needs no wrap, takes the join.
fn hint_source_cells(cells: &mut Vec<Cell>, decls: &str) {
    const G: &str = "fn g[T](x: T) -> T {\n    return x\n}\n";
    // (carrier, its reader, the `if`)
    let kinds: [(&str, &str, &str); 2] = [
        ("int!str", SHOW_RES, "(if c: 5 else: !\"e\")"),
        ("int?", SHOW_OPT, "(if c: 5 else: None)"),
    ];
    for (ty, show, v) in kinds {
        let rej = || Expect::Rejects(TYPE_ERROR);
        // (source, program body with `{C}` / `{v}`, verdict)
        let sources: Vec<(&str, &str, Expect)> = vec![
            ("binding", "x: {C} = {v}\nshow(x)", rej()),
            ("param", "show({v})", rej()),
            (
                "declared_return",
                "fn k() -> {C} {\n    return {v}\n}\nshow(k())",
                rej(),
            ),
            ("list_element", "xs: List[{C}] = [{v}]\nshow(xs[0])", rej()),
            ("any_slot", "x: Any = {v}\nprint(x)", prints("5")),
            ("generic_seed", "y: {C} = g({v})\nshow(y)", rej()),
            (
                "eq_under_bool",
                "w: {C} = ?5\nb: bool = {v} == w\nprint(b)",
                rej(),
            ),
            ("eq_under_print", "w: {C} = ?5\nprint({v} == w)", rej()),
            ("eq_right_operand", "w: {C} = ?5\nprint(w == {v})", rej()),
            ("eq_unhinted", "w: {C} = ?5\nb := {v} == w\nprint(b)", rej()),
            (
                "ne_under_bool",
                "w: {C} = ?5\nb: bool = {v} != w\nprint(b)",
                rej(),
            ),
            ("in_under_print", "w: {C} = ?5\nprint({v} in [w])", rej()),
        ];
        for (source, body, expect) in sources {
            let src = format!(
                "{decls}{G}{show}{}\n",
                body.replace("{C}", ty).replace("{v}", v)
            );
            cells.push(main_only(format!("hint/{ty}/{source}"), src, expect));
        }
    }
}
