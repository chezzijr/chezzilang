//! Go-to-definition, document highlight, find references and rename.

use super::*;

// ---------------------------------------------------------------------------
// Navigation: go-to-definition (`textDocument/definition`) and document highlight.
// ---------------------------------------------------------------------------

fn def(src: &str, line: u32, ch: u32) -> Option<Location> {
    definition(
        Path::new("/nonexistent/chezzi_editor/buf.chz"),
        src,
        line,
        ch,
    )
}

#[test]
fn definition_local_use_jumps_to_binding() {
    let loc = def("x := 1\nprint(x)\n", 1, 6).expect("definition on local use");
    assert_eq!((loc.line, loc.col), (0, 0));
    assert_eq!((loc.end_line, loc.end_col), (0, 1));
}

#[test]
fn definition_fn_call_jumps_to_decl() {
    let loc = def("fn f() -> int {\n    return 1\n}\nf()\n", 3, 0).expect("definition on fn call");
    assert_eq!((loc.line, loc.col, loc.end_col), (0, 3, 4));
}

#[test]
fn definition_param_use_jumps_to_param() {
    let loc = def("fn f(a: int) {\n    return a\n}\n", 1, 11).expect("definition on param use");
    assert_eq!((loc.line, loc.col), (0, 5));
}

#[test]
fn definition_global_use_jumps_to_top_level_let() {
    let loc = def("LIM := 10\nprint(LIM)\n", 1, 6).expect("definition on global use");
    assert_eq!((loc.line, loc.col), (0, 0));
}

#[test]
fn definition_struct_annotation_jumps_to_struct_decl() {
    let loc =
        def("struct P {\n    x: int\n}\np: P = P(1)\n", 3, 3).expect("definition on type token");
    assert_eq!((loc.line, loc.col, loc.end_col), (0, 7, 8));
}

#[test]
fn definition_enum_variant_jumps_to_variant_decl() {
    let loc = def("enum E {\n    A\n    B\n}\nx := E.A\n", 4, 7).expect("definition on variant");
    assert_eq!((loc.line, loc.col, loc.end_col), (1, 4, 5));
}

#[test]
fn definition_for_binding_use_jumps_to_loop_var() {
    let loc = def("for i in [1,2] {\n    print(i)\n}\n", 1, 10).expect("definition on loop var");
    assert_eq!((loc.line, loc.col), (0, 4));
}

#[test]
fn definition_off_a_symbol_is_none() {
    assert_eq!(def("x := 1\n", 0, 3), None); // on the space
    assert_eq!(def("x := \"s\"\n", 0, 7), None); // inside a string
}

