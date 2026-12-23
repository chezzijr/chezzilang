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
        arg_sources: Vec::new(),
        span: Span {
            line: 1,
            col: 1,
            file: 7,
        },
    }
}

/// Decode `text` as macro `m`'s result at the [`call`] site.
fn decode_at(text: &str) -> Result<Expr, String> {
    match decode_result_at(text)? {
        Decoded::Expr(e) => Ok(e),
        Decoded::Block(_) => Err("expected an expression result, got a block".to_string()),
        Decoded::Member(_) | Decoded::Members(_) => {
            Err("expected an expression result, got a member".to_string())
        }
        Decoded::Attr(_) | Decoded::Attrs(_) => {
            Err("expected an expression result, got an attribute".to_string())
        }
    }
}

/// Decode `text` as any result (an expression or a statement block).
fn decode_result_at(text: &str) -> Result<Decoded, String> {
    let c = call();
    let mut splice = Splice {
        templates: &crate::desugar::Templates::new(),
        fresh: &mut Fresh::default(),
        text: String::new(),
    };
    decode(text, c.span, &c.name, &mut splice)
}

#[test]
fn decodes_a_binary_and_keeps_every_span() {
    let text = "(binary 4:20 |+| (int 4:20 1) (ident 4:24 |x|))";
    let e = decode_at(text).expect("decodes");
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
    let e = decode_at("(str 1:2 |a\\|b\\n|)").expect("decodes");
    let ExprKind::Str(s) = &e.kind else {
        panic!("expected Str")
    };
    assert_eq!(s, "a|b\n");
}

#[test]
fn decodes_nested_lists_and_calls() {
    let text = "(call 1:1 (ident 1:1 |f|) 2 (int 1:3 1) (list 1:5 1 (int 1:6 2)))";
    let e = decode_at(text).expect("decodes");
    let ExprKind::Call { args, .. } = &e.kind else {
        panic!("expected Call")
    };
    assert_eq!(args.len(), 2);
    assert!(matches!(&args[1].kind, ExprKind::List(xs, None) if xs.len() == 1));
}

#[test]
fn decodes_a_block_body_and_keeps_statement_order() {
    let text = "(block 2:3 3 (stmt-let |out| (int 2:3 1)) (stmt-ret 1 (ident 2:3 |out|)) \
                (stmt-plain (int 2:3 2)))";
    let Decoded::Block(stmts) = decode_result_at(text).expect("decodes") else {
        panic!("expected a block")
    };
    assert_eq!(stmts.len(), 3);
    assert!(matches!(stmts[0].kind, StmtKind::Let { .. }));
    assert!(matches!(stmts[1].kind, StmtKind::Return(Some(_))));
    assert!(matches!(stmts[2].kind, StmtKind::Expr(_)));
    assert_eq!(
        stmts[0].span.line, 2,
        "the block's span reaches its statements"
    );
}

#[test]
fn a_bare_return_decodes_as_a_ret_with_no_value() {
    let Decoded::Block(stmts) = decode_result_at("(block 1:1 1 (stmt-ret 0))").expect("decodes")
    else {
        panic!("expected a block")
    };
    assert!(matches!(stmts[0].kind, StmtKind::Return(None)));
}

#[test]
fn a_block_is_refused_as_a_nested_expression() {
    let e = decode_at("(try 1:1 (block 1:1 1 (stmt-ret 0)))").expect_err("nested block");
    assert!(e.contains("generated member body"), "{e}");
}

#[test]
fn trailing_data_is_refused() {
    let e = decode_at("(int 1:1 1) junk").expect_err("trailing data");
    assert!(e.contains("trailing data"), "{e}");
}

#[test]
fn an_unknown_operator_is_refused() {
    let e = decode_at("(binary 1:1 |@| (int 1:1 1) (int 1:1 2))").expect_err("bad op");
    assert!(e.contains("unknown binary operator"), "{e}");
}

// ----- splice freshening (item 5) -----------------------------------------------------------

/// Every `match` arm binder name in `e`, in walk order.
fn binder_names(e: &mut Expr) -> Vec<String> {
    let mut out = Vec::new();
    let mut walk = |x: &mut Expr| {
        if let ExprKind::Match { arms, .. } = &x.kind {
            for arm in arms {
                if let Pattern::Variant { bindings, .. } = &arm.pattern {
                    for binding in bindings {
                        if let Pattern::Ident(name, ..) = binding {
                            out.push(name.clone());
                        }
                    }
                }
            }
        }
        true
    };
    crate::ast::visit_exprs(e, &mut walk);
    out
}

/// Every `Ident` name in `e`, in walk order.
fn ident_names(e: &mut Expr) -> Vec<String> {
    let mut out = Vec::new();
    let mut walk = |x: &mut Expr| {
        if let ExprKind::Ident(name) = &x.kind {
            out.push(name.clone());
        }
        true
    };
    crate::ast::visit_exprs(e, &mut walk);
    out
}

/// A match binding the gensym-marked `value$1`, body referencing it and a plain `value`.
fn gensym_match_wire() -> &'static str {
    "(match 1:1 (ident 1:5 |s|) 1 (arm (variant |E| |Some| 1 |value$1|) \
     (binary 1:9 |+| (ident 1:9 |value$1|) (ident 1:13 |value|))))"
}

#[test]
fn a_gensym_binder_is_freshened_and_its_refs_follow() {
    let mut e = decode_at(gensym_match_wire()).expect("decodes");
    let mut counter = 0u32;
    super::freshen::freshen_binders(&mut e, &mut counter);
    assert_eq!(binder_names(&mut e), ["value$1$0"]);
    // The binder's own ref follows; the plain same-base ref (a hole's user name) does not.
    assert_eq!(ident_names(&mut e), ["s", "value$1$0", "value"]);
    assert_eq!(counter, 1);
}

#[test]
fn a_plain_binder_is_not_freshened() {
    // Capture-by-spelling is the documented contract for plain names: renaming a binder renames
    // a capturing hole's same-spelled ref too, so it cannot fix anything (freshen.rs module doc).
    let text = "(match 1:1 (ident 1:5 |s|) 1 (arm (variant |E| |Some| 1 |value|) \
              (binary 1:9 |+| (ident 1:9 |value|) (ident 1:13 |value|))))";
    let mut e = decode_at(text).expect("decodes");
    let mut counter = 0u32;
    super::freshen::freshen_binders(&mut e, &mut counter);
    assert_eq!(binder_names(&mut e), ["value"]);
    assert_eq!(ident_names(&mut e), ["s", "value", "value"]);
    assert_eq!(counter, 0);
}

#[test]
fn nested_same_spelling_gensym_binders_shadow_by_scope() {
    // Outer arm binds `tmp$1`; its body adds an inner match (binding `tmp$1` again, as a repeated
    // counter mint would) and then references the OUTER binder.
    let text = "(match 1:1 (ident 1:5 |o|) 1 (arm (variant |E| |Some| 1 |tmp$1|) \
        (binary 1:9 |+| \
          (match 1:11 (ident 1:17 |i|) 1 (arm (variant |E| |Some| 1 |tmp$1|) (ident 1:23 |tmp$1|))) \
          (ident 1:27 |tmp$1|))))";
    let mut e = decode_at(text).expect("decodes");
    let mut counter = 0u32;
    super::freshen::freshen_binders(&mut e, &mut counter);
    assert_eq!(binder_names(&mut e), ["tmp$1$0", "tmp$1$1"]);
    // Walk order: outer scrutinee, inner scrutinee, inner ref (inner binder), outer ref.
    assert_eq!(ident_names(&mut e), ["o", "i", "tmp$1$1", "tmp$1$0"]);
}

#[test]
fn a_shared_freshen_counter_never_repeats_a_name_across_trees() {
    let mut counter = 0u32;
    let mut names = Vec::new();
    for _ in 0..2 {
        let mut e = decode_at(gensym_match_wire()).expect("decodes");
        super::freshen::freshen_binders(&mut e, &mut counter);
        names.extend(binder_names(&mut e));
    }
    assert_eq!(names, ["value$1$0", "value$1$1"]);
}

#[test]
fn a_gensym_let_binder_in_a_block_is_freshened_and_later_refs_follow() {
    // A block's `let` binders are visited in order: a `$`-marked one is renamed and the statements
    // after it follow; a plain binder keeps its spelling by contract.
    let text = "(block 1:1 3 \
                (stmt-let |out| (int 1:1 1)) \
                (stmt-let |tmp$1| (int 1:1 1)) \
                (stmt-ret 1 (ident 1:1 |tmp$1|)))";
    let Decoded::Block(mut stmts) = decode_result_at(text).expect("decodes") else {
        panic!("expected a block")
    };
    let mut counter = 0u32;
    super::freshen::freshen_statements(&mut stmts, &mut counter);
    let StmtKind::Let {
        target: Pattern::Ident(plain, ..),
        ..
    } = &stmts[0].kind
    else {
        panic!("expected a let")
    };
    assert_eq!(plain, "out");
    let StmtKind::Let {
        target: Pattern::Ident(gensym, ..),
        ..
    } = &stmts[1].kind
    else {
        panic!("expected a let")
    };
    assert_eq!(gensym, "tmp$1$0");
    let StmtKind::Return(Some(e)) = &stmts[2].kind else {
        panic!("expected a return")
    };
    let ExprKind::Ident(reference) = &e.kind else {
        panic!("expected an ident")
    };
    assert_eq!(reference, "tmp$1$0");
}

#[test]
fn two_sites_of_one_gensym_macro_splice_distinct_binders() {
    // Each site runs in a fresh VM, so its Chezzi gensym counter restarts and both sites mint
    // `value$1`; splice freshening (one counter per expansion run) separates them.
    let src = "import std.meta\n\
        import Expr, Span, ExprKind, Pat, Arm from std.meta\n\
        enum ProbeChoice:\n    Some(int)\n    Empty\n\
        fn gensym_name(prefix: str) -> str:\n    \
            match std.meta.gensym(prefix).kind:\n        \
            ExprKind.Ident(n):\n            return n\n        \
            _:\n            return prefix\n\
        @macro\n\
        fn probe_match(scrut: Expr, hole: Expr) -> Expr:\n    \
            bind := gensym_name(\"value\")\n    \
            body := @quote: $(std.meta.ident(bind)) + $(hole)\n    \
            zero := @quote: 0\n    \
            arms: List[Arm] = [\n        \
                Arm(Pat.Variant(\"ProbeChoice\", \"Some\", [bind]), body),\n        \
                Arm(Pat.Variant(\"ProbeChoice\", \"Empty\", []), zero)\n    ]\n    \
            return Expr(Span(0, 0), ExprKind.Match(scrut, arms))\n\
        a := @probe_match(ProbeChoice.Some(1), 5)\n\
        b := @probe_match(ProbeChoice.Some(2), 6)\n";
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    let mut graph = super::build_graph(&entry, None, None, None).expect("expands");
    let entry_idx = graph.modules.len() - 1;
    let mut names = Vec::new();
    let mut walk = |x: &mut Expr| {
        if let ExprKind::Match { arms, .. } = &x.kind {
            for arm in arms {
                if let Pattern::Variant { bindings, .. } = &arm.pattern {
                    for binding in bindings {
                        if let Pattern::Ident(name, ..) = binding {
                            names.push(name.clone());
                        }
                    }
                }
            }
        }
        true
    };
    crate::ast::visit_exprs_in_block(&mut graph.modules[entry_idx].ast.stmts, &mut walk);
    assert_eq!(names.len(), 2, "one binder per site: {names:?}");
    assert_ne!(
        names[0], names[1],
        "sites must not share a binder name: {names:?}"
    );
    assert!(names.iter().all(|n| n.contains('$')), "{names:?}");
    assert!(
        names.iter().all(|n| n != "value$1"),
        "unfreshened mint leaked: {names:?}"
    );
}

// ----- expansion refusals -------------------------------------------------------------------

/// Resolve + expand `src` as an entry file on disk (the production path) and return the message.
fn expand_err(src: &str) -> String {
    expand_res(src).message
}

