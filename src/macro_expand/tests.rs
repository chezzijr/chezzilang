//! Unit tests for the macro runner's wire decoder (the behaviour tests are Chezzi, in
//! `tests/chz/meta`). A span/expression round trip through `Expr.encode` + this decoder is the
//! boundary the compiler depends on, so it is tested on literal wire text, not through the VM.

use super::*;

fn call() -> MacroCallInfo {
    MacroCallInfo {
        id: NodeId::fresh(),
        name: "m".to_string(),
        name_span: Span::RUNTIME,
        args: Vec::new(),
        span: Span {
            line: 1,
            col: 1,
            file: 7,
        },
    }
}

#[test]
fn decodes_a_binary_and_keeps_every_span() {
    let text = "(binary 4:20 |+| (int 4:20 1) (ident 4:24 |x|))";
    let e = decode(text, &call()).expect("decodes");
    let ExprKind::Binary { op, lhs, rhs } = &e.kind else {
        panic!("expected Binary")
    };
    assert_eq!(*op, crate::ast::BinaryOp::Add);
    assert_eq!(lhs.span.line, 4);
    assert_eq!(lhs.span.col, 20);
    assert_eq!(rhs.span.col, 24);
    assert_eq!(e.span.file, 7);
}

#[test]
fn decodes_an_escaped_string() {
    let e = decode("(str 1:2 |a\\|b\\n|)", &call()).expect("decodes");
    let ExprKind::Str(s) = &e.kind else {
        panic!("expected Str")
    };
    assert_eq!(s, "a|b\n");
}

#[test]
fn decodes_nested_lists_and_calls() {
    let text = "(call 1:1 (ident 1:1 |f|) 2 (int 1:3 1) (list 1:5 1 (int 1:6 2)))";
    let e = decode(text, &call()).expect("decodes");
    let ExprKind::Call { args, .. } = &e.kind else {
        panic!("expected Call")
    };
    assert_eq!(args.len(), 2);
    assert!(matches!(&args[1].kind, ExprKind::List(xs, None) if xs.len() == 1));
}

#[test]
fn trailing_data_is_refused() {
    let e = decode("(int 1:1 1) junk", &call()).expect_err("trailing data");
    assert!(e.contains("trailing data"), "{e}");
}

#[test]
fn an_unknown_operator_is_refused() {
    let e = decode("(binary 1:1 |@| (int 1:1 1) (int 1:1 2))", &call()).expect_err("bad op");
    assert!(e.contains("unknown binary operator"), "{e}");
}

// ----- expansion refusals -------------------------------------------------------------------

/// Resolve + expand `src` as an entry file on disk (the production path) and return the message.
fn expand_err(src: &str) -> String {
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    match super::build_graph(&entry, None, None, None) {
        Ok(_) => panic!("expected an expansion error"),
        Err(e) => e.message,
    }
}

#[test]
fn an_unknown_macro_is_refused_by_name() {
    let e = expand_err("import std.meta\nprint(@nope())\n");
    assert!(e.contains("unknown macro `@nope`"), "{e}");
}

#[test]
fn an_expansion_error_points_at_the_call_site() {
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", "import std.meta\nprint(\n    @nope())\n");
    let e = match super::build_graph(&entry, None, None) {
        Ok(_) => panic!("expected an expansion error"),
        Err(e) => e,
    };
    assert!(e.message.contains("unknown macro"), "{}", e.message);
    assert_eq!(
        (e.span.line, e.span.col),
        (3, 6),
        "span must be the macro name at the call site"
    );
}

#[test]
fn a_plain_function_is_not_a_macro() {
    let e = expand_err(
        "import std.meta\nfn f() -> std.meta.Expr:\n    return @quote: 1\nprint(@f())\n",
    );
    assert!(e.contains("not a macro"), "{e}");
}

#[test]
fn a_macro_may_not_print() {
    let e = expand_err(
        "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    print(1)\n    return @quote: 1\nprint(@m())\n",
    );
    assert!(e.contains("may not print"), "{e}");
}

#[test]
fn a_macro_may_not_use_std_io() {
    let e = expand_err(
        "import std.meta\nimport std.io\n@macro\nfn m() -> std.meta.Expr:\n    io.println(1)\n    return @quote: 1\nprint(@m())\n",
    );
    assert!(e.contains("may not use `std.io`"), "{e}");
}

#[test]
fn a_macro_without_the_meta_import_is_refused() {
    let e = expand_err("@macro\nfn m() -> int:\n    x := @quote: 1\n    return 1\nprint(@m())\n");
    assert!(e.contains("import std.meta"), "{e}");
}

#[test]
fn many_independent_call_sites_are_not_a_runaway() {
    let dir = crate::test_support::TmpDir::new();
    let mut src =
        String::from("import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return @quote: 1\n");
    for i in 0..70 {
        src.push_str(&format!("x{i} := @m()\n"));
    }
    let entry = dir.write("main.chz", &src);
    super::build_graph(&entry, None, None).expect("70 one-shot expansions must succeed");
}

#[test]
fn a_macro_call_in_another_module_is_refused() {
    let dir = crate::test_support::TmpDir::new();
    dir.write(
        "lib.chz",
        "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return @quote: 1\nfn use_it():\n    print(@m())\n",
    );
    let entry = dir.write("main.chz", "import lib\n");
    let e = match super::build_graph(&entry, None, None, None) {
        Ok(_) => panic!("expected a cross-module refusal"),
        Err(e) => e.message,
    };
    assert!(e.contains("single-module"), "{e}");
}
