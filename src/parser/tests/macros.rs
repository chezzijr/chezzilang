//! Parser tests: the macro surface — attributes, `@quote:` blocks, `$(…)` holes and `@name(…)`
//! expression calls. M1 parses the surface only; nothing here is resolved or expanded.
//! `super::*` is `parser::tests`.

use super::*;
use crate::ast::{Attr, Expr, ExprKind, Quote, SourceText, StmtKind, TextRange};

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
    let f = macro_fn("@macro\nfn twice(x: int) -> int {\n    return x\n}\n");
    let attrs: &[Attr] = &f.attrs;
    assert_eq!(attrs.len(), 1);
    assert_eq!(attrs[0].name, "macro");
    assert!(attrs[0].args.is_empty());
}

#[test]
fn generated_by_parses_on_a_protocol_member() {
    let mut m =
        parse_ok("protocol Schema {\n    @generated_by(derive_schema)\n    fn shape() -> int\n}\n");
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
    let mut m = parse_ok("struct S {\n    @skip\n    a: int\n}\nenum E {\n    @skip\n    A\n}\n");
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
    let f = macro_fn("@macro\nfn m() -> int {\n    return @quote: 1 + 2\n}\n");
    let e = returned(&f.body);
    let ExprKind::Quote(q) = &e.kind else {
        panic!("expected a quote, got {:?}", e.kind);
    };
    assert_eq!(q.body.len(), 1);
    assert!(matches!(q.body[0].kind, StmtKind::Expr(_)));

    let f = macro_fn(
        "@macro\nfn m() -> int {\n    return @quote {\n        fn shape() -> int {\n            return 1\n        }\n    }\n}\n",
    );
    let e = returned(&f.body);
    let ExprKind::Quote(q) = &e.kind else {
        panic!("expected a quote, got {:?}", e.kind);
    };
    assert!(matches!(q.body[0].kind, StmtKind::Fn(_)));
}

#[test]
fn holes_parse_three_forms() {
    let f = macro_fn(
        "@macro\nfn m() -> int {\n    return @quote: [$(1), $(xs...), $name, $(1 + 2)]\n}\n",
    );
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
    assert!(holes[1].0);
    assert_eq!(holes[2], (false, &ExprKind::Ident("name".into())));
    assert!(!holes[3].0);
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
    let f = macro_fn("@macro\n@generated_by(derive_schema)\nfn f() -> int {\n    return 1\n}\n");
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
    let e = parse_err("@macro\nfn m() -> int {\n    return @quote: @quote: 1\n}\n");
    assert!(e.message.contains("nested"), "{}", e.message);
}

#[test]
fn an_attribute_name_is_one_identifier() {
    // Every `@name` is a macro call, so a name carries no namespace: `@rename("wire")` is one
    // attribute named `rename`.
    let mut m = parse_ok("struct S {\n    @rename(\"wire\")\n    a: int\n}\n");
    let StmtKind::Struct { fields, .. } = m.stmts.remove(0).kind else {
        panic!("expected a struct");
    };
    assert_eq!(fields[0].attrs.len(), 1);
    assert_eq!(fields[0].attrs[0].name, "rename");
    assert_eq!(fields[0].attrs[0].args.len(), 1, "the argument is kept");
}

#[test]
fn an_attribute_may_decorate_a_struct_or_enum_declaration() {
    let mut m = parse_ok(
        "@rename_all(\"camelCase\")\nstruct S {\n    a: int\n}\n\
         @rename_all(\"camelCase\")\nenum E {\n    A\n}\n",
    );
    let StmtKind::Struct { attrs, .. } = m.stmts.remove(0).kind else {
        panic!("expected a struct");
    };
    assert_eq!(attrs.len(), 1);
    assert_eq!(attrs[0].name, "rename_all");
    let StmtKind::Enum { attrs, .. } = m.stmts.remove(0).kind else {
        panic!("expected an enum");
    };
    assert_eq!(attrs[0].name, "rename_all");
}

#[test]
fn a_dotted_attribute_name_is_a_parse_error() {
    // `@a.b` is not an attribute and not a macro call: after the name a call needs `(`.
    let e = parse_err("@a.b\nfn f() {}\n");
    assert!(e.message.contains("("), "{}", e.message);
}