/// Resolve + expand `src` and return the error (for tests that assert its span).
fn expand_res(src: &str) -> crate::resolver::ResolveError {
    let dir = crate::test_support::TmpDir::new();
    // The module that the `tests/chz/macro` proofs import.
    dir.write(
        "value_lib.chz",
        include_str!("../../tests/chz/macro/value_lib.chz"),
    );
    let entry = dir.write("main.chz", src);
    match super::build_graph(&entry, None, None, None) {
        Ok(_) => panic!("expected an expansion error"),
        Err(e) => e,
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
    let e = match super::build_graph(&entry, None, None, None) {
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
fn a_cyclic_embed_chain_terminates_and_is_rejected_cleanly() {
    // Two protocols embed each other and one type lists both, each marking a generated member.
    // Expansion's listing reduction must reach a fixed point (the drop set only grows, bounded by
    // the protocol count) instead of spinning on the cycle; the front end then reports the cycle by
    // name. This guards T31's supertrait-consistent reduction: a hang is the failure.
    let e = expand_res(
        "import std.meta\n\
         import Item from std.meta\n\
         protocol A(B):\n    \
             @generated_by(m)\n    \
             fn f() -> int\n\
         protocol B(A):\n    \
             @generated_by(m)\n    \
             fn g() -> int\n\
         struct S(A, B):\n    x: int\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
             return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(0))\n",
    );
    assert!(
        e.message.contains("cyclic protocol embedding"),
        "{}",
        e.message
    );
}

#[test]
fn an_infinite_macro_stops_at_the_fuel_limit() {
    let e = expand_err(
        "import std.meta\n@macro\nfn forever() -> std.meta.Expr:\n    n := 0\n    while true:\n        n = n + 1\n    return @quote: n\nprint(@forever())\n",
    );
    assert!(e.contains("step budget"), "{e}");
}

#[test]
fn a_compile_error_points_at_the_span_it_names() {
    // The field `bad` is on line 7, column 5: a bad generated field type must error THERE, not on
    // the protocol member that triggered the derive.
    let src = "import std.meta\nimport Item from std.meta\nprotocol P:\n    @generated_by(m)\n    fn f() -> int\nstruct S(P):\n    bad: int\n@macro\nfn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    match item:\n        Item.Struct(s):\n            return std.meta.compile_error(\"bad field\", s.fields[0].span)\n        Item.Enum(_):\n            return std.meta.compile_error(\"bad item\", sig.span)\n";
    let e = expand_res(src);
    assert!(e.message.contains("bad field"), "{}", e.message);
    assert_eq!((e.span.line, e.span.col), (7, 5), "the field's own span");
}

#[test]
fn a_compile_error_without_a_real_span_points_at_the_invocation() {
    // `Span(0, 0)` is a synthesized span; the diagnostic falls back to the call.
    let src = "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return std.meta.compile_error(\"no span\", std.meta.Span(0, 0))\nprint(@m())\n";
    let e = expand_res(src);
    assert!(e.message.contains("no span"), "{}", e.message);
    assert_eq!(e.span.line, 5, "falls back to the invocation's line");
}

#[test]
fn a_binder_named_like_a_meta_import_does_not_break_the_quote() {
    // The runner spells std.meta as `$meta`, which no Chezzi binding can shadow.
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "import Expr, Span, ExprKind from std.meta\n@macro\nfn m(Span: Expr) -> Expr:\n    return @quote: 1 + 2\nprint(@m(1))\n",
    );
    super::build_graph(&entry, None, None, None)
        .expect("a binder named like a meta import must not shadow the runner's alias");
}

#[test]
fn expanding_one_file_twice_in_one_process_reports_the_same_lines() {
    // The fresh-name counter is per `expand()` run, so a second expansion in the SAME process must
    // reproduce the first line for line. A process-wide counter would keep counting and diverge.
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        include_str!("../../tests/fixtures/expand_gensym.chz"),
    );
    let mut first: Vec<String> = Vec::new();
    super::build_graph_report(&entry, None, None, None, &mut |line| {
        first.push(line.to_string())
    })
    .expect("expands");
    let mut second: Vec<String> = Vec::new();
    super::build_graph_report(&entry, None, None, None, &mut |line| {
        second.push(line.to_string())
    })
    .expect("expands again");
    assert!(!first.is_empty(), "the fixture must expand to something");
    assert_eq!(
        first, second,
        "two expansions of one file must report identical lines"
    );
    // The report renders the macro's RETURNED source, so it shows the pre-splice `v$1`; splice
    // freshening names are read off the SPLICED tree, where a process-wide counter would show.
    let mut spliced = Vec::new();
    for _ in 0..2 {
        let mut graph = super::build_graph(&entry, None, None, None).expect("expands");
        let last = graph.modules.len() - 1;
        let mut names = Vec::new();
        visit_exprs_in_block(&mut graph.modules[last].ast.stmts, &mut |x| {
            if let ExprKind::Match { arms, .. } = &x.kind {
                for arm in arms {
                    if let Pattern::Variant { bindings, .. } = &arm.pattern {
                        for b in bindings {
                            if let Pattern::Ident(n, ..) = b {
                                names.push(n.clone());
                            }
                        }
                    }
                }
            }
            true
        });
        spliced.push(names);
    }
    assert_eq!(
        spliced[0],
        ["v$1$0", "v$1$1"],
        "the fixture must exercise the freshen counter"
    );
    assert_eq!(
        spliced[0], spliced[1],
        "spliced binder names must be stable across runs"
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
fn every_sandboxed_module_is_refused_with_its_reason() {
    // Derived from the owner table, never mirrored: a module added there is covered here.
    for &(module, reason) in super::SANDBOXED_MODULES {
        let e = expand_err(&format!(
            "import std.meta\nimport std.{module}\n@macro\nfn m() -> std.meta.Expr:\n    \
             {module}.anything()\n    return @quote: 1\nprint(@m())\n"
        ));
        assert!(
            e.contains(&format!("may not use `std.{module}`")),
            "{module}: {e}"
        );
        assert!(
            e.contains(reason),
            "{module} must name its reason `{reason}`: {e}"
        );
        // A from-import binds the member instead of the module; the binding is what is refused.
        let e = expand_err(&format!(
            "import std.meta\nimport anything from std.{module}\n@macro\nfn m() -> std.meta.Expr:\n    \
             anything()\n    return @quote: 1\nprint(@m())\n"
        ));
        assert!(
            e.contains(&format!("`std.{module}`")),
            "{module} (from-import): {e}"
        );
        assert!(e.contains(reason), "{module} (from-import): {e}");
    }
}

/// The ban follows the declaration, whatever the spelling: a full path, or another module's import.
#[test]
fn a_sandboxed_member_is_refused_through_every_spelling() {
    let front = "import run_bytes, run_bytes as go from std.process\n";
    let outer = "import run_bytes, go from front\n";
    for (import, call) in [
        ("import run_bytes from std.process", "run_bytes"),
        ("import std.process", "process.run_bytes"),
        ("import std.process", "std.process.run_bytes"),
        ("import std.process as p", "p.run_bytes"),
        ("import process from std", "process.run_bytes"),
        ("import run_bytes from front", "run_bytes"),
        ("import run_bytes as r from front", "r"),
        ("import go from front", "go"),
        ("import front", "front.run_bytes"),
        ("import front", "front.go"),
        ("import front as f", "f.go"),
        ("import pkg.front", "pkg.front.go"),
        ("import go from outer", "go"),
        ("import outer", "outer.run_bytes"),
    ] {
        for body in [format!("_ := {call}(\"true\")"), format!("_f := {call}")] {
            let mac = format!(
                "import std.meta\n{import}\n@macro\nfn m() -> std.meta.Expr:\n    {body}\n    \
                 return @quote: 1\n"
            );
            let e = expand_files_err(&[
                ("front.chz", front),
                ("pkg/front.chz", front),
                ("outer.chz", outer),
                ("mac.chz", &mac),
                ("main.chz", "import m from mac\nprint(@m())\n"),
            ]);
            assert!(
                e.message.contains("may not use `std.process`"),
                "{import} / {body}: {}",
                e.message
            );
            assert_eq!(e.span.line, 5, "{import} / {body}");
        }
    }
}

#[test]
fn a_project_module_named_like_a_sandboxed_one_is_not_refused() {
    // `import os` is the user's own `os.chz`; only `std.os` is sandboxed. A guard that matched a
    // single-segment path used to index `path[1]` here and panic the compiler. The import is unused
    // by the macro, so the only rule in play is the sandbox's: it must not fire.
    let dir = crate::test_support::TmpDir::new();
    dir.write("os.chz", "fn here() -> str:\n    return \"mine\"\n");
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport os\n@macro\nfn m() -> std.meta.Expr:\n    \
         return @quote: 3\nprint(@m())\n",
    );
    super::build_graph(&entry, None, None, None)
        .expect("a project module named `os` is not std.os");
}

#[test]
fn a_project_module_named_like_a_sandboxed_one_may_provide_members() {
    // The same rule for a from-import: `import here from os` is the project module, not std.os.
    let dir = crate::test_support::TmpDir::new();
    dir.write("os.chz", "fn here() -> str:\n    return \"mine\"\n");
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport here from os\n@macro\nfn m() -> std.meta.Expr:\n    \
         return @quote: 3\nprint(@m())\n",
    );
    super::build_graph(&entry, None, None, None)
        .expect("a from-import of a project module is not std");
}

#[test]
fn a_pure_std_module_is_allowed_in_a_macro() {
    // Purity is the rule: a deterministic in-memory module such as `std.json` is usable.
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport std.json\n@macro\nfn m() -> std.meta.Expr:\n    \
         n := json.parse(\"7\")\n    return @quote: 3\nprint(@m())\n",
    );
    super::build_graph(&entry, None, None, None).expect("std.json is pure, so a macro may use it");
}

#[test]
fn a_reached_default_or_destructured_binding_stays_in_the_sandbox() {
    for decls in [
        "fn h(a: str? = os.getenv(\"X\")) -> int:\n    return 1\n",
        "P, _Q := (os.getenv(\"X\"), 1)\nfn h() -> int:\n    _p := P\n    return 1\n",
    ] {
        let e = expand_res(&format!(
            "import std.meta\nimport os from std\n{decls}\
             @macro\nfn m() -> std.meta.Expr:\n    _n := h()\n    return @quote: 1\nprint(@m())\n"
        ));
        assert!(e.message.contains("may not use `std.os`"), "{}", e.message);
        assert_eq!(e.span.line, 3, "{}", e.message);
    }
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
    super::build_graph(&entry, None, None, None).expect("70 one-shot expansions must succeed");
}

#[test]
fn a_macro_call_in_another_module_expands() {
    let mut graph = expand_files(&[
        (
            "lib.chz",
            "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return @quote: 1\nfn use_it() -> int:\n    return @m()\n",
        ),
        ("main.chz", "import lib\nprint(lib.use_it())\n"),
    ])
    .expect("a macro call in an imported module expands");
    for module in &mut graph.modules {
        assert!(
            outer_calls(&mut module.ast.stmts).is_empty(),
            "a call is left"
        );
    }
    crate::checker::check_graph(&graph).expect("the program checks");
}

// ----- @generated_by refusals ---------------------------------------------------------------

#[test]
fn generated_by_needs_a_macro_name() {
    let e = expand_err("import std.meta\nprotocol P:\n    @generated_by\n    fn f() -> int\n");
    assert!(e.contains("needs a macro name"), "{e}");
}

#[test]
fn a_fieldless_struct_does_not_need_the_field_view() {
    // Only the views a job actually builds are required: `Field` is not imported here.
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "import Item, Member, Struct, TypeExpr, Span, Expr, ExprKind from std.meta\n\
         protocol P:\n    @generated_by(m)\n    fn f() -> int\n\
         struct S(P):\n    fn g() -> int:\n        return 1\n\
         @macro\n\
         fn m(sig: Member, item: Item) -> Expr:\n    return Expr(Span(0, 0), ExprKind.Int(1))\n",
    );
    super::build_graph(&entry, None, None, None).expect("a fieldless item builds no Field");
}

#[test]
fn a_generic_protocol_binds_the_listing_arguments() {
    // T34 (D37-revised): the old refusal is replaced by BINDING. `S(P[int])` generates `fn f() -> T`
    // with `T := int`, so the spliced member is concrete and the type conforms.
    let src = "import std.meta\n\
               import Item from std.meta\n\
               protocol P[T]:\n    @generated_by(m)\n    fn f() -> T\n\
               struct S(P[int]):\n    fn g() -> int:\n        return 1\n\
               @macro\n\
               fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    return @quote: 1\n";
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    let graph = super::build_graph(&entry, None, None, None).expect("a generic protocol binds now");
    let last = graph.modules.len() - 1;
    let mut ret = None;
    for stmt in &graph.modules[last].ast.stmts {
        if let StmtKind::Struct { methods, .. } = &stmt.kind
            && let Some(f) = methods.iter().find(|m| m.name == "f")
        {
            ret = f.ret.clone();
        }
    }
    assert!(
        matches!(&ret, Some(Type::Named { name, .. }) if name == "int"),
        "the spliced return must be `int`, found {ret:?}"
    );
    crate::checker::check_graph(&graph).expect("S conforms to P[int] through the bound member");
}

#[test]
fn a_parameter_field_refuses_to_generate_build_at_the_field() {
    // A field whose text names one of the type's parameters is erased, so `build` cannot construct
    // it. The derive reports that AT THE FIELD (the user-override remedy is the named fix).
    let src = "import std.meta\n\
               import Item from std.meta\n\
               protocol Schema:\n    fn dump(self) -> int\n\
               protocol P:\n    @generated_by(m)\n    fn build(v: int) -> int\n\
               struct Holder[T: Schema](P):\n    item: T\n\
               @macro\n\
               fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
                   match item:\n        \
                       Item.Struct(s):\n            \
                           for f in s.fields:\n                \
                               if s.type_params.contains(f.ty.text):\n                    \
                                   return std.meta.compile_error(\"cannot construct erased type parameter '\" + f.ty.text + \"' for field '\" + f.name + \"'; write `build` yourself\", f.span)\n            \
                           return @quote: 1\n        \
                       Item.Enum(_):\n            return std.meta.compile_error(\"struct only\", sig.span)\n";
    let e = expand_res(src);
    assert!(
        e.message
            .contains("cannot construct erased type parameter 'T'"),
        "{}",
        e.message
    );
    assert!(e.message.contains("field 'item'"), "{}", e.message);
    assert_eq!((e.span.line, e.span.col), (9, 5), "the field's own span");
}

#[test]
fn an_unbounded_type_parameter_is_a_checker_error_naming_schema() {
    // `Holder[T]` (no `: Schema`) generates `dump` that delegates to the item; the missing bound is
    // the CHECKER's error, and it names the protocol the generated body needs.
    let e = check_err(
        "import std.meta\n\
         import Item from std.meta\n\
         protocol Schema:\n    @generated_by(m)\n    fn dump(self) -> int\n    fn build(v: int) -> int\n\
         fn dump_value[S: Schema](x: S) -> int:\n    return x.dump()\n\
         struct Holder[T](Schema):\n    item: T\n    fn build(v: int) -> int:\n        return v\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
             match item:\n        \
                 Item.Struct(s):\n            \
                     for f in s.fields:\n                \
                         if s.type_params.contains(f.ty.text):\n                    \
                             return @quote: dump_value(self.item)\n            \
                     return @quote: 1\n        \
                 Item.Enum(_):\n            return std.meta.compile_error(\"struct only\", sig.span)\n",
    );
    assert!(e.message.contains("Schema"), "{}", e.message);
}

// ----- returned members (T33) ----------------------------------------------------------------

#[test]
fn two_returned_members_with_one_name_are_refused_at_the_marked_member() {
    let e = expand_res(
        "import std.meta\n\
         import Item from std.meta\n\
         protocol P:\n    \
             @generated_by(m)\n    \
             fn dump(self) -> str\n\
         struct S(P):\n    x: int\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> List[std.meta.Member]:\n    \
             return @quote:\n        \
                 fn dump(self) -> str:\n            \
                     return \"a\"\n        \
                 fn dump(self) -> str:\n            \
                     return \"b\"\n",
    );
    assert!(
        e.message.contains("twice") || e.message.contains("duplicate"),
        "{}",
        e.message
    );
    assert_eq!(
        (e.span.line, e.span.col),
        (5, 8),
        "the marked member's span"
    );
}

// ----- a marking in another module (importable markers, T1) ----------------------------------

/// `codec.chz` — a dependency module owning a protocol whose member is generated by a macro that
/// lives beside it. This is the shape a std-owned `Schema` needs.
const CODEC_LIB: &str = "import std.meta\n\
     import Item from std.meta\n\
     protocol Schema:\n    \
         @generated_by(derive_schema)\n    \
         fn dump(self) -> str\n\
     @macro\n\
     fn derive_schema(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
         match item:\n        \
             Item.Struct(_):\n            \
                 return @quote: \"from codec\"\n        \
             Item.Enum(_):\n            \
                 return std.meta.compile_error(\"structs only\", sig.span)\n";

/// The `dump` method a struct carries after expansion, if any.
fn struct_method<'a>(
    graph: &'a crate::resolver::ModuleGraph,
    module: usize,
    ty: &str,
    method: &str,
) -> Option<&'a crate::ast::FnDecl> {
    graph.modules[module]
        .ast
        .stmts
        .iter()
        .find_map(|s| match &s.kind {
            StmtKind::Struct { name, methods, .. } if name == ty => {
                methods.iter().find(|m| m.name == method)
            }
            _ => None,
        })
}

#[test]
fn a_marking_in_another_module_generates_for_an_entry_type() {
    let dir = crate::test_support::TmpDir::new();
    dir.write("codec.chz", CODEC_LIB);
    let entry = dir.write(
        "main.chz",
        "import Schema from codec\nstruct User(Schema):\n    id: int\n",
    );
    let graph =
        super::build_graph(&entry, None, None, None).expect("the imported marking generates");
    let dump = struct_method(&graph, graph.modules.len() - 1, "User", "dump")
        .expect("the dep protocol's marked member is spliced into the entry type");
    assert!(
        matches!(dump.body.as_slice(), [s] if matches!(s.kind, StmtKind::Return(Some(_)))),
        "the macro ran and its body is spliced"
    );
    crate::checker::check_graph(&graph).expect("User conforms through the generated member");
}

#[test]
fn a_marking_no_entry_type_lists_is_inert() {
    // A dependency may mark a protocol that this program never lists: no splice, no error.
    let dir = crate::test_support::TmpDir::new();
    dir.write("codec.chz", CODEC_LIB);
    let entry = dir.write("main.chz", "import codec\nstruct Plain:\n    id: int\n");
    let graph = super::build_graph(&entry, None, None, None).expect("an unused marking is inert");
    assert!(struct_method(&graph, graph.modules.len() - 1, "Plain", "dump").is_none());
}

/// The string literal a struct's `dump` returns after expansion, if it has one.
fn struct_dump_str(
    graph: &crate::resolver::ModuleGraph,
    module: usize,
    ty: &str,
) -> Option<String> {
    struct_method_str(graph, module, ty, "dump")
}

/// The string literal a struct's `method` returns after expansion, if it has one.
fn struct_method_str(
    graph: &crate::resolver::ModuleGraph,
    module: usize,
    ty: &str,
    method: &str,
) -> Option<String> {
    let dump = struct_method(graph, module, ty, method)?;
    let [stmt] = dump.body.as_slice() else {
        return None;
    };
    let StmtKind::Return(Some(e)) = &stmt.kind else {
        return None;
    };
    match &e.kind {
        ExprKind::Str(s) => Some(s.clone()),
        _ => None,
    }
}

