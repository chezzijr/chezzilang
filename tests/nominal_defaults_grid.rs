//! Protocol DEFAULT grid (plan Task 2).
//!
//! A protocol method with a body is a default. Only a type whose declaration LISTS the protocol
//! inherits it, and a same-named method of ANY signature is the type's ordinary method. This grid
//! runs `chezzi check` on one program per cell and compares the verdict (and the error text)
//! literally. Run-time inheritance is Task 3's grid; every cell here asks the checker only.
//!
//! Before plan Task 2 a bodied method was a requirement, so every inheritance cell is
//! `missing method`, the field cell is a missing method, and a default body is never checked.

use std::process::Command;

#[derive(Clone, Copy)]
enum Want {
    /// `chezzi check` exits 0.
    Ok,
    /// `chezzi check` exits 1 and its output contains this text.
    Err(&'static str),
}

fn chezzi(src: &str, tag: &str) -> (bool, String) {
    let dir = std::env::temp_dir().join(format!("chezzi-defaults-grid-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{tag}.chz"));
    std::fs::write(&path, src).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("check")
        .arg(&path)
        .output()
        .expect("run chezzi check");
    let _ = std::fs::remove_file(&path);
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

fn run_cell(bad: &mut Vec<String>, tag: &str, src: &str, want: Want) {
    let (ok, text) = chezzi(src, tag);
    match want {
        Want::Ok if !ok => {
            bad.push(format!(
                "[{tag}] want check ok, got failure\n{text}\n--- src ---\n{src}"
            ));
        }
        Want::Err(needle) if ok || !text.contains(needle) => {
            bad.push(format!(
                "[{tag}] want failure containing {needle:?}, got ok={ok}\n{text}\n--- src ---\n{src}"
            ));
        }
        Want::Ok | Want::Err(_) => {}
    }
}

/// The common Shape protocol: one required method and one default that calls it.
const SHAPE: &str = "protocol Shape {\n    fn area(self) -> float\n    fn describe(self) -> str {\n        return \"shape of area {self.area()}\"\n    }\n}\n";

/// The listing owner's declaration (with its required `area`) and its type name.
fn shape_owner(kind: &str) -> (&'static str, String) {
    match kind {
        "struct" => (
            "Sq",
            "struct Sq(Shape) {\n    s: float\n    fn area(self) -> float {\n        return self.s * self.s\n    }\n}\n"
                .to_string(),
        ),
        "enum" => (
            "E",
            "enum E(Shape) {\n    Sq(float)\n    fn area(self) -> float {\n        match self {\n            E.Sq(s) { return s * s }\n        }\n    }\n}\n"
                .to_string(),
        ),
        "gstruct" => (
            "Sq",
            "struct Sq[T](Shape) {\n    s: T\n    fn area(self) -> float {\n        return 1.0\n    }\n}\n"
                .to_string(),
        ),
        other => panic!("no owner {other}"),
    }
}

#[test]
fn a_default_is_inherited_by_every_kind_of_listing_owner() {
    let mut bad = Vec::new();
    for kind in ["struct", "enum", "gstruct"] {
        let (ty, decl) = shape_owner(kind);
        // The call is only a type-check probe: the owner value is never built here. The generic
        // owner is instantiated so `Sq` needs no free type argument.
        let spelled = if kind == "gstruct" {
            "Sq[int]".to_string()
        } else {
            ty.to_string()
        };
        let src =
            format!("{SHAPE}{decl}\nfn use(s: {spelled}) -> str {{\n    return s.describe()\n}}\n");
        run_cell(&mut bad, &format!("inherit_{kind}"), &src, Want::Ok);
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_default_is_not_inherited_without_the_list() {
    let mut bad = Vec::new();
    let src = format!(
        "{SHAPE}struct Tri {{\n    s: float\n    fn area(self) -> float {{\n        return self.s\n    }}\n}}\nprint(Tri(2.0).describe())\n"
    );
    run_cell(
        &mut bad,
        "unlisted",
        &src,
        Want::Err("Tri has no method 'describe'"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_method_of_another_signature_is_ordinary() {
    let mut bad = Vec::new();
    let (_, decl) = shape_owner("struct");
    // The new method goes inside the struct body.
    let decl = decl.strip_suffix("}\n").expect("a struct body");
    let same = format!(
        "{SHAPE}{decl}\n    fn describe(self) -> str {{\n        return \"mine\"\n    }}\n}}\n"
    );
    run_cell(&mut bad, "override_same", &same, Want::Ok);
    let wrong = format!(
        "{SHAPE}{decl}\n    fn describe(self, pad: int) -> str {{\n        return \"mine\"\n    }}\n}}\n"
    );
    // No "must be Shape.describe": an own method of any signature is ordinary, and the default is
    // inherited beside it (reachable through UFCS / a protocol-typed value).
    run_cell(&mut bad, "override_wrong", &wrong, Want::Ok);
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_field_named_after_a_default_is_not_a_member() {
    let mut bad = Vec::new();
    let listed = format!(
        "{SHAPE}struct Sq(Shape) {{\n    describe: int\n    fn area(self) -> float {{\n        return 1.0\n    }}\n}}\nfn read(s: Sq) -> int {{\n    return s.describe\n}}\nfn call(s: Sq) -> str {{\n    return s.describe()\n}}\n"
    );
    run_cell(&mut bad, "field_listed", &listed, Want::Ok);
    let unlisted = format!("{SHAPE}struct P {{\n    describe: int\n}}\n");
    run_cell(&mut bad, "field_unlisted", &unlisted, Want::Ok);
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn two_listed_defaults_for_one_name_are_ambiguous_until_written() {
    let mut bad = Vec::new();
    let two = "protocol A {\n    fn d(self) -> str {\n        return \"a\"\n    }\n}\nprotocol B {\n    fn d(self) -> str {\n        return \"b\"\n    }\n}\nstruct S(A, B) {\n    x: int\n}\n";
    run_cell(
        &mut bad,
        "two_defaults",
        two,
        Want::Err("inherits 'd' from both A and B"),
    );
    let written = "protocol A {\n    fn d(self) -> str {\n        return \"a\"\n    }\n}\nprotocol B {\n    fn d(self) -> str {\n        return \"b\"\n    }\n}\nstruct S(A, B) {\n    x: int\n    fn d(self) -> str {\n        return \"s\"\n    }\n}\n";
    run_cell(&mut bad, "two_defaults_written", written, Want::Ok);
    // A data field of the name does not pick one of two defaults: the ambiguity stays.
    let field = "protocol A {\n    fn d(self) -> str {\n        return \"a\"\n    }\n}\nprotocol B {\n    fn d(self) -> str {\n        return \"b\"\n    }\n}\nstruct S(A, B) {\n    d: str\n}\n";
    run_cell(
        &mut bad,
        "two_defaults_field",
        field,
        Want::Err("inherits 'd' from both A and B"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_static_default_runs_through_its_type() {
    let mut bad = Vec::new();
    let src = "protocol Zero {\n    fn zero() -> int {\n        return 0\n    }\n}\nstruct S(Zero) {\n    x: int\n}\nfn g() -> int {\n    return S.zero()\n}\n";
    run_cell(&mut bad, "static_default", src, Want::Ok);
    // A static has no receiver: the value spelling is the one error, never a receiver-strip panic.
    let on_value = "protocol Zero {\n    fn zero() -> int {\n        return 0\n    }\n}\nstruct S(Zero) {\n    x: int\n}\nfn g(s: S) -> int {\n    return s.zero()\n}\n";
    run_cell(
        &mut bad,
        "static_default_on_value",
        on_value,
        Want::Err("is a static method of"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_parameterized_protocol_default_uses_the_listed_arguments() {
    let mut bad = Vec::new();
    const BOX: &str = "protocol Box[T] {\n    fn item(self) -> T\n    fn describe(self) -> T {\n        return self.item()\n    }\n}\n";
    let inherit = format!(
        "{BOX}struct IB(Box[int]) {{\n    v: int\n    fn item(self) -> int {{\n        return self.v\n    }}\n}}\nfn use(b: IB) -> int {{\n    return b.describe()\n}}\n"
    );
    run_cell(&mut bad, "param_inherit", &inherit, Want::Ok);
    // A generic owner: its own `T` substituted into the listed `Box[T]`.
    let generic = format!(
        "{BOX}struct GB[T](Box[T]) {{\n    v: T\n    fn item(self) -> T {{\n        return self.v\n    }}\n}}\nfn use(g: GB[int]) -> int {{\n    return g.describe()\n}}\n"
    );
    run_cell(&mut bad, "param_generic_owner", &generic, Want::Ok);
    let override_ok = format!(
        "{BOX}struct IB(Box[int]) {{\n    v: int\n    fn item(self) -> int {{\n        return self.v\n    }}\n    fn describe(self) -> int {{\n        return self.v + 1\n    }}\n}}\n"
    );
    run_cell(&mut bad, "param_override", &override_ok, Want::Ok);
    // Any other signature is an ordinary method.
    let override_wrong = format!(
        "{BOX}struct IB(Box[int]) {{\n    v: int\n    fn item(self) -> int {{\n        return self.v\n    }}\n    fn describe(self) -> str {{\n        return \"x\"\n    }}\n}}\n"
    );
    run_cell(&mut bad, "param_override_wrong", &override_wrong, Want::Ok);
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn an_inherited_default_wins_over_an_intrinsic_of_its_name() {
    let mut bad = Vec::new();
    // `eq` is `Eq.eq` intrinsically, but the listed protocol's default is the type's own method:
    // its declared signature must decide the call (a struct argument cannot fit `other: int`).
    let src = "protocol Cmp {\n    fn eq(self, other: int) -> bool {\n        return true\n    }\n}\nstruct C(Cmp) {\n    v: int\n}\nfn f(a: C) -> bool {\n    return a.eq(a)\n}\n";
    run_cell(
        &mut bad,
        "default_over_intrinsic",
        src,
        Want::Err("expected int"),
    );
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_protocol_value_can_call_a_default() {
    let mut bad = Vec::new();
    let (_, decl) = shape_owner("struct");
    let src = format!("{SHAPE}{decl}\nfn show(s: Shape) -> str {{\n    return s.describe()\n}}\n");
    run_cell(&mut bad, "protocol_value", &src, Want::Ok);
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

#[test]
fn a_default_body_is_checked_once_against_the_protocol() {
    let mut bad = Vec::new();
    let calls_required = "protocol P {\n    fn f(self) -> int\n    fn g(self) -> int {\n        return self.f() + 1\n    }\n}\n";
    run_cell(&mut bad, "calls_required", calls_required, Want::Ok);
    let calls_unknown =
        "protocol P {\n    fn f(self) -> int {\n        return self.nope()\n    }\n}\n";
    run_cell(
        &mut bad,
        "calls_unknown",
        calls_unknown,
        Want::Err("no method 'nope'"),
    );
    let wrong_ret = "protocol P {\n    fn f(self) -> int {\n        return \"text\"\n    }\n}\n";
    run_cell(&mut bad, "wrong_ret", wrong_ret, Want::Err("return"));
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}
