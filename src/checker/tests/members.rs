//! `Checker::members_of_ty` — the one enumerator behind completion and the hover hit's member list.
//! Every table it reads already existed; these tests pin which table answers each receiver kind and
//! that the output is deterministic (sorted) and private-name-free.

use super::*;

/// A checker that has just run the pass over `src`, so its struct/enum/module tables are populated.
fn checker_for(src: &str) -> Checker {
    let t = TmpDir::new();
    let entry = t.write("main.chz", src);
    let graph = crate::resolver::build_graph(&entry).expect("resolve");
    let mut c = Checker::new();
    c.run_graph_pass(&graph);
    assert!(c.errors.is_empty(), "graph check errored: {:?}", c.errors);
    c
}

/// The members of `ty` with their types as text, as an editor gets them.
fn shown_members(c: &Checker, ty: &Ty) -> Vec<Member> {
    let members = c.members_of_ty(ty).into_iter();
    members.map(|m| c.shown_member(m)).collect()
}

fn names(c: &Checker, ty: &Ty) -> Vec<String> {
    c.members_of_ty(ty).into_iter().map(|m| m.name).collect()
}

#[test]
fn members_of_a_struct_are_its_fields_and_methods_sorted() {
    let c = checker_for(
        "struct P {\n    y: str\n    x: int\n    fn go(self, n: int) -> int {\n        return n\n    }\n}\n",
    );
    let ty = Ty::Struct("main::P".to_string(), Vec::new());
    assert_eq!(
        names(&c, &ty),
        ["go", "x", "y"],
        "sorted, receiver fields too"
    );
    let members = shown_members(&c, &ty);
    let x = members.iter().find(|m| m.name == "x").unwrap();
    assert_eq!(x.display, "int");
    assert_eq!(x.kind, MemberKind::Field);
    let go = members.iter().find(|m| m.name == "go").unwrap();
    assert_eq!(go.display, "fn(n: int) -> int", "receiver is hidden");
    assert_eq!(go.kind, MemberKind::Method);
}

#[test]
fn members_substitute_a_generic_structs_type_arguments() {
    let c = checker_for(
        "struct Box[T] {\n    v: T\n    fn get(self) -> T {\n        return self.v\n    }\n}\n",
    );
    let ty = Ty::Struct("main::Box".to_string(), vec![Ty::Int]);
    let members = shown_members(&c, &ty);
    let v = members.iter().find(|m| m.name == "v").unwrap();
    assert_eq!(v.display, "int", "T substituted from the receiver");
}

#[test]
fn members_of_a_module_are_its_published_surface() {
    let c = checker_for("import std.math\nfn main(): print(1)\n");
    let names = names(&c, &Ty::Module("math".to_string()));
    assert!(names.contains(&"sqrt".to_string()), "got: {names:?}");
    assert!(
        names.contains(&"PI".to_string()),
        "const member, got: {names:?}"
    );
    let sqrt = shown_members(&c, &Ty::Module("math".to_string()))
        .into_iter()
        .find(|m| m.name == "sqrt")
        .unwrap();
    assert_eq!(sqrt.display, "fn(x: float) -> float");
    assert_eq!(sqrt.kind, MemberKind::Fn);
    // The doc is the decl's own `#` comment in std/math.chz.
    assert_eq!(
        sqrt.doc.as_deref(),
        Some("square root (NaN for a negative argument)")
    );
}

#[test]
fn members_of_a_builtin_receiver_come_from_the_seeded_table() {
    let c = prelude_container_checker();
    let ty = Ty::list(Ty::Int);
    let members = shown_members(&c, &ty);
    let push = members.iter().find(|m| m.name == "push").unwrap();
    assert_eq!(push.kind, MemberKind::Method);
    assert_eq!(push.doc.as_deref(), Some("append `v` to the end"));
    // The builtin table is harvested with the receiver stripped, so nothing is dropped twice.
    assert_eq!(push.display, "fn(v: T)");
    assert!(
        !members.iter().any(|m| m.name == "from_iter"),
        "a static method belongs to the type"
    );
    assert!(
        !members.iter().any(|m| m.name.starts_with('_')),
        "a std-internal name must not be offered"
    );
}

#[test]
fn members_of_a_type_with_no_member_table_are_empty() {
    let c = prelude_container_checker();
    for ty in [Ty::Tuple(vec![Ty::Int]), Ty::Nil, Ty::Unknown] {
        assert!(c.members_of_ty(&ty).is_empty(), "{ty:?} should have none");
    }
}

#[test]
fn members_of_a_local_struct_omit_private_names() {
    let c = checker_for(
        "struct H {\n    _secret: int\n    open: int\n    fn _hide(self) -> int {\n        return 1\n    }\n}\n",
    );
    assert_eq!(
        names(&c, &Ty::Struct("main::H".to_string(), Vec::new())),
        ["open"]
    );
}

#[test]
fn members_of_an_enum_value_are_its_methods_and_of_its_type_the_variants_too() {
    let c = checker_for(
        "enum Col {\n    Red\n    Blue\n    fn label(self) -> str {\n        return \"c\"\n    }\n}\n",
    );
    assert_eq!(
        names(&c, &Ty::Enum("main::Col".to_string(), Vec::new())),
        ["label"]
    );
    let head = c.bare_type_head("Col").expect("a type head");
    let members = c.members_of_type_head(&head);
    let shown: Vec<(&str, MemberKind)> = members.iter().map(|m| (&*m.name, m.kind)).collect();
    assert_eq!(
        shown,
        [
            ("Blue", MemberKind::Variant),
            ("Red", MemberKind::Variant),
            ("label", MemberKind::Method)
        ]
    );
}

#[test]
fn members_of_a_carrier_are_its_force_methods() {
    let c = checker_for("x: int? = ?1\n");
    for ty in [
        Ty::option(Ty::Int),
        Ty::result(Ty::Int),
        Ty::result_e(Ty::Int, Ty::Str),
    ] {
        let members = shown_members(&c, &ty);
        let shown: Vec<(&str, &str)> = members.iter().map(|m| (&*m.name, &*m.display)).collect();
        assert_eq!(
            shown,
            [("expect", "fn(msg: str) -> int"), ("unwrap", "fn() -> int")],
            "{ty}"
        );
    }
}
