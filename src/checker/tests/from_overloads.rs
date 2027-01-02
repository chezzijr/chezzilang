//! Checker tests: declaring several static `from` / `try_from` overloads on one type (Rust's
//! several `impl From<S>` / `impl TryFrom<S>`), and the builtin `int` / `float` conversions. The
//! declaration rules: which repeats a visible protocol admits, which overlap, which shapes.

use super::*;

/// The import that lets a module overload `from` / `try_from` (the protocols that key them).
const FROM: &str = "import From, TryFrom from std.convert\n";

/// The conversion protocols a method body declares, as a protocol list: `fn from(x: int)` is
/// `From[int]`, `fn into(self) -> float` is `Into[float]`. NOMINAL: the declared list is the owner
/// of an overload set.
/// Does `ty` contain a comma outside parentheses? A two-parameter `from(x: str, k: int)` is no
/// conversion source and is not listed; `from(x: (int, str))` is one source and is.
fn top_level_comma(ty: &str) -> bool {
    let mut depth = 0i32;
    for ch in ty.chars() {
        match ch {
            '(' => depth += 1,
            ')' => depth -= 1,
            ',' if depth == 0 => return true,
            _ => {}
        }
    }
    false
}

fn list_of(body: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    for line in body.lines() {
        let t = line.trim();
        let push = |proto: &str, ty: &str, strip_bang: bool, parts: &mut Vec<String>| {
            let ty = ty.trim().trim_end_matches('{').trim();
            let ty = if strip_bang {
                ty.trim_end_matches('!')
            } else {
                ty
            };
            if !ty.is_empty() {
                parts.push(format!("{proto}[{ty}]"));
            }
        };
        // The parameter type may itself be a fn type (`fn(int) -> int`), so scan to its matching
        // `)` at paren depth 0 instead of splitting on the first `) ->`.
        let param_after = |r: &str| -> Option<String> {
            let mut depth = 0i32;
            for (i, ch) in r.char_indices() {
                match ch {
                    '(' => depth += 1,
                    ')' if depth == 0 => return Some(r[..i].to_string()),
                    ')' => depth -= 1,
                    _ => {}
                }
            }
            None
        };
        if let Some(r) = t.strip_prefix("fn from(x: ") {
            if let Some(ty) = param_after(r).filter(|ty| !top_level_comma(ty)) {
                push("From", &ty, false, &mut parts);
            }
        } else if let Some(r) = t.strip_prefix("fn try_from(x: ") {
            if let Some(ty) = param_after(r).filter(|ty| !top_level_comma(ty)) {
                push("TryFrom", &ty, false, &mut parts);
            }
        } else if let Some(r) = t.strip_prefix("fn into(self) -> ") {
            // `Into[T]`'s target is the whole return type (`Into[float!]` for a fallible `into`).
            push("Into", r, false, &mut parts);
        } else if let Some(r) = t.strip_prefix("fn try_into(self) -> ") {
            // `TryInto[T]`'s requirement returns `T!`.
            push("TryInto", r, true, &mut parts);
        }
    }
    parts.dedup();
    if parts.is_empty() {
        String::new()
    } else {
        format!("({})", parts.join(", "))
    }
}

/// A struct `Rat` with `body` as its methods (each line already indented one level), after the
/// [`FROM`] import: `Rat` starts at line 2.
fn rat(body: &str) -> String {
    let list = list_of(body);
    format!(
        "{FROM}struct Rat{list} {{\n    n: int\n{body}}}\nfn main() {{\n    print(1)\n}}\nmain()\n"
    )
}

/// [`rat`] with NO protocol list: for a reject cell whose nominal verdict is that the repeated
/// method name is not an overload set at all ("already defined").
fn rat_raw(body: &str) -> String {
    format!("{FROM}struct Rat {{\n    n: int\n{body}}}\nfn main() {{\n    print(1)\n}}\nmain()\n")
}