#[test]
fn a_local_and_an_imported_protocol_with_one_name_do_not_cross_trigger() {
    // T2 (D39): identity is the declaring module plus the declared name. The entry's own `Schema`
    // and `codec.Schema` are two protocols that happen to share a name; each listing type must get
    // its OWN marking's body, never the other's.
    let dir = crate::test_support::TmpDir::new();
    dir.write("codec.chz", CODEC_LIB);
    let entry = dir.write(
        "main.chz",
        "import std.meta\n\
         import Item from std.meta\n\
         import codec\n\
         protocol Schema:\n    \
             @generated_by(local_derive)\n    \
             fn dump(self) -> str\n\
         struct Local(Schema):\n    id: int\n\
         struct Imported(codec.Schema):\n    id: int\n\
         @macro\n\
         fn local_derive(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
             match item:\n        \
                 Item.Struct(_):\n            \
                     return @quote: \"from local\"\n        \
                 Item.Enum(_):\n            \
                     return std.meta.compile_error(\"structs only\", sig.span)\n",
    );
    let graph = super::build_graph(&entry, None, None, None).expect("both listings expand");
    let entry_idx = graph.modules.len() - 1;
    assert_eq!(
        struct_dump_str(&graph, entry_idx, "Local").as_deref(),
        Some("from local"),
        "the local listing gets the local marking's body"
    );
    assert_eq!(
        struct_dump_str(&graph, entry_idx, "Imported").as_deref(),
        Some("from codec"),
        "the dotted listing gets the imported marking's body"
    );
    crate::checker::check_graph(&graph).expect("both types conform to their own Schema");
}

#[test]
fn all_three_listing_spellings_trigger_an_imported_marking() {
    // T2: a bare from-import name, an alias, and a dotted module prefix all name the same imported
    // protocol, so all three trigger its marking.
    let dir = crate::test_support::TmpDir::new();
    dir.write("codec.chz", CODEC_LIB);
    let entry = dir.write(
        "main.chz",
        "import Schema from codec\n\
         import Schema as LibSchema from codec\n\
         import codec\n\
         struct ViaBare(Schema):\n    id: int\n\
         struct ViaAlias(LibSchema):\n    id: int\n\
         struct ViaDotted(codec.Schema):\n    id: int\n",
    );
    let graph = super::build_graph(&entry, None, None, None).expect("every spelling expands");
    let entry_idx = graph.modules.len() - 1;
    for ty in ["ViaBare", "ViaAlias", "ViaDotted"] {
        assert_eq!(
            struct_dump_str(&graph, entry_idx, ty).as_deref(),
            Some("from codec"),
            "{ty} must get the imported marking's body"
        );
    }
    crate::checker::check_graph(&graph).expect("every type conforms through the generated member");
}

#[test]
fn an_aliased_listing_matches_the_markings_declared_name_and_its_aliased_macro() {
    // T2/D40: the entry spells the protocol `S`, but the marking is matched by its DECLARED name
    // (`Schema` in `codec2`), and the macro the marking names is itself an alias in that module
    // (`derive_schema` for `derive_impl` in `impl`): it still resolves to its declared fn.
    let dir = crate::test_support::TmpDir::new();
    dir.write(
        "impl.chz",
        "import std.meta\n\
         import Item from std.meta\n\
         @macro\n\
         fn derive_impl(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
             match item:\n        \
                 Item.Struct(_):\n            \
                     return @quote: \"from impl\"\n        \
                 Item.Enum(_):\n            \
                     return std.meta.compile_error(\"structs only\", sig.span)\n",
    );
    dir.write(
        "codec2.chz",
        "import derive_impl as derive_schema from impl\n\
         protocol Schema:\n    \
             @generated_by(derive_schema)\n    \
             fn dump(self) -> str\n",
    );
    let entry = dir.write(
        "main.chz",
        "import Schema as S from codec2\nstruct User(S):\n    id: int\n",
    );
    let graph = super::build_graph(&entry, None, None, None).expect("the aliased listing expands");
    let entry_idx = graph.modules.len() - 1;
    assert_eq!(
        struct_dump_str(&graph, entry_idx, "User").as_deref(),
        Some("from impl"),
        "the marking's aliased macro resolves to its declared fn"
    );
    crate::checker::check_graph(&graph).expect("User conforms through the generated member");
}

// ----- the check graph across modules (importable markers, T3) ---------------------------------

/// A dependency owning a parent/child protocol pair, both marked: `Child` embeds `Base` in the
/// DEP module's scope.
const PARENT_LIB: &str = "import std.meta\n\
     import Item from std.meta\n\
     protocol Base:\n    \
         @generated_by(derive_base)\n    \
         fn dump(self) -> str\n\
     protocol Child(Base):\n    \
         @generated_by(derive_child)\n    \
         fn label(self) -> str\n\
     @macro\n\
     fn derive_base(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
         match item:\n        \
             Item.Struct(_):\n            \
                 return @quote: \"base\"\n        \
             Item.Enum(_):\n            \
                 return std.meta.compile_error(\"structs only\", sig.span)\n\
     @macro\n\
     fn derive_child(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
         match item:\n        \
             Item.Struct(_):\n            \
                 return @quote: \"child\"\n        \
             Item.Enum(_):\n            \
                 return std.meta.compile_error(\"structs only\", sig.span)\n";

#[test]
fn an_imported_mid_splice_listing_drops_with_its_child_from_the_check_graph() {
    // T3(1): while a generated member is mid-splice, the runner's check graph must drop the
    // listing of the imported NON-std protocol it belongs to — and the child listing with it
    // (T31's supertrait rule), or the runner check rejects a program that is fine. Generation
    // itself runs that check, so a successful expansion with both bodies spliced pins it.
    let dir = crate::test_support::TmpDir::new();
    dir.write("codec3.chz", PARENT_LIB);
    let entry = dir.write(
        "main.chz",
        "import Base, Child from codec3\nstruct User(Base, Child):\n    id: int\n",
    );
    let graph = super::build_graph(&entry, None, None, None)
        .expect("mid-splice imported listings drop from the check graph, child with parent");
    let entry_idx = graph.modules.len() - 1;
    assert_eq!(
        struct_method_str(&graph, entry_idx, "User", "dump").as_deref(),
        Some("base")
    );
    assert_eq!(
        struct_method_str(&graph, entry_idx, "User", "label").as_deref(),
        Some("child")
    );
    crate::checker::check_graph(&graph).expect("User conforms through both generated members");
}

#[test]
fn a_dotted_std_protocol_listing_stays_listed_in_the_macro_check_graph() {
    // T3(2): an imported STD protocol stays listed in the runner's check graph, so a helper in
    // the macro can use its derivation (here `Comparable`'s derived `<`). Dropping the listing
    // would make the helper's `<` a checker error inside the runner.
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport std.cmp\n\
         struct P(cmp.Comparable):\n    x: int\n\
         fn lt(a: P, b: P) -> bool:\n    return a < b\n\
         @macro\n\
         fn m() -> std.meta.Expr:\n    \
             return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Bool(lt(P(1), P(2))))\n\
         print(@m())\n",
    );
    super::build_graph(&entry, None, None, None)
        .expect("the std listing stays listed, so the derived compare works in a helper");
}

#[test]
fn a_parent_chain_split_across_modules_still_checks() {
    // T3(3): `Base` (marked) lives in a dependency, `Child(Base)` in the entry, and the entry
    // type lists both. Each level generates from its own module's marking, the mid-splice check
    // graph drops both listings together, and the final graph conforms.
    let dir = crate::test_support::TmpDir::new();
    dir.write(
        "base_lib.chz",
        "import std.meta\n\
         import Item from std.meta\n\
         protocol Base:\n    \
             @generated_by(derive_base)\n    \
             fn dump(self) -> str\n\
         @macro\n\
         fn derive_base(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
             match item:\n        \
                 Item.Struct(_):\n            \
                     return @quote: \"base\"\n        \
                 Item.Enum(_):\n            \
                     return std.meta.compile_error(\"structs only\", sig.span)\n",
    );
    let entry = dir.write(
        "main.chz",
        "import std.meta\n\
         import Item from std.meta\n\
         import Base from base_lib\n\
         protocol Child(Base):\n    \
             @generated_by(derive_child)\n    \
             fn label(self) -> str\n\
         struct User(Base, Child):\n    id: int\n\
         @macro\n\
         fn derive_child(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
             match item:\n        \
                 Item.Struct(_):\n            \
                     return @quote: \"child\"\n        \
                 Item.Enum(_):\n            \
                     return std.meta.compile_error(\"structs only\", sig.span)\n",
    );
    let graph = super::build_graph(&entry, None, None, None).expect("the split chain expands");
    let entry_idx = graph.modules.len() - 1;
    assert_eq!(
        struct_method_str(&graph, entry_idx, "User", "dump").as_deref(),
        Some("base"),
        "the parent member comes from the dependency's marking"
    );
    assert_eq!(
        struct_method_str(&graph, entry_idx, "User", "label").as_deref(),
        Some("child"),
        "the child member comes from the entry's marking"
    );
    crate::checker::check_graph(&graph).expect("User conforms through the split chain");
}

// ----- the parameters of a quoted fn (T38, review) -------------------------------------------

/// A derive whose member quote has a `helper` fn with `params`.
fn member_quote_with_params(params: &str) -> String {
    format!(
        "import std.meta\n\
         import Item from std.meta\n\
         protocol P:\n    \
             @generated_by(m)\n    \
             fn dump(self) -> str\n\
         struct S(P):\n    x: int\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> List[std.meta.Member]:\n    \
             return @quote:\n        \
                 fn dump(self) -> str:\n            \
                     return \"a\"\n        \
                 fn helper(self, {params}) -> str:\n            \
                     return \"b\"\n"
    )
}

fn member_quote_param_refusal(params: &str) -> crate::resolver::ResolveError {
    expand_res(&member_quote_with_params(params))
}

/// The spliced `helper` of [`member_quote_with_params`], in a program that checks.
fn member_quote_helper(params: &str) -> FnDecl {
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", &member_quote_with_params(params));
    let graph = super::build_graph(&entry, None, None, None).expect("expands");
    crate::checker::check_graph(&graph).expect("the program checks");
    let stmts = &graph.modules[graph.modules.len() - 1].ast.stmts;
    let helper = stmts.iter().find_map(|s| {
        if let StmtKind::Struct { methods, .. } = &s.kind {
            methods.iter().find(|m| m.name == "helper")
        } else {
            None
        }
    });
    helper.expect("the member").clone()
}

#[test]
fn a_quoted_member_param_keeps_its_default() {
    let helper = member_quote_helper("n: int = 7");
    let default = helper.params[1].default.as_ref().expect("a default");
    assert!(matches!(default.kind, ExprKind::Int(7)), "{default:?}");
}

#[test]
fn a_quoted_member_param_stays_variadic() {
    let helper = member_quote_helper("...xs: int");
    assert!(helper.params[1].is_variadic);
}

#[test]
fn a_quoted_member_untyped_param_is_refused() {
    let e = member_quote_param_refusal("x");
    assert!(e.message.contains("type"), "{}", e.message);
    assert_eq!(e.span.line, 13, "the quoted fn's own line");
}

/// Expand `src` (which must succeed) and return its first CHECKER error. An expander veto is a
/// test failure here: D36 leaves the signature to the checker.
fn check_err(src: &str) -> crate::checker::CheckError {
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    let graph = super::build_graph(&entry, None, None, None).expect("the expansion must succeed");
    let errs = crate::checker::check_graph(&graph).expect_err("expected a checker error");
    errs.into_iter()
        .find(|e| e.severity == crate::checker::Severity::Error)
        .expect("at least one error-severity diagnostic")
}

#[test]
fn a_returned_member_with_the_wrong_signature_is_a_checker_error() {
    // The protocol's signature stays the checker's contract: a returned member that does not match
    // it is an ordinary conformance error, never an expander veto (plan D36).
    let e = check_err(
        "import std.meta\n\
         import Item from std.meta\n\
         protocol P:\n    \
             @generated_by(m)\n    \
             fn dump(self) -> str\n\
         struct S(P):\n    x: int\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> std.meta.Member:\n    \
             return @quote:\n        \
                 fn dump(self, extra: int) -> str:\n            \
                     return \"x\"\n",
    );
    assert!(e.message.contains("does not satisfy"), "{}", e.message);
    assert!(e.message.contains("fn dump(self) -> str"), "{}", e.message);
}

#[test]
fn a_member_returned_to_an_expression_call_site_is_refused() {
    // Like a Block (T32), a Member is a derive result, never an expression's value.
    let e = expand_res(
        "import std.meta\n\
         @macro\n\
         fn m() -> std.meta.Member:\n    \
             return @quote:\n        \
                 fn g(self) -> int:\n            \
                     return 1\n\
         print(@m())\n",
    );
    assert!(e.message.contains("returns members"), "{}", e.message);
    assert_eq!(e.span.line, 7, "the call site");
}

#[test]
fn a_declaration_only_member_is_left_to_the_checker() {
    // A returned member with no body is spliced as an empty (`pass`) body. A member with a return
    // type then gets the checker's ordinary fall-off error — never an expander veto (D36).
    let src = "import std.meta\n\
               import Item from std.meta\n\
               protocol P:\n    \
                   @generated_by(m)\n    \
                   fn dump(self) -> str\n\
               struct S(P):\n    x: int\n\
               @macro\n\
               fn m(sig: std.meta.Member, item: Item) -> std.meta.Member:\n    \
                   s := std.meta.Span(1, 1)\n    \
                   return std.meta.Member(sig.name, sig.params, std.meta.TypeExpr(\"str\", s), [], [], None, s)\n";
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    let graph = super::build_graph(&entry, None, None, None)
        .expect("a declaration-only member is not an expander error");
    let errs = crate::checker::check_graph(&graph).expect_err("the checker owns the body");
    assert!(
        errs.iter()
            .any(|e| e.severity == crate::checker::Severity::Error
                && e.message.contains("can fall off the end")),
        "{errs:?}"
    );
}

#[test]
fn a_member_body_is_freshened_before_splicing() {
    // A hand-built body with a `$`-marked binder is renamed like any other decoded block, so two
    // sites can never share the spelling (productionization item 5; plan T33 point e).
    let src = "import std.meta\n\
               import Item from std.meta\n\
               protocol P:\n    \
                   @generated_by(m)\n    \
                   fn dump(self) -> int\n\
               struct S(P):\n    x: int\n\
               @macro\n\
               fn m(sig: std.meta.Member, item: Item) -> std.meta.Member:\n    \
                   s := std.meta.Span(3, 4)\n    \
                   body := std.meta.Expr(s, std.meta.ExprKind.Block([std.meta.Stmt.Let(\"v$1\", std.meta.Expr(s, std.meta.ExprKind.Int(1)))]))\n    \
                   return std.meta.Member(sig.name, sig.params, std.meta.TypeExpr(\"int\", s), [], [], ?body, s)\n";
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    let graph = super::build_graph(&entry, None, None, None).expect("expands");
    let last = graph.modules.len() - 1;
    let mut binder = None;
    for stmt in &graph.modules[last].ast.stmts {
        if let StmtKind::Struct { methods, .. } = &stmt.kind
            && let Some(dump) = methods.iter().find(|m| m.name == "dump")
        {
            for s in &dump.body {
                if let StmtKind::Let { target, .. } = &s.kind
                    && let Pattern::Ident(name, ..) = target
                {
                    binder = Some(name.clone());
                }
            }
        }
    }
    assert_eq!(binder.as_deref(), Some("v$1$0"), "the member body binder");
}