#[test]
fn an_attribute_before_an_import_is_still_refused() {
    // Only `fn`, `struct` and `enum` take attributes at module level; the message names them.
    let e = parse_err("@skip\nimport x from y\n");
    assert!(e.message.contains("struct"), "{}", e.message);
    assert!(e.message.contains("enum"), "{}", e.message);
}

/// The chars `range` of `text`.
fn chars_of(text: &str, range: TextRange) -> String {
    text.chars()
        .skip(range.0 as usize)
        .take((range.1 - range.0) as usize)
        .collect()
}

/// `src` as the module graph parses it: with its source text.
fn parse_source(src: &str) -> Module {
    parse_module_source(src, 0, &|_| false)
        .unwrap_or_else(|e| panic!("parse failed: {e:?}\n{src}"))
        .0
}

/// The value of the `x := …` that ends `src`.
fn last_value(src: &str) -> Expr {
    match parse_source(src).stmts.pop().expect("a statement").kind {
        StmtKind::Let { value, .. } => value,
        other => panic!("expected a let, got {other:?}"),
    }
}

fn quote_of(e: Expr) -> Quote {
    match e.kind {
        ExprKind::Quote(q) => *q,
        other => panic!("expected a quote, got {other:?}"),
    }
}

/// Every expression of `body` has a range in `source`, and the text there parses to the same kind
/// of expression.
fn every_node_has_its_text(body: &mut [crate::ast::Stmt], source: &SourceText, at: &str) {
    crate::ast::visit_exprs_in_block_all(body, &mut |e| {
        let range = source
            .nodes
            .iter()
            .find(|(id, _)| id.0 == e.id.0)
            .unwrap_or_else(|| panic!("{at}: no range for {e:?}"))
            .1;
        let text = chars_of(&source.text, range);
        let alone = quote_of(last_value(&format!("x := @quote: ({text}\n)\n")));
        let StmtKind::Expr(again) = &alone.body[0].kind else {
            panic!("{at}: `{text}` is no expression");
        };
        assert_eq!(
            std::mem::discriminant(&again.kind),
            std::mem::discriminant(&e.kind),
            "{at}: `{text}` for {e:?}"
        );
        true
    });
}

#[test]
fn quoted_code_keeps_its_source_text_and_hole_ranges() {
    // (the code, its holes in source order)
    let shapes: [(&str, &[&str]); 8] = [
        ("fn(x: int) -> int: x + $(e)", &["$(e)"]),
        ("[x * 2 for x in $(e) if x > $n]", &["$(e)", "$n"]),
        ("\"v={$(e)}\"", &["$(e)"]),
        ("\"é{\"b{$(e)}\"}{x:>{$w}}\"", &["$(e)", "$w"]),
        ("a + $(e)  # not part of it", &["$(e)"]),
        ("f(\n    $(xs...), # kept\n    k=1,\n)", &["$(xs...)"]),
        ("(a ?? $(e)) * b?.c[$(i)]", &["$(e)", "$(i)"]),
        ("not (1 < a < $n) or xs[1..][-k](z)!= g[int](y)?", &["$n"]),
    ];
    for (code, holes) in shapes {
        let text = code.strip_suffix("  # not part of it").unwrap_or(code);
        let deeper = code.replace('\n', "\n    ");
        let one_line = quote_of(last_value(&format!("x := @quote: {code}\n")));
        let indented = quote_of(last_value(&format!(
            "x := @quote {{  # opens\n    # above\n    a := 1\n\n    {deeper}\n    b := 2\n}}\n"
        )));
        let call = quote_of(last_value(&format!("x := @quote: @m(0, {code}\n)\n")));
        let StmtKind::Expr(call) = call.body.into_iter().next().expect("a call").kind else {
            panic!("expected an expression");
        };
        let ExprKind::MacroCall {
            mut args,
            mut arg_sources,
            ..
        } = call.kind
        else {
            panic!("expected a macro call");
        };
        assert_eq!(arg_sources.len(), 2);
        let arg = crate::ast::Stmt {
            span: args[1].span,
            kind: StmtKind::Expr(args.remove(1)),
        };
        for (at, want, mut body, source) in [
            ("one line", text.to_string(), one_line.body, one_line.source),
            (
                "indented",
                format!("a := 1\n\n{code}\nb := 2"),
                indented.body,
                indented.source,
            ),
            ("argument", text.to_string(), vec![arg], arg_sources.pop()),
        ] {
            let at = format!("{at} `{code}`");
            let source = source.unwrap_or_else(|| panic!("{at}: no source"));
            assert_eq!(source.text, want, "{at}");
            let found: Vec<String> = source
                .holes
                .iter()
                .map(|r| chars_of(&source.text, *r))
                .collect();
            assert_eq!(found, holes, "{at}");
            every_node_has_its_text(&mut body, &source, &at);
        }
    }
}

