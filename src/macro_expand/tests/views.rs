//! The text a member view renders, and the errors and spans of a marking in another module.

use super::*;

#[test]
fn a_type_view_is_the_surface_spelling() {
    use crate::ast::private_name;
    let option = |t: Type| Type::Generic(private_name("Option"), vec![t], Span::default());
    let result = |t: Type| Type::Generic(private_name("Result"), vec![t], Span::default());
    let cases: &[(Type, &str)] = &[
        (Type::named("int"), "int"),
        (option(Type::named("str")), "str?"),
        (option(option(Type::named("int"))), "int??"),
        (result(Type::named("int")), "int!"),
        (
            Type::Generic(
                private_name("Result"),
                vec![Type::named("int"), Type::named("str")],
                Span::default(),
            ),
            "int!str",
        ),
        (
            Type::Generic(
                "List".to_string(),
                vec![option(Type::named("str"))],
                Span::default(),
            ),
            "List[str?]",
        ),
        (
            Type::Func {
                params: vec![Type::named("int")],
                ret: Box::new(Type::named("str")),
                labels: vec![Some("x".to_string())],
                variadic: crate::ast::Variadic::No,
            },
            "fn(x: int) -> str",
        ),
        (
            Type::Tuple(vec![Type::named("int"), Type::named("str")]),
            "(int, str)",
        ),
        (Type::Nil(Span::default()), "None"),
        (
            Type::Qualified {
                module: "lib".to_string(),
                name: "P".to_string(),
                args: vec![Type::named("int")],
            },
            "lib.P[int]",
        ),
    ];
    for (ty, want) in cases {
        assert_eq!(&type_source(ty), want);
    }
}

#[test]
fn an_unused_marking_in_another_module_needs_no_macro_to_exist() {
    // T1: a dependency may carry a marking this program never lists. It is inert, so its macro is
    // never resolved and an import of the module alone is fine.
    let dir = crate::test_support::TmpDir::new();
    dir.write(
        "lib.chz",
        "protocol P {\n    @generated_by(m)\n    fn f() -> int\n}\n",
    );
    let entry = dir.write("main.chz", "import lib\n");
    super::build_graph(&entry, None, None, None).expect("an unused marking is inert");
}

#[test]
fn a_dep_marking_may_not_name_a_module_private_macro() {
    // A driver lives in the entry, so a dep macro is bound there by a synthesized `from`-import. A
    // `_` name is sealed from importers, so the alias used to fail as `unknown name
    // '$macro_call__d_3'` at desugar. The marking must be refused in its own words instead.
    let lib = "import std.meta\n\
               import Item from std.meta\n\
               protocol P {\n    @generated_by(_d)\n    fn f() -> int\n}\n\
               @macro\n\
               fn _d(sig: std.meta.Member, item: Item) -> std.meta.Expr {\n    return @quote: 1\n}\n";
    let e = expand_two(lib, "import P from lib\nstruct S(P) {\n    x: int\n}\n")
        .expect_err("a dep marking may not name a module-private macro")
        .message;
    assert!(e.contains("module-private"), "{e}");
    assert!(e.contains("_d"), "{e}");
    assert!(!e.contains("$macro_call"), "{e}");
    // The same module's marking may still use its private helper.
    let same = "import std.meta\n\
                import Item from std.meta\n\
                protocol P {\n    @generated_by(_d)\n    fn f() -> int\n}\n\
                @macro\n\
                fn _d(sig: std.meta.Member, item: Item) -> std.meta.Expr {\n    return @quote: 1\n}\n\
                struct S(P) {\n    x: int\n}\n";
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", same);
    super::build_graph(&entry, None, None, None)
        .expect("a same-module marking may name a private macro");
}

#[test]
fn a_dep_markings_field_span_is_read_in_the_entry_file() {
    // A listing field's span is the ENTRY's (`std.meta.Span(file)` carries that), so a derive that
    // refuses the field must name the entry file at the field's line — never the dependency file
    // at the entry's line (the caret landed on a `#` comment in `std/codec.chz` before the fix).
    let lib = "import std.meta\nimport Item from std.meta\n\n\
               protocol P {\n    @generated_by(d)\n    fn f() -> int\n}\n\n\
               @macro\n\
               fn d(sig: std.meta.Member, item: Item) -> std.meta.Expr {\n    \
                   match item {\n        \
                       Item.Struct(s) {\n            \
                           return std.meta.compile_error(\"bad field\", s.fields[0].span)\n        }\n        \
                       Item.Enum(_) {\n            \
                           return std.meta.compile_error(\"bad item\", sig.span)\n        }\n    }\n}\n";
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", lib);
    let entry = dir.write(
        "main.chz",
        "import P from lib\n\nstruct S(P) {\n    bad: int\n}\n",
    );
    let e = super::build_graph(&entry, None, None, None)
        .map(|_| ())
        .expect_err("the derive refuses the field");
    assert!(e.message.contains("bad field"), "{}", e.message);
    let path = e.path.expect("the diagnostic carries a file");
    assert!(
        path.ends_with("main.chz"),
        "the field's own file, got {}",
        path.display()
    );
    assert_eq!((e.span.line, e.span.col), (4, 5), "the field's own span");
}

#[test]
fn a_dep_markings_signature_span_is_read_in_the_marking_file() {
    // A protocol member's signature span belongs to the MARKING's module; a derive that refuses the
    // signature must name that file, even though the generated body is spliced into the entry.
    let lib = "import std.meta\nimport Item from std.meta\n\n\
               protocol P {\n    @generated_by(d)\n    fn f() -> int\n}\n\n\
               @macro\n\
               fn d(sig: std.meta.Member, item: Item) -> std.meta.Expr {\n    \
                   return std.meta.compile_error(\"bad sig\", sig.span)\n}\n";
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", lib);
    let entry = dir.write(
        "main.chz",
        "import P from lib\n\nstruct S(P) {\n    x: int\n}\n",
    );
    let e = super::build_graph(&entry, None, None, None)
        .map(|_| ())
        .expect_err("the derive refuses the signature");
    assert!(e.message.contains("bad sig"), "{}", e.message);
    let path = e.path.expect("the diagnostic carries a file");
    assert!(
        path.ends_with("lib.chz"),
        "the signature's own file, got {}",
        path.display()
    );
    assert_eq!(
        (e.span.line, e.span.col),
        (6, 8),
        "the signature's own span"
    );
}