#[test]
fn decodes_a_returned_member_with_every_field() {
    // `(member span |name| |doc| nparam… |ret| retspan ntp |tp|… nwb |wb|… <0|1 block>)`.
    let text = "(member 2:3 |dump| |the dump member| 2 \
                (param |self| 2:3 |None| 2:3) \
                (param |n| 2:4 |int| 2:5) \
                |str| 2:6 1 |T| 1 |T: Schema| 1 \
                (block 2:3 1 (stmt-ret 1 (str 2:7 |x|))))";
    let Decoded::Member(m) = decode_result_at(text).expect("decodes") else {
        panic!("expected a member")
    };
    assert_eq!(m.name, "dump");
    assert_eq!(m.doc, "the dump member");
    assert_eq!(m.params.len(), 2);
    assert!(m.params[0].is_self());
    assert!(m.params[0].ty.is_none(), "self stays un-annotated");
    assert!(matches!(&m.params[1].ty, Some(Type::Named { name, .. }) if name == "int"));
    assert!(matches!(&m.ret, Some(Type::Named { name, .. }) if name == "str"));
    assert_eq!(m.type_params, ["T"]);
    assert_eq!(m.where_bounds, ["T: Schema"]);
    let body = m.body.expect("the body block");
    assert_eq!(body.len(), 1);
    assert!(matches!(body[0].kind, StmtKind::Return(Some(_))));
    assert_eq!((m.span.line, m.span.col), (2, 3));
    assert_eq!(m.span.file, 7, "the call site's file");
}

// ----- a macro helper's body is checked (M9) ------------------------------------------------

#[test]
fn a_helper_with_an_undefined_name_is_refused_at_the_helper() {
    // The runner used to compile the helper unchecked, so `nope()` panicked the compiler with
    // "global 'nope' has no slot". It must be a normal undefined-name error on the helper's line.
    let src = "import std.meta\n\
               fn bad() -> int:\n    return nope()\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(bad()))\n\
               print(@m())\n";
    let e = expand_res(src);
    assert!(e.message.contains("unknown name"), "{}", e.message);
    assert!(e.message.contains("nope"), "{}", e.message);
    assert_eq!(e.span.line, 3, "the helper's own line");
}

#[test]
fn a_helper_with_a_type_error_is_refused_before_it_runs() {
    // `-> int` returning a str used to compile into the VM and surface as "malformed integer in
    // macro result" at the call site.
    let src = "import std.meta\n\
               fn bad() -> int:\n    return \"not an int\"\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(bad()))\n\
               print(@m())\n";
    let e = expand_res(src);
    assert!(!e.message.contains("malformed integer"), "{}", e.message);
    assert!(!e.message.contains("failed while running"), "{}", e.message);
    assert_eq!(e.span.line, 3, "the helper's own line");
}

#[test]
fn a_helper_may_not_call_a_user_method() {
    // `reduce` clears user methods, so the runner has none. The refusal must name the method, not
    // fault at run time with a bare "has no method".
    let src = "import std.meta\n\
               struct Box:\n    v: int\n\n    fn doubled(self) -> int:\n        return self.v * 2\n\
               fn via(b: Box) -> int:\n    return b.doubled()\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(via(Box(21))))\n\
               print(@m())\n";
    let e = expand_res(src);
    assert!(e.message.contains("doubled"), "{}", e.message);
    assert!(!e.message.contains("failed while running"), "{}", e.message);
    assert_eq!(e.span.line, 8, "the helper's call");
}

#[test]
fn a_helper_may_not_call_a_function_from_another_module() {
    // The run graph stubs a foreign fn with a panic, so the call is a macro failure at the
    // invocation, not a compiler panic ("global 'double' has no slot").
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", "fn double(n: int) -> int:\n    return n * 2\n");
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport double from lib\n\
         @macro\n\
         fn m() -> std.meta.Expr:\n    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(double(4)))\n\
         print(@m())\n",
    );
    let e = match super::build_graph(&entry, None, None, None) {
        Ok(_) => panic!("expected a refusal"),
        Err(e) => e,
    };
    assert!(e.message.contains("may not call"), "{}", e.message);
    assert!(e.message.contains("double"), "{}", e.message);
    assert!(!e.message.contains("has no slot"), "{}", e.message);
    assert_eq!(e.span.line, 6, "the invocation");
}

#[test]
fn an_unused_foreign_import_does_not_break_expansion() {
    // Checking the runner used to bind this import against the reduced `lib` and reject it.
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", "fn double(n: int) -> int:\n    return n * 2\n");
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport double from lib\n\
         @macro\n\
         fn m() -> std.meta.Expr:\n    return @quote: 1\n\
         print(@m())\n",
    );
    super::build_graph(&entry, None, None, None)
        .expect("an unused foreign import must not fail the runner check");
}

#[test]
fn a_helper_may_compare_a_struct_with_a_derived_protocol() {
    // Clearing protocol listings for the check erased the compiler's derived `compare`.
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport Comparable from std.cmp\n\
         struct P(Comparable):\n    x: int\n\
         fn lt(a: P, b: P) -> bool:\n    return a < b\n\
         @macro\n\
         fn m() -> std.meta.Expr:\n    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Bool(lt(P(1), P(2))))\n\
         print(@m())\n",
    );
    super::build_graph(&entry, None, None, None)
        .expect("a derived comparable must work in a helper");
}

#[test]
fn a_local_fn_shadowing_a_foreign_import_is_not_refused() {
    // The old refusal matched the callee by name only, so a nested `double` was mistaken for the
    // imported one.
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", "fn double(n: int) -> int:\n    return n * 2\n");
    let entry = dir.write(
        "main.chz",
        "import std.meta\nimport double from lib\n\
         fn use() -> int:\n    fn double(n: int) -> int:\n        return n + 100\n    return double(4)\n\
         @macro\n\
         fn m() -> std.meta.Expr:\n    return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(use()))\n\
         print(@m())\n",
    );
    super::build_graph(&entry, None, None, None)
        .expect("a local fn shadowing a foreign import must not be refused");
}

// ----- the compile-error paths of the realistic patterns (tests/chz/macro) -------------------

#[test]
fn a_repeat_count_must_be_an_int_literal() {
    let e = expand_err(
        "import std.meta\n\
         @macro\n\
         fn r(n: std.meta.Expr) -> std.meta.Expr:\n    \
             match n.kind:\n        \
                 std.meta.ExprKind.Int(k):\n            \
                     return std.meta.Expr(n.span, std.meta.ExprKind.Int(k))\n        \
                 _:\n            \
                     return std.meta.compile_error(\"repeat needs an int literal\", n.span)\n\
         print(@r(\"x\"))\n",
    );
    assert!(e.contains("int literal"), "{e}");
}

#[test]
fn compile_time_folding_refuses_division_by_zero() {
    let e = expand_err(
        "import std.meta\n\
         fn fold(e: std.meta.Expr) -> int:\n    \
             match e.kind:\n        \
                 std.meta.ExprKind.Int(n):\n            return n\n        \
                 std.meta.ExprKind.Binary(op, l, r):\n            \
                     if op == \"/\" and fold(r) == 0:\n                \
                         return std.meta.compile_error(\"division by zero\", e.span)\n            \
                     return fold(l)\n        \
                 _:\n            return std.meta.compile_error(\"not literal\", e.span)\n\
         @macro\n\
         fn m(e: std.meta.Expr) -> std.meta.Expr:\n    \
             return std.meta.Expr(e.span, std.meta.ExprKind.Int(fold(e)))\n\
         print(@m(1 / 0))\n",
    );
    assert!(e.contains("division by zero"), "{e}");
}

// ----- cross-module macros (M12) -------------------------------------------------------------

/// Resolve + expand a two-file project: `lib.chz` and the entry `main.chz`.
fn expand_two(lib: &str, main: &str) -> Result<(), crate::resolver::ResolveError> {
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", lib);
    let entry = dir.write("main.chz", main);
    super::build_graph(&entry, None, None, None).map(|_| ())
}

#[test]
fn a_macro_imported_from_another_module_expands() {
    let r = expand_two(
        "import std.meta\n@macro\nfn double(e: std.meta.Expr) -> std.meta.Expr:\n    return @quote: 2 * $(e)\n",
        "import double from lib\nprint(@double(21))\n",
    );
    r.expect("an imported macro must expand");
}

#[test]
fn an_aliased_macro_import_expands() {
    let r = expand_two(
        "import std.meta\n@macro\nfn double(e: std.meta.Expr) -> std.meta.Expr:\n    return @quote: 2 * $(e)\n",
        "import double as twice from lib\nprint(@twice(21))\n",
    );
    r.expect("an aliased macro import must expand");
}

#[test]
fn an_imported_plain_function_is_not_a_macro() {
    let e = expand_two(
        "import std.meta\nfn f() -> std.meta.Expr:\n    return @quote: 1\n",
        "import f from lib\nprint(@f())\n",
    )
    .expect_err("a plain fn must not expand")
    .message;
    assert!(e.contains("is a function, not a macro"), "{e}");
}

#[test]
fn generated_by_may_use_a_macro_from_another_module() {
    let lib = "import std.meta\nimport Item from std.meta\n\
               @macro\n\
               fn d(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
                   match item:\n        \
                       Item.Struct(s):\n            return @quote: 7\n        \
                       Item.Enum(_):\n            return std.meta.compile_error(\"need a struct\", sig.span)\n";
    let main = "import Item, Member, Struct, Field, TypeExpr, Span from std.meta\n\
                import d from lib\n\
                protocol P:\n    @generated_by(d)\n    fn f() -> int\n\
                struct S(P):\n    x: int\n\
                print(S.f())\n";
    expand_two(lib, main).expect("an imported derive macro must expand");
}

#[test]
fn a_cross_module_macro_reaches_its_own_module_helpers() {
    let lib = "import std.meta\n\
               fn wrap(e: std.meta.Expr) -> std.meta.Expr:\n    return @quote: $(e) + $(e)\n\
               @macro\n\
               fn double(e: std.meta.Expr) -> std.meta.Expr:\n    return wrap(e)\n";
    expand_two(lib, "import double from lib\nprint(@double(21))\n")
        .expect("a dep macro must reach the dep's own helpers");
}

#[test]
fn a_cross_module_helper_still_may_not_call_a_third_modules_fn() {
    let dir = crate::test_support::TmpDir::new();
    dir.write(
        "lib.chz",
        "import std.meta\nimport other from third\n\
         @macro\n\
         fn m() -> std.meta.Expr:\n    \
             return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(other()))\n",
    );
    dir.write("third.chz", "fn other() -> int:\n    return 1\n");
    let entry = dir.write("main.chz", "import m from lib\nprint(@m())\n");
    let r = super::build_graph(&entry, None, None, None).map(|_| ());
    let e = r.expect_err("a third module's fn must be refused").message;
    assert!(e.contains("may not call"), "{e}");
    assert!(e.contains("other"), "{e}");
}

#[test]
fn a_cross_module_macro_is_sandboxed_in_its_own_module() {
    let lib = "import std.meta\nimport std.io\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    io.println(1)\n    return @quote: 1\n";
    let e = expand_two(lib, "import m from lib\nprint(@m())\n")
        .expect_err("a dep macro may not use std.io")
        .message;
    assert!(e.contains("may not use `std.io`"), "{e}");
}

#[test]
fn a_cross_module_compile_error_span_is_read_in_the_caller() {
    // A `std.meta.Span` built by the macro (file 0 = synthesized) names no file, so its line/col is
    // read in the call site's file — the same rule a handed-in span follows through its own file.
    let lib = "import std.meta\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    \
                   return std.meta.compile_error(\"boom\", std.meta.Span(4, 3))\n";
    let e = expand_two(lib, "import m from lib\nprint(@m())\n")
        .expect_err("compile_error aborts the expansion");
    assert!(e.message.contains("boom"), "{}", e.message);
    assert_eq!(
        (e.span.line, e.span.col),
        (4, 3),
        "the span compile_error named"
    );
    let path = e.path.expect("the diagnostic carries a file");
    assert!(path.ends_with("main.chz"), "{}", path.display());
}

#[test]
fn a_cross_module_expansion_does_not_run_the_entrys_top_level_code() {
    let lib = "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return @quote: 1\n";
    let main = "import m from lib\n\
                fn explode() -> int:\n    panic(\"the entry's top-level code ran\")\n\
                X := explode()\n\
                print(@m())\n";
    expand_two(lib, main).expect("a macro runner must not run the entry's top-level code");
}

#[test]
fn an_imported_member_outside_the_macros_reach_still_resolves() {
    // The runner used to CHECK a filtered copy of the macro's module, so a sibling fn the entry also
    // imports vanished and the entry's own import reported "module 'lib' has no member 'other'".
    let lib = "import std.meta\n\
               fn other() -> int:\n    return 5\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    return @quote: 1\n";
    expand_two(lib, "import m, other from lib\nprint(@m(), other())\n")
        .expect("a sibling member the entry imports must survive the runner's check graph");
}

#[test]
fn a_cross_module_helper_may_not_call_a_user_method() {
    // The check graph must reduce the DEFINING module's types too: keeping them whole made this a
    // run-time "has no method" at the CALL SITE instead of a compile error at the helper.
    let lib = "import std.meta\n\
               struct Box:\n    v: int\n\n    fn doubled(self) -> int:\n        return self.v * 2\n\
               fn via(b: Box) -> int:\n    return b.doubled()\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    \
                   return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(via(Box(21))))\n";
    let e = expand_two(lib, "import m from lib\nprint(@m())\n")
        .expect_err("a helper may not call a user method");
    assert!(e.message.contains("doubled"), "{}", e.message);
    assert!(!e.message.contains("failed while running"), "{}", e.message);
    assert_eq!(e.span.line, 8, "the helper's own line");
    let path = e.path.expect("a cross-module span carries its file");
    assert!(path.ends_with("lib.chz"), "{}", path.display());
}

#[test]
fn a_cross_module_helper_may_not_use_a_field_default() {
    // The same reduction clears field defaults, so this is the checker's "missing field", not a
    // run-time "expects 1 field(s)".
    let lib = "import std.meta\n\
               struct P:\n    a: int = 1\n\
               fn make() -> P:\n    return P()\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    \
                   return std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Int(make().a))\n";
    let e = expand_two(lib, "import m from lib\nprint(@m())\n")
        .expect_err("a helper may not rely on a field default");
    assert!(!e.message.contains("failed while running"), "{}", e.message);
    assert_eq!(e.span.line, 5, "the helper's own line");
}

#[test]
fn an_unreached_top_level_binding_does_not_break_a_cross_module_macro() {
    // The dep's own binding uses a FIELD DEFAULT; the macro does not reach it, so checking it against
    // the reduced module (defaults cleared) used to fail a valid dependency.
    let lib = "import std.meta\n\
               struct S:\n    x: int\n    y: int = 7\n\
               unused := S(1)\n\
               @macro\n\
               fn m() -> std.meta.Expr:\n    return @quote: 1\n";
    expand_two(lib, "import m from lib\nprint(@m())\n")
        .expect("an unreached binding must not fail the runner's check");
}

#[test]
fn an_imported_unreached_binding_still_resolves() {
    // The entry imports a plain constant from the macro's module: the check graph must keep it.
    let lib = "import std.meta\nK := 5\n@macro\nfn m() -> std.meta.Expr:\n    return @quote: 1\n";
    expand_two(lib, "import m, K from lib\nprint(@m(), K)\n")
        .expect("a binding the entry imports must survive the runner's check graph");
}

#[test]
fn a_member_takes_only_one_generated_by_attribute() {
    // Two `@generated_by` lines used to parse and silently run only the FIRST, so the generated
    // method depended on attribute order.
    let src = "import std.meta\n\
               import Item, Member, Struct, Field, TypeExpr, Span from std.meta\n\
               @macro\n\
               fn a(sig: Member, item: Item) -> std.meta.Expr:\n    return @quote: 1\n\
               @macro\n\
               fn b(sig: Member, item: Item) -> std.meta.Expr:\n    return @quote: 2\n\
               protocol P:\n    @generated_by(a)\n    @generated_by(b)\n    fn f() -> int\n";
    let e = expand_res(src);
    assert!(e.message.contains("once per member"), "{}", e.message);
    assert_eq!(e.span.line, 11, "the second attribute's line");
}

// ----- @rename validation is the proof derive's ---------------------------------------------

/// Append `extra` to a proof module and expand it. The REAL `derive_schema` runs, so a refusal is
/// its own `compile_error` rather than a test-local copy of the rule.
fn expand_proof(proof: &str, extra: &str) -> crate::resolver::ResolveError {
    expand_res(&format!("{proof}\n{extra}"))
}

#[test]
fn a_non_literal_rename_is_refused_by_the_macro_at_the_annotation() {
    // The macro validates its own argument, so the error lands at the annotation, not the derive.
    let extra = "struct BadRename(Schema):\n    id: int\n    @rename(42)\n    zz_bad: str\n";
    let proof = include_str!("../../tests/chz/macro/schema_test.chz");
    let src = format!("{proof}\n{extra}");
    let line = src
        .lines()
        .enumerate()
        .filter(|(_, l)| l.contains("@rename(42)"))
        .map(|(i, _)| i as u32 + 1)
        .last()
        .expect("the annotation");
    let e = expand_proof(proof, extra);
    assert!(
        e.message.contains("takes one string literal"),
        "{}",
        e.message
    );
    assert_eq!(e.span.line, line, "the error lands on the annotation");
}

#[test]
fn two_fields_on_one_wire_name_is_a_compile_error_at_the_second() {
    let extra = "struct DupRename(Schema):\n    id: int\n    @rename(\"id\")\n    zz_dup: int\n";
    let proof = include_str!("../../tests/chz/macro/schema_test.chz");
    let src = format!("{proof}\n{extra}");
    let line = src
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == "zz_dup: int")
        .map(|(i, _)| i as u32 + 1)
        .last()
        .expect("the appended field");
    let e = expand_proof(proof, extra);
    assert!(e.message.contains("wire name"), "{}", e.message);
    assert_eq!(e.span.line, line, "the SECOND field owns the error");
}