#[test]
fn a_quoted_statement_keeps_its_source_text() {
    let src = "x := @quote {\r\n    fn m(self) -> int {\r\n        \
               t := match a {\r\n            1: \"\"\"p\r\n    q\"\"\"\r\n            _: $(e)\r\n        }\r\n        \
               v := f() else err { return 0 }  # c\r\n        \
               if t: g() else: h()\r\n        \
               for i, j in xs { t += i }\r\n        \
               a, b = b, a\r\n        \
               return t, v\r\n    }\r\n}\r\n";
    let mut quote = quote_of(last_value(src));
    let source = quote.source.take().expect("a source");
    assert_eq!(
        source.text,
        "fn m(self) -> int {\n    t := match a {\n        1: \"\"\"p\n    q\"\"\"\n        _: $(e)\n    }\n    \
         v := f() else err { return 0 }  # c\n    if t: g() else: h()\n    for i, j in xs { t += i }\n    \
         a, b = b, a\n    return t, v\n}",
        "the quote's own indentation goes away, a literal's does not"
    );
    let stmts: Vec<String> = source
        .stmts
        .iter()
        .map(|(_, r)| chars_of(&source.text, *r))
        .collect();
    assert_eq!(
        stmts[..8],
        [
            "t := match a {\n        1: \"\"\"p\n    q\"\"\"\n        _: $(e)\n    }",
            "return 0",
            "v := f() else err { return 0 }",
            "g()",
            "if t: g() else: h()",
            "t += i",
            "for i, j in xs { t += i }",
            "a, b = b, a",
        ]
    );
    assert_eq!(stmts[9], source.text, "the whole fn");
    let StmtKind::Fn(f) = &quote.body[0].kind else {
        panic!("expected a fn");
    };
    for stmt in &f.body {
        assert!(source.stmts.iter().any(|(at, _)| *at == stmt.span));
    }
    let text_of = |e: &Expr| {
        let found = source.nodes.iter().find(|(id, _)| id.0 == e.id.0);
        chars_of(&source.text, found.expect("a range").1)
    };
    let StmtKind::Let { value, .. } = &f.body[1].kind else {
        panic!("expected a let");
    };
    assert_eq!(text_of(value), "f() else err { return 0 }");
    let StmtKind::Expr(value) = &f.body[2].kind else {
        panic!("expected an expression");
    };
    assert_eq!(text_of(value), "if t: g() else: h()");
    let StmtKind::Assign { target, value, .. } = &f.body[4].kind else {
        panic!("expected an assignment");
    };
    assert_eq!(
        (text_of(target), text_of(value)),
        ("a, b".into(), "b, a".into())
    );
}

#[test]
fn a_rejected_reading_leaves_no_second_hole() {
    // `?.fs[…]` is read as an indexed call first, then again as a subscript.
    let quote = quote_of(last_value("x := @quote: h?.fs[$(i)] + $j\n"));
    let source = quote.source.expect("a source");
    let found: Vec<String> = source
        .holes
        .iter()
        .map(|r| chars_of(&source.text, *r))
        .collect();
    assert_eq!(found, ["$(i)", "$j"]);
}

#[test]
fn a_field_default_keeps_its_source_text() {
    let mut m =
        parse_source("struct S {\n    a: int\n    b: fn(int) -> int = fn(x): x + 1  # c\n}\n");
    let StmtKind::Struct { fields, .. } = m.stmts.remove(0).kind else {
        panic!("expected a struct");
    };
    assert!(fields[0].default_source.is_none());
    let source = fields[1].default_source.as_ref().expect("a source");
    assert_eq!(source.text, "fn(x): x + 1");
    assert!(source.holes.is_empty());
}
