//! Parser tests: the macro surface — attributes, `@quote:` blocks, `$(…)` holes and `@name(…)`
//! expression calls. M1 parses the surface only; nothing here is resolved or expanded.
//! `super::*` is `parser::tests`.

use super::*;
use crate::ast::{Attr, Expr, ExprKind, StmtKind};

/// The `@macro` fn in a one-item module.
fn macro_fn(src: &str) -> crate::ast::FnDecl {
    let mut m = parse_ok(src);
    match m.stmts.remove(0).kind {
        StmtKind::Fn(f) => f,
        other => panic!("expected a fn, got {other:?}"),
    }
}

/// The expression returned by the first `return` in `body`.
fn returned(block: &[crate::ast::Stmt]) -> &Expr {
    match &block.last().expect("body is not empty").kind {
        StmtKind::Return(Some(e)) => e,
        other => panic!("expected a return, got {other:?}"),
    }
}

#[test]
fn macro_attribute_parses_on_a_fn() {
    let f = macro_fn("@macro\nfn twice(x: int) -> int:\n    return x\n");
    let attrs: &[Attr] = &f.attrs;
    assert_eq!(attrs.len(), 1);
    assert_eq!(attrs[0].name, "macro");
    assert!(attrs[0].args.is_empty());
}

#[test]
fn generated_by_parses_on_a_protocol_member() {
    let mut m =
        parse_ok("protocol Schema:\n    @generated_by(derive_schema)\n    fn shape() -> int\n");
    let StmtKind::Protocol { methods, .. } = m.stmts.remove(0).kind else {
        panic!("expected a protocol");
    };
    assert_eq!(methods.len(), 1);
    assert_eq!(methods[0].attrs.len(), 1);
    assert_eq!(methods[0].attrs[0].name, "generated_by");
    assert_eq!(methods[0].attrs[0].args.len(), 1);
}

#[test]
fn attributes_parse_on_fields_and_variants() {
    let mut m = parse_ok("struct S:\n    @skip\n    a: int\nenum E:\n    @skip\n    A\n");
    let StmtKind::Struct { fields, .. } = m.stmts.remove(0).kind else {
        panic!("expected a struct");
    };
    assert_eq!(fields[0].attrs.len(), 1);
    assert_eq!(fields[0].attrs[0].name, "skip");
    let StmtKind::Enum { variants, .. } = m.stmts.remove(0).kind else {
        panic!("expected an enum");
    };
    assert_eq!(variants[0].attrs.len(), 1);
}

#[test]
fn quote_block_parses_inline_and_indented() {
    let f = macro_fn("@macro\nfn m() -> int:\n    return @quote: 1 + 2\n");
    let e = returned(&f.body);
    let ExprKind::Quote(q) = &e.kind else {
        panic!("expected a quote, got {:?}", e.kind);
    };
    assert_eq!(q.body.len(), 1);
    assert!(matches!(q.body[0].kind, StmtKind::Expr(_)));

    let f = macro_fn(
        "@macro\nfn m() -> int:\n    return @quote:\n        fn shape() -> int:\n            return 1\n",
    );
    let e = returned(&f.body);
    let ExprKind::Quote(q) = &e.kind else {
        panic!("expected a quote, got {:?}", e.kind);
    };
    assert!(matches!(q.body[0].kind, StmtKind::Fn(_)));
}

#[test]
fn holes_parse_three_forms() {
    let f =
        macro_fn("@macro\nfn m() -> int:\n    return @quote: [$(1), $(xs...), $name, $(1 + 2)]\n");
    let e = returned(&f.body);
    let ExprKind::Quote(q) = &e.kind else {
        panic!("expected a quote");
    };
    let StmtKind::Expr(list) = &q.body[0].kind else {
        panic!("expected an expression");
    };
    let ExprKind::List(items, _) = &list.kind else {
        panic!("expected a list, got {:?}", list.kind);
    };
    let holes: Vec<(bool, &ExprKind)> = items
        .iter()
        .map(|it| match &it.kind {
            ExprKind::Hole { expr, spread } => (*spread, &expr.kind),
            other => panic!("expected a hole, got {other:?}"),
        })
        .collect();
    assert_eq!(holes.len(), 4);
    assert_eq!(holes[0], (false, &ExprKind::Int(1)));
    assert_eq!(holes[1].0, true);
    assert_eq!(holes[2], (false, &ExprKind::Ident("name".into())));
    assert_eq!(holes[3].0, false);
}

#[test]
fn a_dollar_outside_a_quote_is_a_parse_error_on_the_dollar() {
    let e = parse_err("x := $(1)\n");
    assert!(e.message.contains("quote"), "{}", e.message);
    assert_eq!((e.span.line, e.span.col), (1, 6));
    let e = parse_err("x := $name\n");
    assert!(e.message.contains("quote"), "{}", e.message);
}

#[test]
fn macro_call_parses_in_expression_position() {
    let e = let_value("x := @twice(1 + 2)\n");
    let ExprKind::MacroCall { name, args, .. } = &e.kind else {
        panic!("expected a macro call, got {:?}", e.kind);
    };
    assert_eq!(name, "twice");
    assert_eq!(args.len(), 1);
    assert!(matches!(args[0].kind, ExprKind::Binary { .. }));
}

#[test]
fn stacked_attributes_all_attach_to_the_fn() {
    let f = macro_fn("@macro\n@generated_by(derive_schema)\nfn f() -> int:\n    return 1\n");
    assert_eq!(f.attrs.len(), 2);
    assert_eq!(f.attrs[0].name, "macro");
    assert_eq!(f.attrs[1].name, "generated_by");
}

#[test]
fn quote_is_a_value_not_a_statement_when_at_statement_start() {
    // `@quote:` starts with `:` after the name, so the attribute lookahead must not eat it.
    let m = parse_ok("x := @quote: 1\n");
    let StmtKind::Let { value, .. } = &m.stmts[0].kind else {
        panic!("expected a let");
    };
    assert!(matches!(value.kind, ExprKind::Quote(_)));
    // And a bare quoted expression statement parses too.
    let m = parse_ok("@quote: 1\n");
    assert!(matches!(m.stmts[0].kind, StmtKind::Expr(_)));
}

#[test]
fn nested_quotes_are_rejected() {
    let e = parse_err("@macro\nfn m() -> int:\n    return @quote: @quote: 1\n");
    assert!(e.message.contains("nested"), "{}", e.message);
}