#[test]
fn two_variants_on_one_wire_name_is_a_compile_error_at_the_second() {
    // The shipped codec, not a proof copy: an enum's variants get the same one-pass check as a
    // struct's fields, on the POST-policy name.
    let body = "enum DupVariant(Schema):\n    A\n    @rename(\"A\")\n    B\n";
    let e = codec_err(body);
    assert!(
        e.message.contains("two variants share the wire name"),
        "{}",
        e.message
    );
    // CODEC_ENTRY is two lines, so body line 4 (`B`) is line 6.
    assert_eq!(e.span.line, 6, "the SECOND variant owns the error");
}

#[test]
fn two_renames_on_one_field_is_a_compile_error() {
    let extra = "struct DoubleRename(Schema):\n    @rename(\"a\")\n    @rename(\"b\")\n    zz_double: str\n";
    let proof = include_str!("../../tests/chz/macro/schema_test.chz");
    let src = format!("{proof}\n{extra}");
    let line = src
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == "zz_double: str")
        .map(|(i, _)| i as u32 + 1)
        .last()
        .expect("the appended field");
    let e = expand_proof(proof, extra);
    assert!(e.message.contains("once per field"), "{}", e.message);
    assert_eq!(e.span.line, line, "the field carries the error");
}

// ----- the wire-name policy is std.codec's (T4) ----------------------------------------------

/// A module that lists the std `Schema` protocol and binds the names its generated bodies spell.
const CODEC_ENTRY: &str = "import Schema, rename, rename_all from std.codec\n\
     import Decoder, Encoder from std.codec\n";

/// Expand `body` after [`CODEC_ENTRY`] and return the error.
fn codec_err(body: &str) -> crate::resolver::ResolveError {
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", &format!("{CODEC_ENTRY}{body}"));
    match super::build_graph(&entry, None, None, None) {
        Ok(_) => panic!("expected a derive error"),
        Err(e) => e,
    }
}

/// The 1-based line of the LAST line in `src` containing `needle`.
fn line_of(src: &str, needle: &str) -> u32 {
    src.lines()
        .enumerate()
        .filter(|(_, l)| l.contains(needle))
        .map(|(i, _)| i as u32 + 1)
        .last()
        .unwrap_or_else(|| panic!("no line contains {needle:?}"))
}

#[test]
fn an_unknown_or_non_literal_wire_style_is_refused_at_the_type_name() {
    for (label, attr, want) in [
        (
            "an unknown style",
            "@rename_all(\"Bogus\")\n",
            "unknown wire-name style",
        ),
        (
            "a non-literal style",
            "@rename_all(1)\n",
            "takes a string literal",
        ),
    ] {
        let body = format!("{attr}struct U(Schema):\n    name: str\n");
        let want_line = line_of(&format!("{CODEC_ENTRY}{body}"), "struct U");
        let e = codec_err(&body);
        assert!(e.message.contains(want), "{label}: {}", e.message);
        assert_eq!(
            e.span.line, want_line,
            "{label}: the type name owns the error"
        );
    }
}

#[test]
fn two_policies_on_one_type_are_refused_at_the_type_name() {
    let body = "@rename_all(\"camelCase\")\n\
                @rename_all(\"snake_case\")\n\
                struct U(Schema):\n    name: str\n";
    let want_line = line_of(&format!("{CODEC_ENTRY}{body}"), "struct U");
    let e = codec_err(body);
    assert!(e.message.contains("once per type"), "{}", e.message);
    assert_eq!(e.span.line, want_line, "the type name owns the error");
}

#[test]
fn the_policy_is_applied_before_the_duplicate_wire_name_check() {
    let body = "@rename_all(\"camelCase\")\n\
                struct U(Schema):\n    \
                    user_name: str\n    \
                    userName: str\n";
    let want_line = line_of(&format!("{CODEC_ENTRY}{body}"), "userName: str");
    let e = codec_err(body);
    assert!(e.message.contains("wire name"), "{}", e.message);
    assert_eq!(e.span.line, want_line, "the SECOND field owns the error");
}

#[test]
fn a_rename_without_its_import_is_an_unknown_macro() {
    // No user-invented attributes: the name resolves as a macro in the module that writes it, so
    // the import is what makes `@rename` legal.
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "import Schema from std.codec\n\
         import Decoder, Encoder from std.codec\n\
         struct U(Schema):\n    @rename(\"id\")\n    name: str\n",
    );
    let e = super::build_graph(&entry, None, None, None)
        .map(|_| ())
        .expect_err("an unimported attribute macro is unknown");
    assert!(
        e.message.contains("unknown macro `@rename`"),
        "{}",
        e.message
    );
}

#[test]
fn a_schema_attribute_in_a_position_the_derive_never_reads_names_its_position() {
    let on_field = codec_err("struct U(Schema):\n    @rename_all(\"camelCase\")\n    name: str\n");
    assert!(
        on_field.message.contains("belongs on the type's header"),
        "{}",
        on_field.message
    );
    let on_type = codec_err("@rename(\"x\")\nstruct U(Schema):\n    name: str\n");
    assert!(
        on_type.message.contains("belongs on a field"),
        "{}",
        on_type.message
    );
}

#[test]
fn a_schema_field_the_derive_cannot_handle_is_refused_at_the_field() {
    // One grid for a struct field and an enum payload: both go through `std.codec`'s `codec_fn`.
    for (ty, want) in [
        ("(int, str)", "unsupported type '(int, str)'"),
        ("List[(int, str)]", "unsupported type '(int, str)'"),
        ("Set[int]", "unsupported type 'Set[int]'"),
        ("int!", "unsupported type 'int!'"),
        ("fn(int) -> int", "unsupported type 'fn(int) -> int'"),
        ("Map[int, str]", "a map key must be `str`"),
        ("Map[(int, str), str]", "a map key must be `str`"),
        ("T", "type parameter ('T')"),
        ("List[T?]", "type parameter ('T')"),
    ] {
        for body in [
            format!("struct U[T](Schema):\n    ok: int\n    bad: {ty}\n"),
            format!("enum U[T](Schema):\n    Ok(int)\n    Bad(int, {ty})\n"),
        ] {
            let e = codec_err(&body);
            assert!(e.message.contains(want), "{body}: {}", e.message);
            assert_eq!((e.span.line, e.span.col), (5, 5), "{body}");
        }
    }
    // Only the type decides: a default may be any expression.
    let any = "struct U(Schema):\n    ok: int\n    any: int = [x for x in 0..3][0]\n";
    expand_files(&[("main.chz", &format!("{CODEC_ENTRY}{any}"))]).expect("the derive expands");
}

// ----- the wire grid is exhaustive over std/meta's declarations ------------------------------

/// The variant names of `enum <name>` in `std/meta.chz`. A variant is a non-comment line inside the
/// declaration's four-space indent; the declaration ends at the first line that is not indented.
fn enum_variants(src: &str, name: &str) -> Vec<String> {
    let header = format!("enum {name}:");
    let mut out = Vec::new();
    let mut inside = false;
    for line in src.lines() {
        if !inside {
            inside = line.trim_end() == header;
            continue;
        }
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with("    ") {
            break;
        }
        let text = line.trim_start();
        if text.starts_with('#') {
            continue;
        }
        let head: String = text
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if !head.is_empty() {
            out.push(head);
        }
    }
    out
}

/// The `std.meta` variants a macro's body CONSTRUCTS, keyed by the macro's fn name:
/// `(w_int, ["Int"])`. A construction is the grid's one spelling, `node(std.meta.ExprKind.X(…)` or
/// `std.meta.Arm(std.meta.Pat.X(…)`; a `match` pattern arm (`ExprKind.X(v):`) is not a cell.
fn grid_macro_cells(grid: &str) -> Vec<(String, Vec<String>)> {
    let mut out = Vec::new();
    let mut current: Option<(String, Vec<String>)> = None;
    let mut want_name = false;
    for line in grid.lines() {
        if line.trim() == "@macro" {
            if let Some(cell) = current.take() {
                out.push(cell);
            }
            want_name = true;
            continue;
        }
        if want_name {
            if let Some(rest) = line.trim_start().strip_prefix("fn ") {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                current = Some((name, Vec::new()));
                want_name = false;
            }
            continue;
        }
        let Some((_, variants)) = &mut current else {
            continue;
        };
        if line.trim_start().starts_with('#') {
            continue;
        }
        // A top-level declaration (no indent) ends the macro's body.
        if !line.trim().is_empty() && !line.starts_with("    ") {
            if let Some(cell) = current.take() {
                out.push(cell);
            }
            continue;
        }
        for (prefix, needle) in [
            ("node(std.meta.ExprKind.", "ExprKind"),
            ("std.meta.Arm(std.meta.Pat.", "Pat"),
        ] {
            let mut rest = line;
            while let Some(at) = rest.find(prefix) {
                let tail = &rest[at + prefix.len()..];
                let name: String = tail
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    variants.push(format!("{needle}.{name}"));
                }
                rest = tail;
            }
        }
    }
    if let Some(cell) = current.take() {
        out.push(cell);
    }
    out
}

/// The cell macros a `test fn` body calls. A call site in an uncalled helper still splices at compile
/// time, but only a test body also RUNS the spliced expression, which is what the grid asserts.
fn grid_test_calls(grid: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut inside = false;
    for line in grid.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("test fn ") {
            inside = true;
            continue;
        }
        if !line.starts_with(' ') && !trimmed.is_empty() {
            inside = false;
            continue;
        }
        if !inside || trimmed.starts_with('#') {
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find('@') {
            let tail = &rest[at + 1..];
            let name: String = tail
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() && tail[name.len()..].starts_with('(') {
                out.push(name);
            }
            rest = tail;
        }
    }
    out
}

/// The macro whose body constructs the key `Kind.Variant` (`ExprKind.Int`), if one exists.
fn grid_cell_macro<'a>(
    cells: &'a [(String, Vec<String>)],
    key: &str,
) -> Option<&'a (String, Vec<String>)> {
    cells
        .iter()
        .find(|(_, variants)| variants.iter().any(|v| v == key))
}

/// Every variant `std/meta.chz` declares must be CONSTRUCTED by a macro AND that macro must be
/// called in a `test fn`, so the encode -> decode -> splice -> run path executes. A comment, a match
/// pattern arm, or a definition with no call site does not count.
#[test]
fn the_wire_grid_covers_every_meta_variant() {
    const META: &str = include_str!("../../std/meta.chz");
    const GRID: &str = include_str!("../../tests/chz/meta/wire_test.chz");
    let cells = grid_macro_cells(GRID);
    assert!(
        !cells.is_empty(),
        "no @macro cells parsed from the wire grid"
    );
    let called = grid_test_calls(GRID);
    let kinds = enum_variants(META, "ExprKind");
    assert!(kinds.len() > 10, "parsed ExprKind variants: {kinds:?}");
    // `Other` has no cell: one that a macro builds has no code, and the decoder refuses it
    // (`an_other_node_is_refused_by_the_decoder`). One from a quote is in `any_syntax_test.chz`. It
    // must stay last.
    // `Block` has no EXPRESSION cell: it is legal only as a `@generated_by` member body, so an
    // expression call site refuses it (`a_block_returned_to_an_expression_call_site_is_refused`);
    // its executing proof is `tests/chz/macro/block_body_test.chz`, not a call in this grid.
    // Assert both exist so an exemption cannot silently outlive a renamed variant.
    assert_eq!(kinds.last().map(String::as_str), Some("Other"));
    for required in ["Block", "Other"] {
        assert!(
            kinds.iter().any(|k| k == required),
            "std/meta.chz declares no ExprKind.{required}"
        );
    }
    for variant in kinds {
        if variant == "Other" || variant == "Block" {
            continue;
        }
        let key = format!("ExprKind.{variant}");
        let (mac, _) = grid_cell_macro(&cells, &key).unwrap_or_else(|| {
            panic!("tests/chz/meta/wire_test.chz has no @macro that constructs `{key}`")
        });
        assert!(
            called.iter().any(|c| c == mac),
            "the cell macro `{mac}` for `{key}` is not called in a `test fn`"
        );
    }
    let pats = enum_variants(META, "Pat");
    assert!(pats.len() >= 3, "parsed Pat variants: {pats:?}");
    for variant in pats {
        let key = format!("Pat.{variant}");
        let (mac, _) = grid_cell_macro(&cells, &key).unwrap_or_else(|| {
            panic!("tests/chz/meta/wire_test.chz has no @macro that constructs `{key}`")
        });
        assert!(
            called.iter().any(|c| c == mac),
            "the cell macro `{mac}` for `{key}` is not called in a `test fn`"
        );
    }
}

#[test]
fn an_other_node_is_refused_by_the_decoder() {
    let e = decode_at("(other 1:1 |something|)").expect_err("an opaque node must be refused");
    assert!(e.contains("opaque node"), "{e}");
    assert!(e.contains("something"), "{e}");
}

/// A `Block` is a statement list, so it is legal only as the body of a `@generated_by` member. An
/// expression macro's contract stays "one expression", so a block returned to a call site is
/// refused at the SPLICE, with that call site's span. (The executing side is
/// `tests/chz/macro/block_body_test.chz`; like `Other`, this absence is why the wire grid exempts
/// the variant.)
#[test]
fn a_block_returned_to_an_expression_call_site_is_refused() {
    let src = "import std.meta\n\
               @macro\n\
               fn block_macro() -> std.meta.Expr:\n    \
                   return @quote:\n        \
                       out := 1\n        \
                       out\n\
               print(@block_macro())\n";
    let e = expand_res(src);
    assert!(
        e.message.contains("expression macro") && e.message.contains("member body"),
        "{}",
        e.message
    );
    assert_eq!(e.span.line, 7, "the call site");
}