/// The whole declaration grid. Each accept cell type-checks clean; each reject cell gives its
/// message, and a cell the overload gate admits never also says "already defined".
#[test]
fn from_overload_declaration_grid() {
    let to_int = "    fn from(x: int) -> Rat {\n        return Rat(x)\n    }\n";
    let to_str = "    fn from(x: str) -> Rat {\n        return Rat(x.len())\n    }\n";
    let shape = "protocol Shape {\n    fn area(self) -> int\n}\nstruct Sq(Shape) {\n    s: int\n    fn area(self) -> int {\n        return self.s\n    }\n}\n";
    let named = "protocol Named {\n    fn name(self) -> str\n}\n";
    let accept: Vec<(&str, String)> = vec![
        (
            "int + str + Rat",
            rat(&format!(
                "{to_int}{to_str}    fn from(x: Rat) -> Rat {{\n        return Rat(x.n)\n    }}\n"
            )),
        ),
        (
            "int + float",
            rat(&format!(
                "{to_int}    fn from(x: float) -> Rat {{\n        return Rat(0)\n    }}\n"
            )),
        ),
        (
            "try_from overloads returning Rat!",
            rat("    fn try_from(x: int) -> Rat! {\n        return ?Rat(x)\n    }\n    fn try_from(x: str) -> Rat! {\n        return !\"no\"\n    }\n"),
        ),
        (
            "a from and a try_from of different sources",
            rat(&format!("{to_int}    fn try_from(x: str) -> Rat! {{\n        return ?Rat(x.try_into[int]()?)\n    }}\n")),
        ),
        // Each is called by its own name, and `from` gives no `try_from` (rustc E0119: its blanket
        // `TryFrom` clashes).
        (
            "a from and a try_from of one source",
            rat(&format!("{to_int}    fn try_from(x: int) -> Rat! {{\n        return ?Rat(x)\n    }}\n")),
        ),
        // No implicit wrap: a plain `3` fits only `from(x: int)`, and `?3` / `None` only `int?`.
        (
            "int + int?",
            rat(&format!(
                "{to_int}    fn from(x: int?) -> Rat {{\n        return Rat(0)\n    }}\n"
            )),
        ),
        // No implicit wrap: an `Sq` fits only `Shape`, and `?Sq(1)` / `None` only `Sq?`.
        (
            "a protocol param + an optional struct that satisfies it",
            format!(
                "{shape}{}",
                rat("    fn from(x: Shape) -> Rat {\n        return Rat(x.area())\n    }\n    fn from(x: Sq?) -> Rat {\n        return Rat(0)\n    }\n")
            ),
        ),
        (
            "int + str on an enum",
            "import From from std.convert\nenum E(From[int], From[str]) {\n    A\n    B\n    fn from(x: int) -> E {\n        return E.A\n    }\n    fn from(x: str) -> E {\n        return E.B\n    }\n}\nfn main() {\n    print(1)\n}\nmain()\n".to_string(),
        ),
    ];
    let reject: Vec<(&str, String, &str)> = vec![
        (
            "same type twice",
            rat(&format!("{to_int}{to_int}")),
            "conflicting from for int: from(x: int) at 4:8",
        ),
        (
            "an alias of the same type",
            format!(
                "type C = int\n{}",
                rat(&format!(
                    "{to_int}    fn from(x: C) -> Rat {{\n        return Rat(x)\n    }}\n"
                ))
            ),
            "conflicting from for int",
        ),
        (
            "int? + str?",
            rat("    fn from(x: int?) -> Rat {\n        return Rat(0)\n    }\n    fn from(x: str?) -> Rat {\n        return Rat(0)\n    }\n"),
            "conflicting from for None: from(x: int?) at 4:8",
        ),
        (
            "a protocol param + a struct that satisfies it",
            format!(
                "{shape}{}",
                rat("    fn from(x: Shape) -> Rat {\n        return Rat(x.area())\n    }\n    fn from(x: Sq) -> Rat {\n        return Rat(x.s)\n    }\n")
            ),
            "conflicting from for Sq",
        ),
        (
            "two protocol params",
            format!(
                "{shape}{named}{}",
                rat("    fn from(x: Shape) -> Rat {\n        return Rat(0)\n    }\n    fn from(x: Named) -> Rat {\n        return Rat(0)\n    }\n")
            ),
            "conflicting from for a type that satisfies both Shape and Named",
        ),
        (
            "int!str + int!int (?3 fits both)",
            rat("    fn from(x: int!str) -> Rat {\n        return Rat(0)\n    }\n    fn from(x: int!int) -> Rat {\n        return Rat(1)\n    }\n"),
            "conflicting from for ?int: from(x: int!str) at 4:8",
        ),
        (
            "int? + int!str (?3 fits both)",
            rat("    fn from(x: int?) -> Rat {\n        return Rat(0)\n    }\n    fn from(x: int!str) -> Rat {\n        return Rat(1)\n    }\n"),
            "conflicting from for ?int: from(x: int?) at 4:8",
        ),
        (
            "an overload returning another type",
            rat_raw(&format!("{to_int}    fn from(x: str) -> int {{\n        return 5\n    }}\n")),
            "method 'from' is already defined",
        ),
        (
            "an overload returning a result of another type",
            rat_raw(&format!("{to_int}    fn from(x: str) -> str!int {{\n        return \"a\"\n    }}\n")),
            "method 'from' is already defined",
        ),
        (
            "a fallible from",
            rat_raw(&format!("{to_int}    fn from(x: str) -> Rat!str {{\n        return Rat(0)\n    }}\n")),
            "method 'from' is already defined",
        ),
        (
            "a fallible from in a type that lists From",
            format!("import From from std.convert\nstruct Rat(From[int], From[str]) {{\n    n: int\n{to_int}    fn from(x: str) -> Rat!str {{\n        return ?Rat(0)\n    }}\n}}\n"),
            "an overloaded from returns Self, found Rat!str; a fallible conversion is try_from",
        ),
        (
            "a try_from returning Self",
            rat("    fn try_from(x: int) -> Rat {\n        return Rat(x)\n    }\n    fn try_from(x: str) -> Rat!str {\n        return Rat(0)\n    }\n"),
            "an overloaded try_from returns Self!E, found Rat",
        ),
        (
            "a renamed param",
            rat(&format!(
                "{to_int}    fn from(y: str) -> Rat {{\n        return Rat(0)\n    }}\n"
            )),
            "method 'from' parameter 1 is named 'y', but From declares 'x'",
        ),
        (
            "two params",
            rat(&format!(
                "{to_int}    fn from(x: str, k: int) -> Rat {{\n        return Rat(k)\n    }}\n"
            )),
            "an overloaded from takes 1 parameter, as From[S] declares",
        ),
        (
            "an inferred return type",
            rat(&format!("{to_int}    fn from(x: str): Rat(x.len())\n")),
            "an overloaded from declares its return type, as From[S] declares",
        ),
        (
            "a generic param",
            "import From from std.convert\nstruct Box[T] {\n    v: int\n    fn from(x: T) -> Box[T] {\n        return Box[T](0)\n    }\n    fn from(x: int) -> Box[T] {\n        return Box[T](x)\n    }\n}\nfn main() {\n    print(1)\n}\nmain()\n".to_string(),
            "method 'from' is already defined",
        ),
        (
            "each body checks against its own signature",
            rat(&format!(
                "{to_int}    fn from(x: str) -> Rat {{\n        return Rat(x)\n    }}\n"
            )),
            "argument 1 of 'Rat': expected int, found str",
        ),
        (
            "the same type twice on an enum",
            "import From from std.convert\nenum E {\n    A\n    fn from(x: int) -> E {\n        return E.A\n    }\n    fn from(x: int) -> E {\n        return E.A\n    }\n}\nfn main() {\n    print(1)\n}\nmain()\n".to_string(),
            "method 'from' is already defined",
        ),
        (
            "an instance from twice",
            rat("    fn from(self, x: int) -> Rat {\n        return Rat(x)\n    }\n    fn from(self, x: str) -> Rat {\n        return Rat(0)\n    }\n"),
            "method 'from' is already defined",
        ),
        (
            "any other method twice",
            rat("    fn show(self) -> int {\n        return 1\n    }\n    fn show(self) -> int {\n        return 2\n    }\n"),
            "method 'show' is already defined",
        ),
    ];
    let mut failures = Vec::new();
    for (cell, src) in &accept {
        let errs = check_entry(src);
        if !errs.is_empty() {
            failures.push(format!("accept `{cell}`: {errs:?}"));
        }
    }
    for (cell, src, needle) in &reject {
        let errs = check_entry(src);
        if !errs.iter().any(|e| e.message.contains(needle)) {
            failures.push(format!("reject `{cell}`: wanted {needle:?}, got {errs:?}"));
        } else if !needle.contains("already defined")
            && errs.iter().any(|e| e.message.contains("already defined"))
        {
            failures.push(format!(
                "reject `{cell}`: an admitted overload says already defined: {errs:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The direct call `Rat.from(arg)` on an overloaded name: the argument picks the one overload
/// it fits. No overload fits (no widening, Rust `E0277`), or the argument fits more than one
/// (Rust `E0283`), is an error that lists the overloads. Each accept cell type-checks clean.
#[test]
fn from_overload_call_grid() {
    let three = "    fn from(x: int) -> Rat {\n        return Rat(x)\n    }\n    fn from(x: str) -> Rat {\n        return Rat(x.len())\n    }\n    fn from(x: Rat) -> Rat {\n        return Rat(x.n)\n    }\n";
    let lists = "    fn from(x: List[int]) -> Rat {\n        return Rat(0)\n    }\n    fn from(x: List[str]) -> Rat {\n        return Rat(1)\n    }\n";
    let call = |body: &str, stmt: &str| {
        let list = list_of(body);
        format!(
            "{FROM}struct Rat{list} {{\n    n: int\n{body}}}\nfn main() {{\n    {stmt}\n}}\nmain()\n"
        )
    };
    let accept: Vec<(&str, String)> = vec![
        ("an int", call(three, "r := Rat.from(3)")),
        ("a str", call(three, "r := Rat.from(\"ab\")")),
        ("a Rat", call(three, "r := Rat.from(Rat(1))")),
        ("an annotated result", call(three, "r: Rat = Rat.from(3)")),
        ("a List[int]", call(lists, "r := Rat.from([1])")),
        (
            "an annotated value",
            call(three, "f: fn(str) -> Rat = Rat.from"),
        ),
    ];
    let builtin = |stmt: &str| format!("fn main() {{\n    {stmt}\n}}\nmain()\n");
    let accept_builtin: Vec<(&str, String)> = vec![
        ("int.from a bool", builtin("n: int = int.from(true)")),
        ("float.from a bool", builtin("x: float = float.from(false)")),
        ("float.from an int", builtin("x: float = float.from(3)")),
        (
            "int.try_from a float",
            builtin("n: int! = int.try_from(3.9)"),
        ),
        (
            "float.from as a value, picked by its slot",
            builtin("f: fn(int) -> float = float.from"),
        ),
        (
            "int.try_from a str",
            builtin("n: int! = int.try_from(\"5\")"),
        ),
        (
            "float.try_from a str",
            builtin("x: float! = float.try_from(\"1.5\")"),
        ),
        (
            "int.from as a value",
            builtin("f: fn(bool) -> int = int.from"),
        ),
    ];
    let reject: Vec<(&str, String, &str)> = vec![
        (
            "int.from a str (a parse is try_from)",
            builtin("n := int.from(\"5\")"),
            "argument 1 of 'from': expected bool, found str",
        ),
        (
            "a float (no widening)",
            call(three, "r := Rat.from(1.5)"),
            "type Rat has no from for float (it has: int, str, Rat)",
        ),
        (
            "an argument that fits two overloads",
            call(lists, "r := Rat.from([])"),
            "type annotations needed: Rat.from has 2 overloads that take List[?] (List[int], List[str])",
        ),
        (
            "no argument",
            call(three, "r := Rat.from()"),
            "an overloaded from takes 1 argument, found 0",
        ),
        (
            "an unknown keyword",
            call(three, "r := Rat.from(y=3)"),
            "unknown named argument 'y' (its parameters are: x)",
        ),
        (
            "a value with no annotation",
            call(three, "g := Rat.from"),
            "type annotations needed: Rat.from has 3 overloads (int, str, Rat)",
        ),
        (
            "a value annotated with a source no overload takes",
            call(three, "g: fn(float) -> Rat = Rat.from"),
            "type Rat has no from for float (it has: int, str, Rat)",
        ),
    ];
    let mut failures = Vec::new();
    for (cell, src) in accept.iter().chain(&accept_builtin) {
        let errs = check_entry(src);
        if !errs.is_empty() {
            failures.push(format!("accept `{cell}`: {errs:?}"));
        }
    }
    for (cell, src, needle) in &reject {
        let errs = check_entry(src);
        if !errs.iter().any(|e| e.message.contains(needle)) {
            failures.push(format!("reject `{cell}`: wanted {needle:?}, got {errs:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A bound call `make(src)` on an overloaded `T` (`fn make[S, T: From[S]](x: S) -> T`) whose
/// source still has holes (`[]`, `None`): conformance and the witness read the one pick, the
/// direct call's rule, so the verdict never depends on the declaration order. Each cell checks
/// both orders of its two overloads.
#[test]
fn from_overload_bound_pick_ignores_declaration_order() {
    let src = |a: &str, b: &str, arg: &str| {
        let body = format!(
            "    fn from(x: {a}) -> Rat {{\n        return Rat(0)\n    }}\n    fn from(x: {b}) -> Rat {{\n        return Rat(1)\n    }}\n"
        );
        format!(
            "import From from std.convert\nstruct Rat{list} {{\n    n: int\n{body}}}\nfn make[S, T: From[S]](x: S) -> T {{\n    return T.from(x)\n}}\nfn main() {{\n    r: Rat = make({arg})\n    print(r.n)\n}}\nmain()\n",
            list = list_of(&body)
        )
    };
    let accept = [("str", "List[int]", "[]"), ("str", "int?", "None")];
    let reject = [("List[int]", "List[str]", "[]", "does not satisfy From")];
    let mut failures = Vec::new();
    for (a, b, arg) in accept {
        for (x, y) in [(a, b), (b, a)] {
            let errs = check_entry(&src(x, y, arg));
            if !errs.is_empty() {
                failures.push(format!("accept `{x} + {y}` make({arg}): {errs:?}"));
            }
        }
    }
    for (a, b, arg, needle) in reject {
        for (x, y) in [(a, b), (b, a)] {
            let errs = check_entry(&src(x, y, arg));
            if !errs.iter().any(|e| e.message.contains(needle)) {
                failures.push(format!(
                    "reject `{x} + {y}` make({arg}): wanted {needle:?}, got {errs:?}"
                ));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The instance conversion `fn into(self) -> T` / `fn try_into(self) -> T!` (Rust `impl Into<T>`,
/// `impl TryInto<T>`), overloaded by the return type and picked by `r.into[T]()`. A target with a
/// `from` gives the source that `into`, so a pair has one owner of each kind (rustc E0119). The
/// program imports the four conversion protocols (line 1), then `Rat` (methods `rat`), then `Big`
/// (methods `big`), then `main` running `stmt`. Each accept cell type-checks clean; each reject
/// cell gives its message, and a cell the overload gate admits never also says "already defined".
#[test]
fn into_overload_grid() {
    const CONV: &str = "import From, TryFrom, Into, TryInto from std.convert\n";
    let src = |rat: &str, big: &str, stmt: &str| {
        format!(
            "{CONV}struct Rat{rl} {{\n    n: int\n{rat}}}\nstruct Big{bl} {{\n    n: int\n{big}}}\nfn main() {{\n    r := Rat(1)\n    {stmt}\n}}\nmain()\n",
            rl = list_of(rat),
            bl = list_of(big)
        )
    };
    // No protocol list: a reject cell whose nominal verdict is a repeated method name.
    let src_raw = |rat: &str, big: &str, stmt: &str| {
        format!(
            "{CONV}struct Rat {{\n    n: int\n{rat}}}\nstruct Big {{\n    n: int\n{big}}}\nfn main() {{\n    r := Rat(1)\n    {stmt}\n}}\nmain()\n"
        )
    };
    let to_float = "    fn into(self) -> float {\n        return 0.5\n    }\n";
    let to_str = "    fn into(self) -> str {\n        return \"r\"\n    }\n";
    let to_int = "    fn try_into(self) -> int! {\n        return ?self.n\n    }\n";
    let to_big = "    fn into(self) -> Big {\n        return Big(self.n)\n    }\n";
    let try_to_big = "    fn try_into(self) -> Big! {\n        return ?Big(self.n)\n    }\n";
    let big_from = "    fn from(x: Rat) -> Big {\n        return Big(x.n)\n    }\n";
    let big_try_from = "    fn try_from(x: Rat) -> Big! {\n        return ?Big(x.n)\n    }\n";
    let three = format!("{to_float}{to_str}{to_int}");
    let accept: Vec<(&str, String)> = vec![
        (
            "into float + into str + try_into int",
            src(
                &three,
                "",
                "f: float = r.into[float]()\n    s: str = r.into[str]()\n    n: int = r.try_into[int]() ?? 0",
            ),
        ),
        ("one into", src(to_float, "", "f: float = r.into[float]()")),
        // A single `into` is a plain method (2+ decls make an overload set), as a single `from`.
        ("one into, no [T]", src(to_float, "", "f: float = r.into()")),
        (
            "one into through the type",
            src(to_float, "", "f: float = Rat.into[float](r)"),
        ),
        ("one into as a value", src(to_float, "", "xs := [r].map(Rat.into)")),
        (
            "one into takes a parameter",
            src("    fn into(self, k: int) -> int {\n        return self.n + k\n    }\n", "", "n: int = r.into(2)"),
        ),
        (
            "one into returns T!",
            src("    fn into(self) -> float! {\n        return ?0.5\n    }\n", "", "f: float = r.into() ?? 0.0"),
        ),
        (
            "one into satisfies a user protocol",
            "protocol Conv {\n    fn into(self) -> int\n}\nstruct A(Conv) {\n    n: int\n    fn into(self) -> int {\n        return self.n\n    }\n}\nfn use(c: Conv) -> int {\n    return c.into()\n}\nfn main() {\n    print(use(A(4)))\n}\nmain()\n".to_string(),
        ),
        (
            "an enum into",
            "import Into from std.convert\nenum E(Into[int]) {\n    A\n    fn into(self) -> int {\n        return 1\n    }\n}\nfn main() {\n    n: int = E.A.into[int]()\n}\nmain()\n".to_string(),
        ),
        (
            "a static into is a plain method",
            src("    fn into(x: int) -> Rat {\n        return Rat(x)\n    }\n", "", "q := Rat.into(3)"),
        ),
        (
            "Rat into Big beside Big from int (two pairs)",
            src(to_big, "    fn from(x: int) -> Big {\n        return Big(x)\n    }\n", "b: Big = r.into[Big]()"),
        ),
        (
            "Rat into float beside Rat from float (two directions)",
            src(&format!("{to_float}    fn from(x: float) -> Rat {{\n        return Rat(0)\n    }}\n"), "", "f: float = r.into[float]()"),
        ),
        (
            "Rat.into -> Big and Big.try_from(Rat)",
            src(to_big, big_try_from, "b: Big = r.into[Big]()"),
        ),
        (
            "Rat.try_into -> Big! and Big.from(Rat)",
            src(try_to_big, big_from, "c := Big.from(r)"),
        ),
        (
            "Big.from(Rat) gives Rat an into, beside its own",
            src(&three, big_from, "b: Big = r.into()\n    c := r.into[Big]()\n    f: float = r.into()"),
        ),
        (
            "Big.try_from(Rat) gives Rat a try_into",
            src("", big_try_from, "b: Big! = r.try_into()\n    c: Big = r.try_into() ?? Big(0)"),
        ),
        (
            "into -> float and try_into -> float! on one type",
            src(&format!("{to_float}    fn try_into(self) -> float! {{\n        return ?0.5\n    }}\n"), "", "f := 1"),
        ),
    ];
    let reject: Vec<(&str, String, &str)> = vec![
        (
            "Rat.into -> Big and Big.from(Rat)",
            src(to_big, big_from, "f := 1"),
            "two conversions from Rat to Big: Rat.into at 4:8 and Big.from(x: Rat) at 10:8",
        ),
        (
            "Rat.try_into -> Big! and Big.try_from(Rat)",
            src(try_to_big, big_try_from, "f := 1"),
            "two conversions from Rat to Big: Rat.try_into at 4:8 and Big.try_from(x: Rat) at 10:8",
        ),
        (
            "one of several into conflicts",
            src(&format!("{three}{to_big}"), big_from, "f := 1"),
            "two conversions from Rat to Big: Rat.into at 13:8 and Big.from(x: Rat) at 19:8",
        ),
        (
            "the target is declared first",
            format!(
                "{CONV}struct Big(From[Rat]) {{\n    n: int\n{big_from}}}\nstruct Rat(Into[Big]) {{\n    n: int\n{to_big}}}\n"
            ),
            "two conversions from Rat to Big: Rat.into at 10:8 and Big.from(x: Rat) at 4:8",
        ),
        (
            "a from that takes a protocol the source satisfies",
            format!(
                "{CONV}protocol Shape {{\n    fn area(self) -> int\n}}\nstruct Big(From[Shape]) {{\n    n: int\n    fn from(x: Shape) -> Big {{\n        return Big(x.area())\n    }}\n}}\nstruct Rat(Shape, Into[Big]) {{\n    n: int\n    fn area(self) -> int {{\n        return 1\n    }}\n{to_big}}}\n"
            ),
            "two conversions from Rat to Big: Rat.into at 16:8 and Big.from(x: Shape) at 7:8",
        ),
        (
            "no conversion at all",
            src("", "", "b := r.into[Big]()"),
            "type Rat has no into for Big",
        ),
        (
            "no conversion for the annotation",
            src("", "", "b: Big = r.into()"),
            "type Rat has no into for Big",
        ),
        (
            "only a conversion that can fail",
            src("", big_try_from, "b := r.into[Big]()"),
            "type Rat has no into for Big: the conversion can fail, so write `.try_into[Big]()`",
        ),
        (
            "only a conversion that never fails",
            src("", big_from, "b := r.try_into[Big]()"),
            "type Rat has no try_into for Big: the conversion never fails, so write `.into[Big]()`",
        ),
        (
            "its own set has only the one that can fail",
            src(&three, "", "n: int = r.into()"),
            "type Rat has no into for int (it has: float, str): the conversion can fail, so write `.try_into[int]()`",
        ),
        (
            "no target type on a builtin",
            src("", "", "x := 5.into()"),
            "into on int needs a target type: write `.into[T]()`",
        ),
        (
            "an argument to a derived into",
            src("", big_from, "b := r.into[Big](3)"),
            "into takes no argument, found 1",
        ),
        (
            "two type arguments",
            src("", big_from, "b := r.into[Big, int]()"),
            "into takes 1 type argument (the target), found 2",
        ),
        (
            "a receiver two from take",
            src("", "    fn from(x: List[int]) -> Big {\n        return Big(0)\n    }\n    fn from(x: List[str]) -> Big {\n        return Big(1)\n    }\n", "b := [].into[Big]()"),
            "type annotations needed: Big.from has 2 overloads that take List[?] (List[int], List[str])",
        ),
        (
            "a derived into meets no Into bound",
            format!(
                "{CONV}struct Rat {{\n    n: int\n}}\nstruct Big(From[Rat]) {{\n    n: int\n{big_from}}}\nfn use_it[S: Into[Big]](s: S) {{}}\nfn main() {{\n    use_it(Rat(1))\n}}\nmain()\n"
            ),
            "type Rat does not satisfy Into",
        ),
        (
            "no target type",
            src(&three, "", "f := r.into()"),
            "into on Rat needs a target type: write `.into[T]()`",
        ),
        (
            "no overload for the target",
            src(&three, "", "n := r.into[int]()"),
            "type Rat has no into for int (it has: float, str)",
        ),
        (
            "an argument",
            src(&three, "", "f := r.into[float](3)"),
            "an overloaded into takes no argument, found 1",
        ),
        (
            "two into -> float",
            src(&format!("{to_float}{to_float}"), "", "f := 1"),
            "conflicting into for float: into(self) -> float at 4:8",
        ),
        (
            "into takes a parameter",
            src(&format!("{to_float}    fn into(self, y: int) -> str {{\n        return \"\"\n    }}\n"), "", "f := 1"),
            "an overloaded into takes no parameter but self, as Into[T] declares",
        ),
        (
            "into returns T!",
            src(&format!("{to_str}    fn into(self) -> float! {{\n        return ?0.5\n    }}\n"), "", "f := 1"),
            "an overloaded into returns T, found float!; a fallible conversion is try_into",
        ),
        (
            "try_into returns T",
            src_raw("    fn try_into(self) -> int {\n        return 1\n    }\n    fn try_into(self) -> str! {\n        return \"\"\n    }\n", "", "f := 1"),
            "method 'try_into' is already defined",
        ),
        (
            "into returns the struct's own type param",
            "import Into from std.convert\nstruct Box[T] {\n    v: T\n    fn into(self) -> T {\n        return self.v\n    }\n    fn into(self) -> str {\n        return \"\"\n    }\n}\nfn main() {\n    print(1)\n}\nmain()\n".to_string(),
            "method 'into' is already defined",
        ),
        (
            "one into, another target",
            src(to_float, "", "n := r.into[int]()"),
            "type Rat has no into for int (it has: float)",
        ),
        (
            "a type param target",
            format!(
                "{CONV}struct Rat{rl} {{\n    n: int\n{three}}}\nfn conv[T](r: Rat) -> T {{\n    return r.into[T]()\n}}\n",
                rl = list_of(&three)
            ),
            "type Rat has no into for T (it has: float, str)",
        ),
        (
            "two static into are no overloads",
            src("    fn into(x: int) -> Rat {\n        return Rat(x)\n    }\n    fn into(x: str) -> Rat {\n        return Rat(0)\n    }\n", "", "f := 1"),
            "method 'into' is already defined",
        ),
    ];
    let mut failures = Vec::new();
    for (cell, src) in &accept {
        let errs = check_entry(src);
        if !errs.is_empty() {
            failures.push(format!("accept `{cell}`: {errs:?}"));
        }
    }
    for (cell, src, needle) in &reject {
        let errs = check_entry(src);
        if !errs.iter().any(|e| e.message.contains(needle)) {
            failures.push(format!("reject `{cell}`: wanted {needle:?}, got {errs:?}"));
        } else if errs.len() != 1 {
            failures.push(format!("reject `{cell}`: wanted one error, got {errs:?}"));
        } else if !needle.contains("already defined")
            && errs.iter().any(|e| e.message.contains("already defined"))
        {
            failures.push(format!(
                "reject `{cell}`: an admitted overload says already defined: {errs:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The overload gate, one rule for every parameterized protocol: a repeated method name is an
/// overload set when a protocol the DECLARING module declares or imports keys it (`Parse[S]`'s
/// `parse(x: S)`, `From[S]`'s `from`), else "already defined". Two visible protocols that key one
/// name differently are an error naming both. A caller in another module reads the slot stored
/// with the type, and needs no import. Each accept cell type-checks clean.
#[test]
fn protocol_slot_gate_grid() {
    let parse = "protocol Parse[S] {\n    fn parse(x: S) -> Self\n}\n";
    let two_parse = "struct W(Parse[int], Parse[str]) {\n    n: int\n    fn parse(x: int) -> W {\n        return W(x)\n    }\n    fn parse(x: str) -> W {\n        return W(x.len())\n    }\n}\n";
    let two_parse_raw = "struct W {\n    n: int\n    fn parse(x: int) -> W {\n        return W(x)\n    }\n    fn parse(x: str) -> W {\n        return W(x.len())\n    }\n}\n";
    let two_from = "struct W(From[int], From[str]) {\n    n: int\n    fn from(x: int) -> W {\n        return W(x)\n    }\n    fn from(x: str) -> W {\n        return W(x.len())\n    }\n}\n";
    let two_from_raw = "struct W {\n    n: int\n    fn from(x: int) -> W {\n        return W(x)\n    }\n    fn from(x: str) -> W {\n        return W(x.len())\n    }\n}\n";
    let main = |stmt: &str| format!("fn main() {{\n    {stmt}\n}}\nmain()\n");
    let accept: Vec<(&str, String)> = vec![
        (
            "a user protocol keys two parse",
            format!(
                "{parse}{two_parse}{}",
                main("print(W.parse(3).n + W.parse(\"ab\").n)")
            ),
        ),
        (
            "two from with the From import",
            format!(
                "import From from std.convert\n{two_from}{}",
                main("print(W.from(3).n)")
            ),
        ),
        (
            "Box[T] into -> T beside B from(x: Box[int])",
            "import From, Into from std.convert\nstruct Box[T](Into[T]) {\n    v: T\n    fn into(self) -> T {\n        return self.v\n    }\n}\nstruct B(From[Box[int]]) {\n    n: int\n    fn from(x: Box[int]) -> B {\n        return B(x.v)\n    }\n}\nfn main() {\n    print(Box(1).into[B]().n + Box(1).into[int]())\n}\nmain()\n".to_string(),
        ),
    ];
    let reject: Vec<(&str, String, &str)> = vec![
        (
            "Box[T] into -> T beside B from(x: Box[B])",
            "import From, Into from std.convert\nstruct Box[T](Into[T]) {\n    v: T\n    fn into(self) -> T {\n        return self.v\n    }\n}\nstruct B(From[Box[B]]) {\n    n: int\n    fn from(x: Box[B]) -> B {\n        return B(x.v.n)\n    }\n}\nfn main() {\n    print(1)\n}\nmain()\n".to_string(),
            "two conversions from Box[B] to B: Box[B].into at 4:8 and B.from(x: Box[B]) at 10:8",
        ),
        (
            "B try_from(x: Box[B]) before Box[T] try_into -> T!",
            "import TryFrom, TryInto from std.convert\nstruct B(TryFrom[Box[B]]) {\n    n: int\n    fn try_from(x: Box[B]) -> B! {\n        return ?B(x.v.n)\n    }\n}\nstruct Box[T](TryInto[T]) {\n    v: T\n    fn try_into(self) -> T! {\n        return ?self.v\n    }\n}\nfn main() {\n    print(1)\n}\nmain()\n".to_string(),
            "two conversions from Box[B] to B: Box[B].try_into at 10:8 and B.try_from(x: Box[B]) at 4:8",
        ),
        (
            "A into -> B beside B from(x: A)",
            "import From, Into from std.convert\nstruct A(Into[B]) {\n    n: int\n    fn into(self) -> B {\n        return B(self.n)\n    }\n}\nstruct B(From[A]) {\n    n: int\n    fn from(x: A) -> B {\n        return B(x.n)\n    }\n}\nfn main() {\n    b: B = A(1).into()\n    print(B.from(A(2)).n + b.n)\n}\nmain()\n".to_string(),
            "two conversions from A to B",
        ),
        (
            "two parse with no protocol",
            format!("{two_parse_raw}{}", main("print(1)")),
            "method 'parse' is already defined",
        ),
        (
            "two from with no From import",
            format!("{two_from_raw}{}", main("print(1)")),
            "method 'from' is already defined",
        ),
        (
            "a plain method twice, protocols in scope",
            format!(
                "import From from std.convert\n{parse}struct W {{\n    n: int\n    fn add(x: int) -> W {{\n        return W(x)\n    }}\n    fn add(x: str) -> W {{\n        return W(0)\n    }}\n}}\n{}",
                main("print(1)")
            ),
            "method 'add' is already defined",
        ),
    ];
    let mut failures = Vec::new();
    for (cell, src) in &accept {
        let errs = check_entry(src);
        if !errs.is_empty() {
            failures.push(format!("accept `{cell}`: {errs:?}"));
        }
    }
    for (cell, src, needle) in &reject {
        let errs = check_entry(src);
        if !errs.iter().any(|e| e.message.contains(needle)) {
            failures.push(format!("reject `{cell}`: wanted {needle:?}, got {errs:?}"));
        }
    }
    // Two modules: `lib` imports `Parse` and declares the set; `main` imports only `W`.
    let p = "protocol Parse[S] {\n    fn parse(x: S) -> Self\n}\n";
    let lib = format!("import Parse from p\n{two_parse}");
    let caller = |stmt: &str| format!("import W from lib\nfn main() {{\n    {stmt}\n}}\nmain()\n");
    let ok = caller("print(W.parse(\"a\").n)");
    let errs = check_files(&[("p.chz", p), ("lib.chz", &lib), ("main.chz", &ok)]);
    if !errs.is_empty() {
        failures.push(format!(
            "accept `W.parse(\"a\") from another module`: {errs:?}"
        ));
    }
    let bad = caller("print(W.parse(1.5).n)");
    let errs = check_files(&[("p.chz", p), ("lib.chz", &lib), ("main.chz", &bad)]);
    let needle = "type W has no parse for float (it has: int, str)";
    if !errs.iter().any(|e| e.message.contains(needle)) {
        failures.push(format!(
            "reject `W.parse(1.5) from another module`: wanted {needle:?}, got {errs:?}"
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The single-module entry (`checker::check`) sets a module up as the graph pass does: a protocol
/// the module declares keys an overload set there too, as through `chezzi check`.
#[test]
fn a_user_protocol_keys_an_overload_through_the_single_module_check() {
    let src = "protocol Parse[S] {\n    fn parse(x: S) -> Self\n}\nstruct W(Parse[int], Parse[str]) {\n    n: int\n    fn parse(x: int) -> W {\n        return W(x)\n    }\n    fn parse(x: str) -> W {\n        return W(x.len())\n    }\n}\nfn main() {\n    print(W.parse(3).n + W.parse(\"ab\").n)\n}\nmain()\n";
    let tokens = crate::lexer::tokenize(src).expect("lex should succeed");
    let module = crate::parser::parse(tokens).expect("parse should succeed");
    assert_eq!(check(&module), Ok(()));
}

/// One pick rule for every protocol slot, static or instance, one decl or several: `m[X]` names
/// the type at the stored slot (the source of a `Param` slot, the target of a `Ret` slot), and
/// with no `[X]` an argument picks a `Param` slot and the annotation a `Ret` slot (a carrier
/// annotation's payload for a `try_` form). `[X]` wins over the annotation: a disagreement is the
/// normal assignment error. A plain method keeps its own type params. Messages print no receiver
/// text (`?.` desugars the receiver to an internal name).
#[test]
fn slot_pick_grid() {
    const CONV: &str = "import From, TryFrom, Into, TryInto from std.convert\n";
    let prog =
        |types: &str, stmt: &str| format!("{CONV}{types}fn main() {{\n    {stmt}\n}}\nmain()\n");
    let rat2 = "struct Rat(From[int], From[str]) {\n    n: int\n    fn from(x: int) -> Rat {\n        return Rat(x)\n    }\n    fn from(x: str) -> Rat {\n        return Rat(x.len())\n    }\n}\n";
    let rat1 = "struct Rat(From[int]) {\n    n: int\n    fn from(x: int) -> Rat {\n        return Rat(x)\n    }\n}\n";
    let k = "struct K(Into[int], Into[str], TryInto[int], TryInto[str]) {\n    n: int\n    fn into(self) -> int {\n        return self.n\n    }\n    fn into(self) -> str {\n        return \"k\"\n    }\n    fn try_into(self) -> int! {\n        return ?self.n\n    }\n    fn try_into(self) -> str! {\n        return ?\"k\"\n    }\n}\n";
    let bx = "struct Box[T](Into[T]) {\n    v: T\n    fn into(self) -> T {\n        return self.v\n    }\n}\n";
    let parse = "protocol Parse[S] {\n    fn parse(x: S) -> Self\n}\nstruct W(Parse[int]) {\n    n: int\n    fn parse(x: int) -> W {\n        return W(x)\n    }\n    fn make(x: int) -> W {\n        return W(x)\n    }\n}\n";
    let mk = "protocol Mk[S] {\n    fn mk(n: int, x: S) -> Self\n}\nstruct M(Mk[int], Mk[str]) {\n    n: int\n    fn mk(n: int, x: int) -> M {\n        return M(n + x)\n    }\n    fn mk(n: int, x: str) -> M {\n        return M(n + x.len())\n    }\n}\n";
    let opt_f = "struct R(Into[int?], Into[float]) {\n    n: int\n    fn into(self) -> int? {\n        return None\n    }\n    fn into(self) -> float {\n        return 1.0\n    }\n}\n";
    let opt_i = "struct R(Into[int], Into[int?]) {\n    n: int\n    fn into(self) -> int {\n        return 1\n    }\n    fn into(self) -> int? {\n        return None\n    }\n}\n";
    let gbox = "struct Box[T](From[T]) {\n    v: T\n    fn from(x: T) -> Box[T] {\n        return Box(x)\n    }\n}\n";
    let accept: Vec<(&str, String)> = vec![
        (
            "a lone generic from binds T by [X]",
            prog(gbox, "b: Box[int] = Box.from[int](3)"),
        ),
        (
            "a lone generic from with no [X] infers T",
            prog(gbox, "b: Box[int] = Box.from(3)"),
        ),
        (
            "Rat.from[int] on a set",
            prog(rat2, "r := Rat.from[int](3)"),
        ),
        (
            "Rat.from[int] on one decl",
            prog(rat1, "r := Rat.from[int](3)"),
        ),
        ("an annotation picks into", prog(k, "s: str = K(1).into()")),
        (
            "a carrier annotation picks a try_into",
            prog(k, "n: int! = K(1).try_into()"),
        ),
        (
            "an annotation picks a static into",
            prog(k, "s: str = K.into(K(1))"),
        ),
        (
            "a lone generic into on Box[int]",
            prog(bx, "n: int = Box(7).into[int]()"),
        ),
        (
            "a user protocol, one decl, W.parse[int]",
            prog(parse, "w := W.parse[int](3)"),
        ),
        (
            "a Param(1) slot picks by argument 2",
            prog(mk, "m := M.mk(1, \"ab\")"),
        ),
        (
            "a Param(1) slot picks by [X]",
            prog(mk, "m := M.mk[str](1, \"ab\")"),
        ),
        (
            "a Param(1) slot picks by a keyword argument",
            prog(mk, "m := M.mk(1, x=\"ab\")"),
        ),
        // A value read of a `Param(1)` set keys by the slot's param, at the requirement's arity.
        (
            "a Param(1) set read as a value picks by param 2",
            prog(
                mk,
                "f: fn(int, str) -> M = M.mk\n    g: fn(int, int) -> M = M.mk\n    print(f(1, \"ab\").n + g(2, 3).n)",
            ),
        ),
        // A payload hint (`?`, `??`, `else`) names the `T` of a `T?` target as of a `T!` one.
        (
            "?? picks an into -> int? beside into -> float",
            prog(opt_f, "k: int = R(1).into() ?? 7\n    print(k)"),
        ),
        (
            "?? picks an into -> int? beside into -> int",
            prog(opt_i, "k: int = R(1).into() ?? 7\n    print(k)"),
        ),
        (
            "else: picks an into -> int? beside into -> float",
            prog(
                opt_f,
                "k: int = R(1).into() else {\n        return\n    }\n    print(k)",
            ),
        ),
        (
            "? picks an into -> int? beside into -> float",
            format!(
                "{CONV}{opt_f}fn go(r: R) -> int? {{\n    k: int = r.into()?\n    return ?k\n}}\nprint(go(R(1)))\n"
            ),
        ),
    ];
    let reject: Vec<(&str, String, &str)> = vec![
        (
            "a lone generic from, [X] binds T, the argument disagrees",
            prog(gbox, "b := Box.from[int](\"a\")"),
            "argument to 'from' has type str, expected int",
        ),
        (
            "a lone generic from, [X] gives Box[str]",
            prog(gbox, "b: Box[int] = Box.from[str](\"a\")"),
            "cannot assign Box[str] to variable of type Box[int]",
        ),
        (
            "a Param(1) slot, its keyword missing",
            prog(mk, "m := M.mk(1, n=2)"),
            "an overloaded mk is picked by argument 'x': it is missing",
        ),
        (
            "Rat.from[float] on a set",
            prog(rat2, "r := Rat.from[float](3)"),
            "type Rat has no from for float (it has: int, str)",
        ),
        (
            "Rat.from[float] on one decl",
            prog(rat1, "r := Rat.from[float](3)"),
            "type Rat has no from for float (it has: int)",
        ),
        (
            "an annotation no into takes",
            prog(k, "f: float = K(1).into()"),
            "type K has no into for float (it has: int, str)",
        ),
        (
            "a lone generic into, another target",
            prog(bx, "s := Box(7).into[str]()"),
            "type Box[int] has no into for str (it has: int)",
        ),
        (
            "a plain method takes no [X]",
            prog(parse, "w := W.make[int](3)"),
            "method 'make' takes no type argument(s)",
        ),
        (
            "no [X] and no annotation",
            prog(k, "x := K(1).into()"),
            "into on K needs a target type: write `.into[T]()`",
        ),
        (
            "no target through ?.",
            prog(k, "r: K? = ?K(1)\n    x := r?.into()"),
            "into on K needs a target type: write `.into[T]()`",
        ),
        (
            "[X] wins over the annotation",
            prog(k, "x: int = K(1).into[str]()"),
            "cannot assign str to variable of type int",
        ),
        (
            "a Param(1) slot, no overload for the argument",
            prog(mk, "m := M.mk(1, 1.5)"),
            "type M has no mk for float (it has: int, str)",
        ),
    ];
    let mut failures = Vec::new();
    for (cell, src) in &accept {
        let errs = check_entry(src);
        if !errs.is_empty() {
            failures.push(format!("accept `{cell}`: {errs:?}"));
        }
    }
    for (cell, src, needle) in &reject {
        let errs = check_entry(src);
        if !errs.iter().any(|e| e.message.contains(needle)) {
            failures.push(format!("reject `{cell}`: wanted {needle:?}, got {errs:?}"));
        } else if errs.iter().any(|e| {
            e.message
                .contains(&crate::ast::CarrierTemp::Payload.prefix())
        }) {
            failures.push(format!("reject `{cell}`: an internal name leaks: {errs:?}"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The conflict of `into_overload_grid` across two modules: the module of the source names the
/// target's, so it reports the pair, once.
#[test]
fn a_conversion_pair_declared_in_two_modules_is_one_error() {
    let lib = "import From from std.convert\nprotocol Shape {\n    fn area(self) -> int\n}\nstruct Big(From[Shape]) {\n    n: int\n    fn from(x: Shape) -> Big {\n        return Big(x.area())\n    }\n}\nstruct Box[T](From[T]) {\n    v: T\n    fn from(x: T) -> Box[T] {\n        return Box[T](x)\n    }\n}\n";
    let main = |target: &str, body: &str| {
        format!(
            "import Into from std.convert\nimport Shape, Big, Box from lib\nstruct Sq(Shape, Into[{target}]) {{\n    s: int\n    fn area(self) -> int {{\n        return 1\n    }}\n    fn into(self) -> {target} {{\n        return {body}\n    }}\n}}\n"
        )
    };
    for (target, body, needle) in [
        (
            "Big",
            "Big(1)",
            "two conversions from Sq to Big: Sq.into at 8:8 and Big.from(x: Shape) at 7:8 in module 'lib'",
        ),
        (
            "Box[Sq]",
            "Box(self)",
            "two conversions from Sq to Box[Sq]: Sq.into at 8:8 and Box[Sq].from(x: Sq) at 13:8 in module 'lib'",
        ),
    ] {
        let errs = check_files(&[("lib.chz", lib), ("main.chz", &main(target, body))]);
        assert!(
            errs.len() == 1 && errs[0].message.contains(needle),
            "{target}: {errs:?}"
        );
    }
    let other = main("Box[int]", "Box(1)");
    let errs = check_files(&[("lib.chz", lib), ("main.chz", &other)]);
    assert!(errs.is_empty(), "Box[int] takes no Sq: {errs:?}");
}

/// A `from` that converts its own parameter to its own type calls itself. The warning's gate is the
/// runtime: each warned program overflows the stack, and each silent one ends.
#[test]
fn a_from_that_derives_itself_warns() {
    let src = |body: &str| {
        format!(
            "{FROM}struct A {{\n    n: int\n    kid: A?\n}}\nstruct B(From[A], From[int], TryFrom[A]) {{\n    n: int\n    fn from(x: A) -> B {{\n{body}    }}\n    fn from(x: int) -> B {{\n        return B(x)\n    }}\n    fn try_from(x: A) -> B! {{\n        return ?B(x.n)\n    }}\n}}\nprint(B.from(A(1, ?A(2, None))).n)\n"
        )
    };
    let warned = [
        "        return x.into[B]()\n",
        "        return x.into()\n",
        "        f := fn() -> B: x.into[B]()\n        return f()\n",
    ];
    let silent = [
        (
            "a child",
            "        k := x.kid else { return B(0) }\n        return k.into[B]()\n",
        ),
        ("another overload", "        return x.n.into[B]()\n"),
        ("the other kind", "        return x.try_into[B]() ?? B(7)\n"),
        (
            "the parameter assigned first",
            "        k := x.kid else { return B(0) }\n        x = k\n        return x.into[B]()\n",
        ),
        (
            "the parameter changed first",
            "        if x.n == 0 { return B(0) }\n        x.n -= 1\n        return x.into[B]()\n",
        ),
        (
            "the parameter handed to a fn that changes it",
            "        if x.n == 0 { return B(0) }\n        fn dec(a: A) {\n            a.n -= 1\n        }\n        dec(x)\n        return x.into[B]()\n",
        ),
        (
            "a local of the same name",
            "        if x.n == 9 { return B(9) }\n        x := A(9, None)\n        return x.into[B]()\n",
        ),
        (
            "a local of the same name in a block",
            "        if x.n < 5 {\n            x := A(9, None)\n            return x.into[B]()\n        }\n        return B(3)\n",
        ),
        (
            "the parameter of a closure",
            "        if x.n == 4 { return B(4) }\n        f := fn(x: A) -> B: x.into[B]()\n        return f(A(4, None))\n",
        ),
        (
            "the parameter of a nested fn",
            "        if x.n == 4 { return B(4) }\n        fn g(x: A) -> B {\n            return x.into[B]()\n        }\n        return g(A(4, None))\n",
        ),
    ];
    let needle = "`x.into[B]()` is `B.from(x)`, the function it is in, so it calls itself";
    for body in warned {
        let (errs, warnings) = warn_src(&src(body));
        assert!(errs.is_empty(), "{body}: {errs:?}");
        assert!(
            warnings.len() == 1 && warnings[0].message.contains(needle),
            "{body}: {warnings:?}"
        );
        let run = crate::compiler::run_for_tests::run_capture(&src(body));
        assert!(run.is_err(), "{body}: a warned program ended: {run:?}");
    }
    for (cell, body) in silent {
        let (errs, warnings) = warn_src(&src(body));
        assert!(
            errs.is_empty() && warnings.is_empty(),
            "{cell}: {errs:?} {warnings:?}"
        );
        let run = crate::compiler::run_for_tests::run_capture(&src(body));
        assert!(run.is_ok(), "{cell}: a silent program did not end: {run:?}");
    }
}

/// The pairing is read off the protocol syntax and the slots off the harvested shapes: each pair's
/// source protocol is one that `overload_slot` keys by its target, and no such protocol is unpaired.
#[test]
fn every_target_keyed_std_protocol_has_a_pair() {
    let mut keyed = crate::checker::std_target_keyed_protocols();
    keyed.sort();
    assert_eq!(keyed, ["Into", "TryInto"]);
    assert_eq!(crate::checker::derived_from("into"), Some("from"));
    assert_eq!(crate::checker::derived_from("try_into"), Some("try_from"));
    assert_eq!(crate::checker::derived_from("from"), None);
}