#[test]
fn definition_across_modules_jumps_to_the_source_decl() {
    // Two files on disk so the resolver can load the imported module; the entry's live text is
    // passed separately (as the LSP does for an unsaved buffer).
    let dir = std::env::temp_dir().join(format!(
        "chezzi_def_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let main = dir.join("main.chz");
    let lib = dir.join("lib.chz");
    std::fs::write(&lib, "fn helper() -> int {\n    return 7\n}\n").unwrap();
    std::fs::write(&main, "import lib\ny := lib.helper()\n").unwrap();
    let loc = definition(&main, "import lib\ny := lib.helper()\n", 1, 9)
        .expect("definition on cross-module member");
    assert_eq!(loc.path, lib);
    assert_eq!((loc.line, loc.col, loc.end_col), (0, 3, 9));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn document_highlights_every_token_but_not_comments_or_strings() {
    let src = "x := 1\nprint(x)\n# x in a comment\ns := \"x\"\n";
    let hits = document_highlights(src, 0, 0);
    assert_eq!(hits.len(), 2, "got: {hits:#?}");
    assert_eq!((hits[0].line, hits[0].col), (0, 0));
    assert_eq!((hits[1].line, hits[1].col), (1, 6));
}

#[test]
fn document_highlights_none_on_a_non_identifier() {
    assert!(document_highlights("x := 1\n", 0, 3).is_empty()); // on `:=`
    assert!(document_highlights("s := \"x\"\n", 0, 7).is_empty()); // inside a string
}

#[test]
fn definition_or_pattern_binder_jumps_to_first_alternative() {
    let src = "enum E {\n    A(int)\n    B(int)\n}\nfn f(v: E) {\n    match v {\n        E.A(x) | E.B(x) {\n            print(x)\n        }\n    }\n}\n";
    let loc = def(src, 7, 18).expect("definition on an or-pattern binder use");
    assert_eq!((loc.line, loc.col, loc.end_col), (6, 12, 13));
}

// ---------------------------------------------------------------------------
// Find references and rename.
// ---------------------------------------------------------------------------

fn refs(src: &str, line: u32, ch: u32) -> Vec<Location> {
    references(
        Path::new("/nonexistent/chezzi_editor/buf.chz"),
        src,
        line,
        ch,
    )
}

fn ref_ranges(locs: &[Location]) -> Vec<(u32, u32)> {
    locs.iter().map(|l| (l.line, l.col)).collect()
}

#[test]
fn references_a_local_but_not_a_shadow() {
    let src = "x := 1\nfn f() {\n    x := 2\n    print(x)\n}\nprint(x)\n";
    let locs = refs(src, 0, 0);
    assert_eq!(ref_ranges(&locs), vec![(0, 0), (5, 6)]);
}

#[test]
fn references_none_on_a_value_receiver_method() {
    // A method reached through a VALUE (`p.bump()`) has no declaration span yet (the go-to-definition
    // gap this plan still carries), so references stay empty rather than guessing by spelling.
    let src = "struct P {\n    n: int\n    fn bump(self) -> int {\n        return self.n\n    }\n}\np := P(1)\np.bump()\n";
    assert!(refs(src, 7, 3).is_empty());
}

#[test]
fn references_a_struct_declaration() {
    let src = "struct P {\n    x: int\n}\np: P = P(1)\n";
    assert_eq!(ref_ranges(&refs(src, 0, 7)), vec![(0, 7), (3, 3), (3, 7)]);
}

#[test]
fn references_an_enum_variant_declaration() {
    let src = "enum E {\n    A\n    B\n}\nx := E.A\n";
    assert_eq!(ref_ranges(&refs(src, 1, 4)), vec![(1, 4), (4, 7)]);
}

#[test]
fn references_a_free_function_across_modules() {
    let dir = std::env::temp_dir().join(format!(
        "chezzi_refs_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.chz"),
        "fn helper() -> int {\n    return 1\n}\n",
    )
    .unwrap();
    let main = dir.join("main.chz");
    let src = "import lib\nprint(lib.helper())\n";
    std::fs::write(&main, src).unwrap();
    let locs = references(&main, src, 1, 11);
    assert_eq!(locs.len(), 2, "got: {locs:?}");
    assert!(
        locs.iter()
            .any(|l| l.path.ends_with("lib.chz") && (l.line, l.col) == (0, 3))
    );
    assert!(
        locs.iter()
            .any(|l| l.path.ends_with("main.chz") && (l.line, l.col) == (1, 10))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

fn rename_ranges(src: &str, line: u32, ch: u32, new: &str) -> Vec<(u32, u32, u32, u32)> {
    rename(
        Path::new("/nonexistent/chezzi_editor/buf.chz"),
        src,
        line,
        ch,
        new,
    )
    .expect("rename should be allowed")
    .into_iter()
    .flat_map(|f| f.edits)
    .collect()
}

#[test]
fn rename_a_local_rewrites_declaration_and_uses() {
    let src = "x := 1\nprint(x)\n";
    assert_eq!(
        rename_ranges(src, 0, 0, "total"),
        vec![(0, 0, 0, 1), (1, 6, 1, 7)]
    );
}

#[test]
fn rename_a_function_edits_every_module() {
    let dir = std::env::temp_dir().join(format!(
        "chezzi_rename_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.chz"),
        "fn helper() -> int {\n    return 1\n}\n",
    )
    .unwrap();
    let main = dir.join("main.chz");
    let src = "import lib\nprint(lib.helper())\n";
    std::fs::write(&main, src).unwrap();
    let files = rename(&main, src, 1, 11, "twice").expect("rename a free fn");
    assert_eq!(files.len(), 2, "got: {files:?}");
    let lib = files
        .iter()
        .find(|f| f.path.ends_with("lib.chz"))
        .expect("lib edit");
    assert_eq!(lib.edits, vec![(0, 3, 0, 9)]);
    let m = files
        .iter()
        .find(|f| f.path.ends_with("main.chz"))
        .expect("main edit");
    assert_eq!(m.edits, vec![(1, 10, 1, 16)]);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rename_refuses_an_import_alias() {
    let dir = std::env::temp_dir().join(format!(
        "chezzi_alias_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.chz"),
        "fn helper() -> int {\n    return 1\n}\n",
    )
    .unwrap();
    let main = dir.join("main.chz");
    let src = "import helper as h from lib\nprint(h())\n";
    std::fs::write(&main, src).unwrap();
    let err = rename(&main, src, 1, 6, "twice").expect_err("an alias must be refused");
    assert!(err.contains("alias"), "got: {err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn rename_refuses_an_invalid_name_and_a_builtin() {
    let src = "x := 1\n";
    assert!(
        rename(
            Path::new("/nonexistent/chezzi_editor/buf.chz"),
            src,
            0,
            0,
            "struct"
        )
        .expect_err("a keyword")
        .contains("keyword")
    );
    assert!(
        rename(
            Path::new("/nonexistent/chezzi_editor/buf.chz"),
            src,
            0,
            0,
            "1x"
        )
        .expect_err("not an identifier")
        .contains("not a valid name")
    );
    assert!(
        rename(
            Path::new("/nonexistent/chezzi_editor/buf.chz"),
            "print(1)\n",
            0,
            2,
            "show"
        )
        .is_err()
    );
}

#[test]
fn definition_through_another_modules_import_is_the_declaration() {
    let dir = reexport_dir("reexport_def");
    let main = dir.join("main.chz");
    let mut failed = Vec::new();
    // `|` is the cursor; the answer is a line and a column of `lib.chz`.
    for (src, want) in [
        ("import front\nprint(front.f|oo())\n", (0, 3)),
        ("import front\nprint(front.o|ther())\n", (0, 3)),
        ("import front\nprint(front.B|ox(1))\n", (3, 7)),
        ("import front\nprint(front.|K)\n", (6, 0)),
        ("import f|oo from front\n", (0, 3)),
        ("import foo from front\nprint(f|oo())\n", (0, 3)),
        ("import foo as g from front\nprint(|g())\n", (0, 3)),
        ("import other from front\nprint(o|ther())\n", (0, 3)),
        ("import Box from front\nprint(B|ox(1))\n", (3, 7)),
        ("import K from front\nprint(|K)\n", (6, 0)),
    ] {
        let at = src.find('|').unwrap();
        let line = src[..at].matches('\n').count();
        let col = at - src[..at].rfind('\n').map_or(0, |i| i + 1);
        let text = src.replace('|', "");
        let got = definition(&main, &text, line as u32, col as u32);
        let got = got.map(|l| (l.path.ends_with("lib.chz"), l.line, l.col));
        // What a direct import answers.
        let direct = text.replace("front", "lib").replace("other", "foo");
        let twin = definition(
            &main,
            &direct,
            line as u32,
            (col - at_shift(src, at)) as u32,
        );
        let twin = twin.map(|l| (l.path.ends_with("lib.chz"), l.line, l.col));
        if got != twin || got != Some((true, want.0, want.1)) {
            failed.push(format!("{src:?}: {got:?}, direct {twin:?}"));
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// How far `lib` for `front` moves the cursor at byte `at` of `src` to the left.
fn at_shift(src: &str, at: usize) -> usize {
    let start = src[..at].rfind('\n').map_or(0, |i| i + 1);
    2 * src[start..at].matches("front").count()
}

/// The edits of a rename leave a program that checks, however the symbol is reached.
#[test]
fn rename_through_another_modules_import_keeps_the_program() {
    let mut failed = Vec::new();
    for (i, (name, src)) in [
        ("K", "import K from front\nprint(K)\n"),
        ("K", "import front\nprint(front.K)\n"),
        ("Box", "import Box from front\nprint(Box(1).n)\n"),
        ("Box", "import front\nprint(front.Box(1).n)\n"),
        ("foo", "import front\nprint(front.foo())\n"),
        ("foo", "import foo from front\nprint(foo())\n"),
        (
            "foo",
            "import foo from front\nimport other from front\nprint(foo(), other())\n",
        ),
        (
            "foo",
            "import foo from front\nimport front\nprint(foo(), front.other(), front.foo())\n",
        ),
        (
            "foo",
            "import foo from front\nimport foo as g from front\nprint(foo(), g())\n",
        ),
        (
            "foo",
            "import foo from lib\nimport foo as g from lib\nprint(foo(), g())\n",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let dir = reexport_dir(&format!("reexport_rename{i}"));
        let main = dir.join("main.chz");
        std::fs::write(&main, src).unwrap();
        let line = src.lines().count() - 1;
        let col = src.lines().last().unwrap().find(name).unwrap();
        match rename(&main, src, line as u32, col as u32, "fresh") {
            Ok(files) => {
                for f in files {
                    let mut lines: Vec<String> = std::fs::read_to_string(&f.path)
                        .unwrap()
                        .lines()
                        .map(str::to_string)
                        .collect();
                    for (l, c, _, end) in f.edits.iter().rev() {
                        lines[*l as usize].replace_range(*c as usize..*end as usize, "fresh");
                    }
                    std::fs::write(&f.path, lines.join("\n") + "\n").unwrap();
                }
                let now = std::fs::read_to_string(&main).unwrap();
                let errors: Vec<String> = diagnostics(&main, &now)
                    .into_iter()
                    .filter(|d| d.severity == Severity::Error)
                    .map(|d| d.message)
                    .collect();
                let front = std::fs::read_to_string(dir.join("front.chz")).unwrap();
                if !errors.is_empty() || !now.contains("fresh") {
                    failed.push(format!("{src:?}:\n{now}{front}{errors:?}"));
                }
            }
            Err(e) => failed.push(format!("{src:?}: {e}")),
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