#[test]
fn a_quote_of_a_loop_is_a_block() {
    // The loop is captured; the call site then refuses it as it refuses any block.
    let src = "import std.meta\n\
               @macro\n\
               fn block_macro() -> std.meta.Expr:\n    \
                   return @quote:\n        \
                       for x in [1, 2]:\n            \
                           x\n\
               print(@block_macro())\n";
    let e = expand_res(src);
    assert!(
        e.message.contains("must be one expression"),
        "{}",
        e.message
    );
    assert_eq!(e.span.line, 7, "the call site");
}

/// The test in `tests/chz/meta/any_syntax_test.chz` that takes this kind through a macro.
fn expr_program(kind: &ExprKind) -> &'static str {
    match kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::NoneLit
        | ExprKind::Ident(_)
        | ExprKind::List(..)
        | ExprKind::Tuple(_)
        | ExprKind::Map(_)
        | ExprKind::Unary { .. }
        | ExprKind::Binary { .. } => "leaves",
        ExprKind::Interp(_) => "interp",
        ExprKind::Bytes(_) => "bytes",
        ExprKind::RawStr(_) => "raw_str",
        ExprKind::Pass => "pass_body",
        ExprKind::Set(_) => "set_literal",
        ExprKind::Comprehension { .. } => "comprehension",
        ExprKind::Compare { .. } => "compare",
        ExprKind::Range { .. } => "range",
        ExprKind::Call { .. } => "call",
        ExprKind::Field { .. } => "postfix",
        ExprKind::Index { .. } => "index",
        ExprKind::Try(_) => "try_expr",
        ExprKind::OptChain { .. } => "opt_chain",
        ExprKind::NullCoalesce { .. } => "coalesce",
        ExprKind::Closure { .. } => "closure",
        ExprKind::Match { .. } => "match_expr",
        ExprKind::IfElse { .. } => "if_else",
        ExprKind::Recover(..) => "recover_expr",
        ExprKind::ElseGuard { .. } => "else_guard",
        ExprKind::Hole { .. } => "a_quotes_text_holds_the_text_of_its_holes",
        // Refused: `a_quote_or_an_argument_refuses_a_macro_call`.
        ExprKind::Quote(_) | ExprKind::MacroCall { .. } => "",
    }
}

/// [`expr_program`] for a statement.
fn stmt_program(kind: &StmtKind) -> &'static str {
    match kind {
        StmtKind::Let { .. } => "lets",
        StmtKind::Assign { .. }
        | StmtKind::For { .. }
        | StmtKind::If { .. }
        | StmtKind::Return(_) => "for_and_if_and_assign",
        StmtKind::Fn(_) => "nested_fn",
        StmtKind::While { .. } | StmtKind::Break | StmtKind::Continue => "while_break_continue",
        StmtKind::Match { .. } => "match_stmt",
        StmtKind::Yield(_) => "yield_stmt",
        StmtKind::Defer(_) => "defer_stmt",
        StmtKind::Parallel { .. } | StmtKind::Spawn(_) | StmtKind::Wait { .. } => {
            "parallel_spawn_wait"
        }
        StmtKind::Assert { .. } | StmtKind::Pass => "assert_and_pass",
        StmtKind::Expr(_) => "a_statement_hole_holds_a_block",
        // The parser refuses these below the top level of a module, so in a quote too.
        StmtKind::Struct { .. }
        | StmtKind::Protocol { .. }
        | StmtKind::Enum { .. }
        | StmtKind::TypeAlias { .. }
        | StmtKind::Import(_)
        | StmtKind::Extern { .. }
        | StmtKind::Native(_)
        | StmtKind::NativeStruct { .. }
        | StmtKind::NativeEnum { .. }
        | StmtKind::NativeType { .. } => "",
    }
}

#[test]
fn every_kind_has_a_quoted_program() {
    // The two matches are exhaustive, so a new kind does not compile without its test. This checks
    // that each kind stands in a quote of that file, and that its test exists.
    const SRC: &str = include_str!("../../tests/chz/meta/any_syntax_test.chz");
    struct Seen(HashSet<&'static str>);
    impl crate::ast::Visitor for Seen {
        fn expr(&mut self, e: &mut Expr) -> bool {
            self.0.insert(expr_program(&e.kind));
            true
        }
        fn block(&mut self, stmts: &mut crate::ast::Block) {
            self.0.extend(stmts.iter().map(|s| stmt_program(&s.kind)));
        }
    }
    let (mut module, _) =
        crate::parser::parse_module_source(SRC, 1, &|_| false).unwrap_or_else(|_| panic!("parses"));
    let mut seen = Seen(HashSet::new());
    visit_exprs_in_block(&mut module.stmts, &mut |e| {
        if let ExprKind::Quote(q) = &mut e.kind {
            crate::ast::walk_block(&mut q.body, &mut seen);
        }
        true
    });
    let mut missing: Vec<&str> = Vec::new();
    for name in [
        "leaves",
        "interp",
        "bytes",
        "raw_str",
        "pass_body",
        "set_literal",
        "comprehension",
        "compare",
        "range",
        "call",
        "postfix",
        "index",
        "try_expr",
        "opt_chain",
        "coalesce",
        "closure",
        "match_expr",
        "if_else",
        "recover_expr",
        "else_guard",
        "a_quotes_text_holds_the_text_of_its_holes",
        "lets",
        "for_and_if_and_assign",
        "nested_fn",
        "while_break_continue",
        "match_stmt",
        "yield_stmt",
        "defer_stmt",
        "parallel_spawn_wait",
        "assert_and_pass",
        "a_statement_hole_holds_a_block",
    ] {
        if !seen.0.remove(name) || !SRC.contains(&format!("\ntest fn {name}():")) {
            missing.push(name);
        }
    }
    assert!(missing.is_empty(), "not quoted or not tested: {missing:?}");
    assert!(seen.0.is_empty(), "add these to the list: {:?}", seen.0);
}

#[test]
fn a_code_that_no_quote_made_is_refused() {
    for (code, want) in [
        ("std.meta.Code(1, [])", "no quoted code has"),
        (
            "std.meta.Code(c.code.unwrap().id, [])",
            "changed the `holes`",
        ),
    ] {
        let e = expand_err(&format!(
            "import std.meta\n@macro\nfn m(e: std.meta.Expr) -> std.meta.Expr:\n    \
             c := @quote: 0..$(e)\n    \
             return std.meta.Expr(c.span, c.kind, ?{code})\nprint(@m(1))\n"
        ));
        assert!(e.contains(want), "{code}: {e}");
    }
}

#[test]
fn a_quoted_statement_is_refused_as_an_operand() {
    let e = expand_err(
        "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    \
         b := @quote:\n        while true:\n            break\n    \
         match b.kind:\n        \
             std.meta.ExprKind.Block(stmts):\n            match stmts[0]:\n                \
                 std.meta.Stmt.Plain(s): return @quote: 1 + $(s)\n                \
                 _: return b\n        \
             _: return b\nprint(@m())\n",
    );
    assert!(e.contains("a statement where an expression must"), "{e}");
}

#[test]
fn two_copies_of_one_quote_share_no_id_and_no_name_position() {
    // The checker's side tables key on both. A message still points at the quote's own file.
    let graph = expand_files(&[
        (
            "mac.chz",
            "import std.meta\n@macro\nfn m(e: std.meta.Expr) -> std.meta.Expr:\n    \
             return @quote: fn() -> int: $(e)?.x ?? 0\n",
        ),
        (
            "main.chz",
            "import m from mac\nstruct P:\n    x: int\np: P? = None\nprint(@m(p)(), @m(p)())\n",
        ),
    ])
    .expect("expands");
    let mac = graph.modules[graph.modules.len() - 2].file;
    let mut module = graph.modules[graph.modules.len() - 1].ast.clone();
    assert!(crate::ast::duplicate_ids(&module).is_empty());
    let mut ops = Vec::new();
    visit_exprs_in_block(&mut module.stmts, &mut |e| {
        if let ExprKind::NullCoalesce { op_span, .. } = &e.kind {
            ops.push(*op_span);
        }
        true
    });
    assert_eq!(ops.len(), 2);
    assert_ne!(ops[0], ops[1]);
    assert_eq!(ops[0].in_copy(0), ops[1].in_copy(0));
    assert_eq!(ops[1].source_file(), mac);
}

/// The wire's operator payloads are spellings, not enum tags, so the decode table is the one place a
/// spelling becomes an `Op`. Test it exactly: runtime values cannot distinguish `%` from `/` (both
/// `1` on `4,3`), `&` from `/`, or `|` from `+`, so a value cell alone would let a wrong mapping
/// through.
#[test]
fn every_operator_spelling_maps_to_its_own_variant() {
    use crate::ast::{BinaryOp, UnaryOp};
    let binary = [
        ("+", BinaryOp::Add),
        ("-", BinaryOp::Sub),
        ("*", BinaryOp::Mul),
        ("/", BinaryOp::Div),
        ("%", BinaryOp::Mod),
        ("<", BinaryOp::Lt),
        ("<=", BinaryOp::LtEq),
        (">", BinaryOp::Gt),
        (">=", BinaryOp::GtEq),
        ("==", BinaryOp::Eq),
        ("!=", BinaryOp::NotEq),
        ("and", BinaryOp::And),
        ("or", BinaryOp::Or),
        ("&", BinaryOp::BitAnd),
        ("|", BinaryOp::BitOr),
        ("^", BinaryOp::BitXor),
        ("<<", BinaryOp::Shl),
        (">>", BinaryOp::Shr),
        ("in", BinaryOp::In),
    ];
    for (text, want) in binary {
        assert_eq!(binary_op(text), Some(want), "binary spelling `{text}`");
    }
    assert_eq!(binary_op("nope"), None);
    let unary = [
        ("-", UnaryOp::Neg),
        ("not ", UnaryOp::Not),
        ("!", UnaryOp::ErrVal),
        ("?", UnaryOp::Wrap),
    ];
    for (text, want) in unary {
        assert_eq!(unary_op(text), Some(want), "unary spelling `{text}`");
    }
    assert_eq!(unary_op("not"), None);
}

#[test]
fn a_batched_failure_points_at_the_failing_call_site() {
    // Two sites of one macro share a runner. The second one fails `compile_error` with a synthesized
    // `Span(0, 0)`, which falls back to the INVOCATION — the second call, not the first.
    let src = "import std.meta\n\
               @macro\n\
               fn need_int(e: std.meta.Expr) -> std.meta.Expr:\n    \
                   match e.kind:\n        \
                       std.meta.ExprKind.Int(_):\n            return e\n        \
                       _:\n            \
                           return std.meta.compile_error(\"expected an int\", std.meta.Span(0, 0))\n\
               print(@need_int(1))\n\
               print(@need_int(\"x\"))\n";
    let e = expand_res(src);
    assert!(e.message.contains("expected an int"), "{}", e.message);
    assert_eq!(e.span.line, 10, "the second call site");
}

#[test]
fn a_batched_desugar_error_points_at_the_offending_argument() {
    // An argument may not hold a quote. The span must be that of the inner quote in the SECOND
    // call's argument, not the first call's invocation span.
    let src = "import std.meta\n\
               @macro\n\
               fn id(e: std.meta.Expr) -> std.meta.Expr:\n    return e\n\
               print(@id(1))\n\
               print(@id(fn() -> int:\n    q := @quote: 2\n    return 1\n))\n";
    let e = expand_res(src);
    assert!(
        e.message.contains("cannot hold an `@quote:`"),
        "{}",
        e.message
    );
    assert_eq!((e.span.line, e.span.col), (7, 10), "the inner quote");
}

// ----- view rendering -----------------------------------------------------------------------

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
        "protocol P:\n    @generated_by(m)\n    fn f() -> int\n",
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
               protocol P:\n    @generated_by(_d)\n    fn f() -> int\n\
               @macro\n\
               fn _d(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    return @quote: 1\n";
    let e = expand_two(lib, "import P from lib\nstruct S(P):\n    x: int\n")
        .expect_err("a dep marking may not name a module-private macro")
        .message;
    assert!(e.contains("module-private"), "{e}");
    assert!(e.contains("_d"), "{e}");
    assert!(!e.contains("$macro_call"), "{e}");
    // The same module's marking may still use its private helper.
    let same = "import std.meta\n\
                import Item from std.meta\n\
                protocol P:\n    @generated_by(_d)\n    fn f() -> int\n\
                @macro\n\
                fn _d(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    return @quote: 1\n\
                struct S(P):\n    x: int\n";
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
               protocol P:\n    @generated_by(d)\n    fn f() -> int\n\n\
               @macro\n\
               fn d(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
                   match item:\n        \
                       Item.Struct(s):\n            \
                           return std.meta.compile_error(\"bad field\", s.fields[0].span)\n        \
                       Item.Enum(_):\n            \
                           return std.meta.compile_error(\"bad item\", sig.span)\n";
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", lib);
    let entry = dir.write(
        "main.chz",
        "import P from lib\n\nstruct S(P):\n    bad: int\n",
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
               protocol P:\n    @generated_by(d)\n    fn f() -> int\n\n\
               @macro\n\
               fn d(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
                   return std.meta.compile_error(\"bad sig\", sig.span)\n";
    let dir = crate::test_support::TmpDir::new();
    dir.write("lib.chz", lib);
    let entry = dir.write(
        "main.chz",
        "import P from lib\n\nstruct S(P):\n    x: int\n",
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

// ----- declaration attributes are macro calls (T2) ------------------------------------------

/// Resolve + expand `src` through the production path and hand back the graph.
fn expand_graph(src: &str) -> crate::resolver::ModuleGraph {
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    super::build_graph(&entry, None, None, None).expect("expands")
}

/// The attributes of `ty`'s field `field`, wherever the type is declared.
fn field_attrs(graph: &crate::resolver::ModuleGraph, ty: &str, field: &str) -> Vec<Attr> {
    for m in &graph.modules {
        for s in &m.ast.stmts {
            let StmtKind::Struct { name, fields, .. } = &s.kind else {
                continue;
            };
            if name != ty {
                continue;
            }
            for f in fields {
                if f.name == field {
                    return f.attrs.clone();
                }
            }
        }
    }
    panic!("no field `{ty}.{field}`");
}

const TAG_MACRO: &str = "@macro\n\
                          fn tag(w: std.meta.Expr) -> Attr:\n    \
                              return Attr(\"tag\", [w.to_source()])\n";

#[test]
fn a_declaration_attribute_runs_its_macro_and_attaches_the_attr() {
    let graph = expand_graph(&format!(
        "import std.meta\nimport Attr from std.meta\n{TAG_MACRO}\
         struct S:\n    @tag(\"id\")\n    user_name: str\n"
    ));
    let attrs = field_attrs(&graph, "S", "user_name");
    assert_eq!(
        attrs.len(),
        1,
        "one returned attr replaces the call: {attrs:?}"
    );
    assert_eq!(attrs[0].name, "tag");
    assert!(
        matches!(&attrs[0].args[..], [Expr { kind: ExprKind::Str(s), .. }] if s == "id"),
        "the macro argument is parsed back into the attached attr: {attrs:?}"
    );
}

#[test]
fn an_attribute_macro_may_return_a_list_of_attrs() {
    let graph = expand_graph(
        "import std.meta\nimport Attr from std.meta\n\
         @macro\n\
         fn both(w: std.meta.Expr) -> List[Attr]:\n    \
             return [Attr(\"a\", [w.to_source()]), Attr(\"b\", [])]\n\
         struct S:\n    @both(1)\n    x: int\n",
    );
    let attrs = field_attrs(&graph, "S", "x");
    let names: Vec<&str> = attrs.iter().map(|a| a.name.as_str()).collect();
    assert_eq!(names, ["a", "b"], "both attrs attach in order");
}

#[test]
fn an_unimported_attribute_name_is_an_unknown_macro() {
    let e = expand_err("struct S:\n    @nope\n    x: int\n");
    assert!(e.contains("unknown macro `@nope`"), "{e}");
}

#[test]
fn an_expression_result_is_refused_in_attribute_position() {
    let e = expand_err(
        "import std.meta\n\
         @macro\n\
         fn plain(w: std.meta.Expr) -> std.meta.Expr:\n    \
             return w\n\
         struct S:\n    @plain(1)\n    x: int\n",
    );
    assert!(e.contains("returns an expression"), "{e}");
    assert!(e.contains("an attribute macro returns"), "{e}");
}

#[test]
fn a_macro_cannot_return_a_compiler_form_as_an_attribute() {
    // The carve-out (D1): `@macro` and `@generated_by` configure expansion before a macro runs. A
    // returned Attr carrying one of those names would be read by the NEXT pass (`find_macro`,
    // `marked_members`) as source-written, so the attach refuses it. One program per form.
    for form in ["macro", "generated_by"] {
        let e = expand_err(&format!(
            "import std.meta\nimport Attr from std.meta\n\
             @macro\n\
             fn forge(w: std.meta.Expr) -> Attr:\n    \
                 return Attr(\"{form}\", [])\n\
             struct S:\n    @forge(1)\n    x: int\n"
        ));
        assert!(e.contains("compiler form"), "{form}: {e}");
        assert!(e.contains(&format!("@{form}")), "{form}: {e}");
    }
}

#[test]
fn an_aliased_attribute_import_attaches_the_macro_result() {
    let dir = crate::test_support::TmpDir::new();
    dir.write(
        "lib.chz",
        &format!("import std.meta\nimport Attr from std.meta\n{TAG_MACRO}"),
    );
    let entry = dir.write(
        "main.chz",
        "import tag as mark from lib\nstruct S:\n    @mark(\"id\")\n    x: int\n",
    );
    let graph = super::build_graph(&entry, None, None, None).expect("expands");
    let attrs = field_attrs(&graph, "S", "x");
    assert_eq!(attrs[0].name, "tag", "the macro chooses the Attr name");
}

#[test]
fn a_dep_type_annotation_resolves_in_the_dep() {
    let dir = crate::test_support::TmpDir::new();
    dir.write(
        "dep.chz",
        &format!(
            "import std.meta\nimport Attr from std.meta\n{TAG_MACRO}\
             struct Tagged:\n    @tag(\"id\")\n    x: int\n"
        ),
    );
    let entry = dir.write("main.chz", "import Tagged from dep\n");
    let graph = super::build_graph(&entry, None, None, None).expect("expands");
    let attrs = field_attrs(&graph, "Tagged", "x");
    assert_eq!(attrs[0].name, "tag", "the dep's own scope resolves `tag`");
}

#[test]
fn a_generated_member_inherits_the_marked_members_doc() {
    let src = "import std.meta\n\
               import Item from std.meta\n\
               protocol P:\n    \
                   @generated_by(m)\n    \
                   # the marked doc\n    \
                   fn dump(self) -> str\n\
               struct S(P):\n    x: int\n\
               @macro\n\
               fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
                   return @quote: \"x\"\n";
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    let graph = super::build_graph(&entry, None, None, None).expect("expands");
    let last = graph.modules.len() - 1;
    let mut doc = None;
    for stmt in &graph.modules[last].ast.stmts {
        if let StmtKind::Struct { methods, .. } = &stmt.kind
            && let Some(dump) = methods.iter().find(|m| m.name == "dump")
        {
            doc = dump.doc.clone();
        }
    }
    assert_eq!(doc.as_deref(), Some("the marked doc"));
}

#[test]
fn a_returned_member_keeps_its_doc() {
    let src = "import std.meta\n\
               import Item from std.meta\n\
               protocol P:\n    \
                   @generated_by(m)\n    \
                   # the marked doc\n    \
                   fn dump(self) -> str\n\
               struct S(P):\n    x: int\n\
               @macro\n\
               fn m(sig: std.meta.Member, item: Item) -> std.meta.Member:\n    \
                   s := std.meta.Span(1, 1)\n    \
                   return std.meta.Member(sig.name, sig.params, std.meta.TypeExpr(\"str\", s), [], [], None, s, \"the returned doc\")\n";
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write("main.chz", src);
    let graph = super::build_graph(&entry, None, None, None).expect("expands");
    let last = graph.modules.len() - 1;
    let mut doc = None;
    for stmt in &graph.modules[last].ast.stmts {
        if let StmtKind::Struct { methods, .. } = &stmt.kind
            && let Some(dump) = methods.iter().find(|m| m.name == "dump")
        {
            doc = dump.doc.clone();
        }
    }
    assert_eq!(doc.as_deref(), Some("the returned doc"));
}

#[test]
fn a_field_default_is_captured_and_an_uncapturable_one_is_other() {
    let read = |default: &str| {
        let src = format!(
            "import std.meta\n\
             import Item from std.meta\n\
             protocol P:\n    \
                 @generated_by(m)\n    \
                 fn text() -> str\n\
             struct S(P):\n    f: fn(int) -> int = {default}\n\
             @macro\n\
             fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
                 match item:\n        \
                     Item.Struct(s):\n            \
                         match s.fields[0].default:\n                \
                             ?e: return std.meta.compile_error(std.meta.tag(e.kind), e.span)\n                \
                             None: return @quote: \"none\"\n        \
                     Item.Enum(e): return std.meta.compile_error(\"no\", e.span)\n"
        );
        let dir = crate::test_support::TmpDir::new();
        let entry = dir.write("main.chz", &src);
        super::build_graph(&entry, None, None, None)
            .map(|_| ())
            .expect_err("the macro reports the default's kind")
    };
    let named = read("helper");
    assert_eq!(
        (named.message.as_str(), named.span.line, named.span.col),
        ("ident", 7, 25),
        "the default keeps its own span"
    );
    let closure = read("fn(x: int) -> int: x");
    assert_eq!(
        (
            closure.message.as_str(),
            closure.span.line,
            closure.span.col
        ),
        ("other", 7, 25)
    );
}

/// A type error in a derived member points at the entry's field, never at the derive's own source:
/// a generated node keeps the file of the span the macro gave it.
#[test]
fn a_type_error_in_a_derived_member_points_at_the_field() {
    for field in ["x: Plain", "x: List[Plain]", "x: Map[str, Plain?]", "x: Id"] {
        let src = format!(
            "import Schema, Decoder, Encoder from std.codec\n\
             struct Plain:\n    a: int\n\
             type Id = int\n\
             struct S(Schema):\n    ok: int\n    {field}\n"
        );
        let dir = crate::test_support::TmpDir::new();
        let entry = dir.write("main.chz", &src);
        let graph = super::build_graph(&entry, None, None, None).expect("expand");
        let file = graph
            .modules
            .iter()
            .find(|m| m.id == graph.entry)
            .expect("entry")
            .file;
        let errors = crate::checker::check_graph(&graph).expect_err("no `read` to call");
        for e in &errors {
            assert_eq!((e.span.file, e.span.line), (file, 7), "{field}: {errors:?}");
        }
    }
}

/// A returned member's types are placed at the parameter, not at a position in the text they were
/// parsed from (`std/codec.chz:1:18`, a comment).
#[test]
fn an_unknown_type_in_a_returned_member_points_at_its_parameter() {
    let dir = crate::test_support::TmpDir::new();
    let entry = dir.write(
        "main.chz",
        "import Schema from std.codec\nstruct S(Schema):\n    ok: int\n",
    );
    let graph = super::build_graph(&entry, None, None, None).expect("expand");
    let codec = (graph.modules.iter())
        .find(|m| m.label() == "std.codec")
        .expect("std.codec");
    let param = |method: &str| {
        (codec.ast.stmts.iter())
            .find_map(|s| match &s.kind {
                StmtKind::Protocol { name, methods, .. } if name == "Schema" => {
                    methods.iter().find(|m| m.name == method)
                }
                _ => None,
            })
            .and_then(|m| m.params.last())
            .expect("a parameter")
            .name_span
    };
    let want = [param("read"), param("write")];
    let errors = crate::checker::check_graph(&graph).expect_err("Decoder is not imported");
    let got: Vec<_> = (errors.iter())
        .map(|e| e.span)
        .filter(|s| s.file == codec.file)
        .collect();
    assert_eq!(got, want, "{errors:?}");
}

/// Resolve + expand `files` (the last one is the entry), without the final desugar and check.
fn expand_files(files: &[(&str, &str)]) -> Result<ModuleGraph, crate::resolver::ResolveError> {
    let dir = crate::test_support::TmpDir::new();
    let mut entry = None;
    for (name, src) in files {
        entry = Some(dir.write(name, src));
    }
    super::build_graph(&entry.expect("a file"), None, None, None)
}

const TWICE_LIB: &str = "import std.meta\n\
    @macro\n\
    fn twice(e: std.meta.Expr) -> std.meta.Expr:\n    return @quote: $(e) + $(e)\n";

#[test]
fn a_type_that_waits_for_its_derive_does_not_break_another_macro() {
    // `User` has no `read` until its own derive runs: the program that runs `twice` must not ask.
    let r = expand_files(&[
        ("mac.chz", TWICE_LIB),
        (
            "models.chz",
            "import Schema, Decoder, Encoder from std.codec\nstruct User(Schema):\n    id: int\n",
        ),
        (
            "main.chz",
            "import twice from mac\nimport User from models\nprint(@twice(2))\n",
        ),
    ]);
    r.expect("the entry's call expands");
}

#[test]
fn a_module_between_the_entry_and_the_macro_keeps_every_name_it_exports() {
    // The runner strips `mid`: each kind of top-level name that `main` or `far` imports out of it must
    // still resolve, whatever its initializer needs from a stripped declaration.
    let mid = "struct User:\n    id: int = start()\n    name: str = \"anon\"\n    \
               fn next(self) -> int:\n        return self.id + 1\n\
               enum Color:\n    Red\n    Green\n\
               protocol Named:\n    fn name(self) -> str\n    \
               fn twice_named(self) -> str:\n        return User(1).name + self.name()\n\
               type Id = int\n\
               fn start() -> int:\n    return 7\n\
               A, B := (1, 2)\n\
               C := User(4)\n\
               D := User(5).next()\n\
               E: const int = 3\n\
               extern \"libc\":\n    fn abs(n: int) -> int\n";
    let names = "User, Color, Named, Id, start, A, B, C, D, E, abs";
    let far = format!("import {names} from mid\nfn sum() -> int:\n    return A + D + abs(-1)\n");
    let main = format!(
        "import twice from mac\nimport sum from far\nimport {names} from mid\n\
         print(@twice(2), sum(), B, C.name, E, start(), User().next())\n"
    );
    let graph = expand_files(&[
        ("mac.chz", TWICE_LIB),
        ("mid.chz", mid),
        ("far.chz", &far),
        ("main.chz", &main),
    ])
    .expect("the entry's call expands");
    crate::checker::check_graph(&graph).expect("the program checks");
}

/// The error of a program that must not expand.
fn expand_files_err(files: &[(&str, &str)]) -> crate::resolver::ResolveError {
    match expand_files(files) {
        Ok(_) => panic!("expected an expansion error"),
        Err(e) => e,
    }
}

#[test]
fn one_spelling_runs_the_macro_each_module_binds() {
    let lib = |n: i64| {
        format!(
            "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return @quote: {n}\n\
             fn get() -> int:\n    return @m()\n"
        )
    };
    let graph = expand_files(&[
        ("a.chz", &lib(1)),
        ("b.chz", &lib(2)),
        ("main.chz", "import a\nimport b\nprint(a.get(), b.get())\n"),
    ])
    .expect("both macros expand");
    let mut seen = Vec::new();
    for module in &graph.modules {
        for stmt in &module.ast.stmts {
            if let StmtKind::Fn(d) = &stmt.kind
                && d.name == "get"
                && let StmtKind::Return(Some(e)) = &d.body[0].kind
                && let ExprKind::Int(n) = e.kind
            {
                seen.push(n);
            }
        }
    }
    assert_eq!(seen, [1, 2]);
}

#[test]
fn a_module_private_macro_expands_in_its_own_module() {
    // `_key` runs from an attribute, `_m` from a call: neither is importable, both have a local use.
    let lib = "import std.meta\n\
               @macro\nfn _m(e: std.meta.Expr) -> std.meta.Expr:\n    return @quote: $(e) + 1\n\
               @macro\nfn _key() -> std.meta.Attr:\n    return std.meta.Attr(\"key\", [])\n\
               struct S:\n    @_key\n    x: int = @_m(1)\n";
    let graph = expand_files(&[
        ("lib.chz", lib),
        ("main.chz", "import S from lib\nprint(S())\n"),
    ])
    .expect("a private macro expands");
    crate::checker::check_graph(&graph).expect("the program checks");
}

#[test]
fn an_imported_macros_helper_may_not_call_another_macro() {
    // An attribute runs before any call expands, so `helper` still holds its call.
    let lib = "import std.meta\n\
               @macro\nfn one() -> std.meta.Expr:\n    return @quote: 1\n\
               fn helper() -> str:\n    return @one().str()\n\
               @macro\nfn key() -> std.meta.Attr:\n    return std.meta.Attr(\"key\", [helper()])\n";
    let user = "struct S:\n    @key\n    x: int\n";
    let alone = expand_files_err(&[("main.chz", &format!("{lib}{user}"))]);
    let split = expand_files_err(&[
        ("lib.chz", lib),
        ("main.chz", &format!("import key from lib\n{user}")),
    ]);
    assert!(
        alone.message.contains("may not call another macro"),
        "{}",
        alone.message
    );
    assert_eq!(alone.message, split.message);
}

#[test]
fn an_error_in_a_call_argument_names_the_calling_file() {
    // Three files: the macro's, the caller's, the entry. The bad argument is the caller's.
    let e = expand_files_err(&[
        ("mac.chz", TWICE_LIB),
        (
            "user.chz",
            "import twice from mac\nfn f() -> int:\n    return @twice(@quote: 5)\n",
        ),
        ("main.chz", "import f from user\nprint(f())\n"),
    ]);
    let path = e.path.expect("a path");
    assert!(path.ends_with("user.chz"), "{path:?}: {}", e.message);
}

#[test]
fn a_module_that_declares_its_own_panic_still_expands() {
    // No builtin name is reserved, so the runner's stubs may not spell one.
    let own = "fn panic(code: int) -> int:\n    return code + 1\n\
               K := panic(1)\n\
               protocol P:\n    fn f(self) -> int:\n        return panic(2)\n\
               fn go() -> int:\n    return panic(3)\n";
    let main = "import twice from mac\nimport go, K from mid\nprint(@twice(2), go(), K)\n";
    let home = format!("{TWICE_LIB}{own}");
    for files in [
        vec![("mac.chz", TWICE_LIB), ("mid.chz", own), ("main.chz", main)],
        vec![
            ("mid.chz", home.as_str()),
            ("main.chz", &main.replace("from mac", "from mid")),
        ],
        vec![
            ("mac.chz", TWICE_LIB),
            ("far.chz", own),
            (
                "mid.chz",
                "import panic, K from far\nfn go() -> int:\n    return panic(K)\n",
            ),
            ("main.chz", &main.replace("go, K", "go").replace(", K", "")),
        ],
    ] {
        let graph = expand_files(&files).expect("the entry's call expands");
        crate::checker::check_graph(&graph).expect("the program checks");
    }
}

/// `cfg.chz` for the two tests below: a binding, and an `extern` fn.
const CFG: &str = "S := \"abc\"\nextern \"libc\":\n    fn abs(n: int) -> int\n";

/// A module whose macro `m` runs `decls` and `body`, both reading `cfg.chz`. The body is on line
/// `4 + decls.lines()`.
fn reader(import: &str, decls: &str, body: &str) -> String {
    format!(
        "import std.meta\n{import}\n{decls}@macro\nfn m() -> std.meta.Expr:\n    {body}\n    \
         return @quote: 1\n"
    )
}

/// Expand `reader` as the entry, then as an imported module.
fn expand_reader(reader: &str) -> [Result<ModuleGraph, crate::resolver::ResolveError>; 2] {
    let entry = format!("{reader}print(@m())\n");
    let importer = "import m from lib\nprint(@m())\n";
    [
        expand_files(&[("cfg.chz", CFG), ("pkg/cfg.chz", CFG), ("main.chz", &entry)]),
        expand_files(&[
            ("cfg.chz", CFG),
            ("pkg/cfg.chz", CFG),
            ("lib.chz", reader),
            ("main.chz", importer),
        ]),
    ]
}

#[test]
fn a_macro_that_reads_a_binding_of_another_module_is_refused_at_the_read() {
    let s = "import S from cfg";
    let id = "fn id[T](x: T) -> T:\n    return x\n";
    for (import, decls, body, line, name) in [
        (s, "", "n := S", 5, "cfg.S"),
        (s, "", "n := \"{S}\"", 5, "cfg.S"),
        (s, "", "n := [S]", 5, "cfg.S"),
        (s, "", "n := S.len()", 5, "cfg.S"),
        (s, id, "n := id(S)", 7, "cfg.S"),
        (s, "", "f := fn() -> str: S", 5, "cfg.S"),
        (s, "", "q := @quote: $(S)", 5, "cfg.S"),
        (s, "T := S\n", "n := T", 3, "cfg.S"),
        (s, "T, _U := (S, 1)\n", "n := T", 3, "cfg.S"),
        (
            s,
            "fn h(a: str = S) -> str:\n    return a\n",
            "n := h()",
            3,
            "cfg.S",
        ),
        (s, "fn h() -> str:\n    return S\n", "n := h()", 4, "cfg.S"),
        ("import S as Z from cfg", "", "n := Z", 5, "cfg.S"),
        ("import abs from cfg", "", "n := abs(-1)", 5, "cfg.abs"),
        ("import cfg", "", "n := cfg.S", 5, "cfg.S"),
        ("import cfg", "", "n := cfg.S.len()", 5, "cfg.S"),
        ("import cfg", "", "n := cfg.abs(-1)", 5, "cfg.abs"),
        ("import cfg as c", "", "n := \"{c.S}\"", 5, "cfg.S"),
        ("import pkg.cfg", "", "n := pkg.cfg.S", 5, "pkg.cfg.S"),
        // A local of the same name, earlier in the body, is not the read.
        (s, "", "k := fn(S: int) -> int: S\n    n := S", 6, "cfg.S"),
        (
            s,
            "",
            "if true:\n        S := 1\n        _x := S\n    n := S",
            8,
            "cfg.S",
        ),
    ] {
        for result in expand_reader(&reader(import, decls, body)) {
            let e = match result {
                Ok(_) => panic!("{body}: expected a refusal"),
                Err(e) => e,
            };
            let want = format!("a macro may not read `{name}`");
            assert!(e.message.contains(&want), "{body}: {}", e.message);
            assert_eq!(e.span.line, line, "{body}: {}", e.message);
        }
    }
}

/// `front.chz` declares nothing: each name is `cfg.chz`'s, and the message says so.
#[test]
fn a_binding_reached_through_another_modules_import_is_refused_like_a_direct_one() {
    let front = "import S, abs from cfg\nimport S as Z from cfg\nimport PI from std.math\n";
    let outer = "import S, Z from front\n";
    let expand = |import: &str, body: &str| {
        let lib = reader(import, "", body);
        expand_files(&[
            ("cfg.chz", CFG),
            ("front.chz", front),
            ("outer.chz", outer),
            ("lib.chz", &lib),
            ("main.chz", "import m from lib\nprint(@m())\n"),
        ])
    };
    for (import, body, name) in [
        ("import S from front", "n := S", "cfg.S"),
        ("import Z from front", "n := Z", "cfg.S"),
        ("import S as Y from front", "n := Y", "cfg.S"),
        ("import abs from front", "n := abs(-1)", "cfg.abs"),
        ("import front", "n := front.S", "cfg.S"),
        ("import front", "n := front.Z", "cfg.S"),
        ("import front as f", "n := f.abs(-1)", "cfg.abs"),
        ("import S from outer", "n := S", "cfg.S"),
        ("import outer", "n := outer.Z", "cfg.S"),
    ] {
        let e = match expand(import, body) {
            Ok(_) => panic!("{import} / {body}: expected a refusal"),
            Err(e) => e,
        };
        let want = format!("a macro may not read `{name}`");
        assert!(
            e.message.contains(&want),
            "{import} / {body}: {}",
            e.message
        );
    }
    for (import, body) in [
        ("import PI from front", "n := PI"),
        ("import front", "n := front.PI"),
    ] {
        if let Err(e) = expand(import, body) {
            panic!("{import} / {body}: {}", e.message);
        }
    }
}

/// A constant is no binder in a quoted arm, so the arm is the error it is in written code, however
/// many imports lie between.
#[test]
fn a_constant_in_a_quoted_arm_is_one_through_another_modules_import() {
    let check = |import: &str| {
        let mac = format!(
            "import std.meta\n{import}\n@macro\nfn m(e: std.meta.Expr) -> std.meta.Expr:\n    \
             return @quote: (fn() -> int:\n        return match $(e):\n            \
             LIMIT: 1\n            _: 2)()\n"
        );
        let errs = check_files(&[
            ("cfg.chz", "LIMIT: const int = 7\n"),
            (
                "front.chz",
                "import LIMIT from cfg\nimport LIMIT as MAX from cfg\n",
            ),
            ("mac.chz", &mac),
            ("main.chz", "import m from mac\nprint(@m(7))\n"),
        ]);
        errs.into_iter().map(|e| e.message).collect::<Vec<_>>()
    };
    let direct = check("import LIMIT from cfg");
    assert!(
        direct.iter().any(|m| m.contains("`LIMIT` is a constant")),
        "{direct:?}"
    );
    assert_eq!(check("import LIMIT from front"), direct);
    assert_eq!(check("import MAX as LIMIT from front"), direct);
}

#[test]
fn a_name_that_is_not_the_other_modules_binding_is_not_refused() {
    let s = "import S from cfg";
    for (import, decls, body) in [
        (s, "", "S := 4"),
        (s, "fn h(S: int) -> int:\n    return S + 1\n", "n := h(1)"),
        (s, "", "for S in 0..2: pass"),
        (s, "", "f := fn(S: int) -> int: S"),
        (s, "", "q := @quote: S"),
        (s, "fn unreached() -> str:\n    return S\n", "pass"),
        ("import PI from std.math", "", "n := PI"),
        (
            "import cfg",
            "fn h(cfg: List[int]) -> int:\n    return cfg.len()\n",
            "n := h([1])",
        ),
    ] {
        for result in expand_reader(&reader(import, decls, body)) {
            if let Err(e) = result {
                panic!("{decls}{body}: {}", e.message);
            }
        }
    }
}

/// The type errors of a program whose macros expand.
fn check_files(files: &[(&str, &str)]) -> Vec<crate::checker::CheckError> {
    let graph = expand_files(files).expect("the macros expand");
    crate::checker::check_graph(&graph)
        .err()
        .unwrap_or_default()
}

#[test]
fn a_name_in_a_macros_output_is_judged_where_the_macro_is_called() {
    // A built name has no position and a quoted one has the quote's, in another file: neither says
    // where the caller's `import` is.
    let util = "K := 7\nfn seven() -> int:\n    return 7\n";
    for (form, body, import) in [
        (
            "built value",
            "std.meta.ident(\"K\")",
            "import K from util\n",
        ),
        (
            "built callee",
            "std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Call(std.meta.ident(\"seven\"), []))",
            "import seven from util\n",
        ),
        (
            "built module",
            "std.meta.Expr(std.meta.Span(0, 0), std.meta.ExprKind.Field(std.meta.ident(\"util\"), \"K\"))",
            "import util\n",
        ),
        ("quoted value", "@quote: K", "import K from util\n"),
        (
            "quoted callee",
            "@quote: seven()",
            "import seven from util\n",
        ),
        ("quoted module", "@quote: util.K", "import util\n"),
    ] {
        let mac = format!("import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return {body}\n");
        for pad in [0, 12] {
            let head = format!("import m from mac\n{}", "\n".repeat(pad));
            for (call, lines) in [("print(@m())\n", 1), ("fn f():\n    print(@m())\n", 2)] {
                let below = format!("{head}{import}{call}");
                let errs =
                    check_files(&[("util.chz", util), ("mac.chz", &mac), ("main.chz", &below)]);
                assert!(errs.is_empty(), "{form}, pad {pad}, below: {errs:?}");
                let above = format!("{head}{call}{import}");
                let errs =
                    check_files(&[("util.chz", util), ("mac.chz", &mac), ("main.chz", &above)]);
                assert_eq!(errs.len(), 1, "{form}, pad {pad}, above: {errs:?}");
                assert!(
                    errs[0].message.contains("is used before its `import`"),
                    "{form}: {errs:?}"
                );
                let line = u32::try_from(1 + pad + lines).expect("a line");
                assert_eq!(errs[0].span.line, line, "{form}, pad {pad}: {errs:?}");
            }
        }
    }
}

#[test]
fn a_quote_in_the_callers_own_file_is_judged_where_the_macro_is_called() {
    let util = "K := 7\n";
    let mac = "@macro\nfn m() -> std.meta.Expr:\n    return @quote: K\n";
    let head = "import std.meta\n";
    let (call, import) = ("print(@m())\n", "import K from util\n");
    // The quote stands above the call, between the call and the import, then below the import.
    for (main, call_line) in [
        (format!("{head}{mac}{call}{import}"), 5),
        (format!("{head}{call}{mac}{import}"), 2),
        (format!("{head}{call}{import}{mac}"), 2),
    ] {
        let errs = check_files(&[("util.chz", util), ("main.chz", &main)]);
        assert_eq!(errs.len(), 1, "{main}{errs:?}");
        assert!(
            errs[0].message.contains("is used before its `import`"),
            "{errs:?}"
        );
        assert_eq!(errs[0].span.line, call_line, "{main}{errs:?}");
    }
    for main in [
        format!("{head}{mac}{import}{call}"),
        format!("{head}{import}{call}{mac}"),
    ] {
        let errs = check_files(&[("util.chz", util), ("main.chz", &main)]);
        assert!(errs.is_empty(), "{main}{errs:?}");
    }
}

#[test]
fn an_unknown_built_name_is_reported_at_the_macro_call() {
    let mac =
        "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    return std.meta.ident(\"nope\")\n";
    let main = "import m from mac\nfn f():\n    x := 1\n    print(x, @m())\n";
    let errs = check_files(&[("mac.chz", mac), ("main.chz", main)]);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(errs[0].message.contains("unknown name 'nope'"), "{errs:?}");
    assert_eq!(errs[0].span.line, 4, "{errs:?}");
}

/// The errors and the warnings of a program whose macros expand, as `line: message`.
fn diagnostics(src: &str) -> Vec<String> {
    let graph = expand_files(&[("main.chz", src)]).unwrap_or_else(|e| panic!("{src}{}", e.message));
    let (result, warnings) = crate::checker::check_graph_diags(&graph, None);
    let errors = result.err().unwrap_or_default();
    errors
        .iter()
        .chain(&warnings)
        .map(|e| format!("{}: {}{:?}", e.span.line, e.message, e.help))
        .collect()
}

/// A macro `m` whose quote is a call of a closure with `body`, and a caller with a used `t`.
fn quoted_body(body: &str) -> String {
    format!(
        "import std.meta\n@macro\nfn m(e: std.meta.Expr) -> std.meta.Expr:\n    \
         return @quote: (fn() -> int:\n        {body})()\n\
         fn f(t: int):\n    print(@m(t))\n"
    )
}

#[test]
fn a_message_shows_a_quoted_local_as_written() {
    for (body, want) in [
        ("t := $(e)\n        return t.nope", "no field 'nope'"),
        ("t: str = $(e)\n        return 1", "variable of type str"),
        ("t := $(e)\n        return 1", "unused variable 't'"),
        (
            "for t in [$(e)]: pass\n        return 1",
            "unused variable 't'",
        ),
        (
            "fn t(): pass\n        return $(e)",
            "function 't' is never used",
        ),
        (
            "fn t(a: int): print(a)\n        t()\n        return $(e)",
            "'t' expects 1",
        ),
        (
            "fn t(a: int): print(a)\n        t(a=1, z=2)\n        return $(e)",
            "are: a)",
        ),
        (
            "g := fn(t: int) -> int: t\n        return g(z=1) + $(e)",
            "are: t)",
        ),
        (
            "g := fn(t: int) -> int: t\n        return g",
            "fn(int) -> int",
        ),
        (
            "t := $(e)\n        fn g(k: int = t) -> int:\n            return k\n        return g()",
            "'t' is local here",
        ),
    ] {
        let found = diagnostics(&quoted_body(body));
        assert!(!found.is_empty(), "{body}");
        assert!(found.iter().any(|m| m.contains(want)), "{body}: {found:?}");
        assert!(!found.iter().any(|m| m.contains('$')), "{body}: {found:?}");
    }
}

#[test]
fn a_quoted_local_is_no_use_of_the_callers_name() {
    let found = diagnostics(
        "import std.meta\n@macro\nfn m() -> std.meta.Expr:\n    \
         return @quote: (fn() -> int:\n        t := 1\n        return t)()\n\
         fn f():\n    t := 5\n    print(@m())\n",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].starts_with("8: unused variable 't'"), "{found:?}");
    // A near name in the caller's code is not the quote's.
    let src =
        quoted_body("tally := 1\n        return tally + $(e)").replace("@m(t)", "@m(t + taly)");
    let found = diagnostics(&src);
    assert!(
        found.iter().any(|m| m == "8: unknown name 'taly'None"),
        "{found:?}"
    );
}

#[test]
fn a_quoted_bare_pattern_head_is_a_variant_that_the_module_imports() {
    let lib = "enum C:\n    Red\n    Green\n";
    let mac = "import std.meta\n@macro\nfn m(e: std.meta.Expr) -> std.meta.Expr:\n    \
               return @quote: (fn() -> int:\n        return match $(e):\n            \
               Red: 1\n            _: 2)()\n";
    let head = "import C from lib\nimport Red from C\n";
    let main = |rest: &str| format!("{head}{rest}x: int = @m(C.Green)\nprint(x, Red)\n");
    let own = main(mac);
    let imported = main("import m from mac\n");
    for main in [own, imported] {
        let files = [("lib.chz", lib), ("mac.chz", mac), ("main.chz", &main)];
        let graph = expand_files(&files).expect("expands");
        let (result, warnings) = crate::checker::check_graph_diags(&graph, None);
        assert!(
            result.is_ok() && warnings.is_empty(),
            "{main}{result:?}{warnings:?}"
        );
    }
}

#[test]
fn a_quoted_bare_variant_that_nothing_imports_is_no_catch_all() {
    let mac = "import std.meta\n@macro\nfn m(e: std.meta.Expr) -> std.meta.Expr:\n    \
               return @quote: (fn() -> int:\n        return match $(e):\n            \
               Red: 1\n            _: 2)()\n";
    let main = "import m from mac\nenum C:\n    Red\n    Green\nx: int = @m(C.Green)\n";
    let errs = check_files(&[("mac.chz", mac), ("main.chz", main)]);
    assert_eq!(errs.len(), 1, "{errs:?}");
    assert!(
        errs[0].message.contains("write it qualified as 'C.Red'"),
        "{errs:?}"
    );
}

#[test]
fn a_nested_fns_default_is_a_read_of_the_other_modules_binding() {
    let body = "fn h(a: str = S) -> str: return a\n    n := h()";
    for result in expand_reader(&reader("import S from cfg", "", body)) {
        let Err(e) = result else {
            panic!("expected a refusal");
        };
        assert!(
            e.message.contains("a macro may not read `cfg.S`"),
            "{}",
            e.message
        );
        assert_eq!(e.span.line, 5, "{}", e.message);
    }
}
