//! Editor-layer unit tests. Moved out of `src/editor/mod.rs`; `super::*` is that module.

use super::*;

fn diag(src: &str) -> Vec<Diag> {
    diagnostics(Path::new("/nonexistent/chezzi_editor/buf.chz"), src)
}

#[test]
fn diag_clean_empty() {
    assert_eq!(diag("x := 1\n"), Vec::new());
}

#[test]
fn diag_parse_error_pos() {
    let ds = diag("x := = 5\n");
    assert!(!ds.is_empty(), "broken syntax should produce a diagnostic");
    // The error is on the first line → 0-based line 0; col 6 (1-based) → 5 (0-based).
    assert_eq!(ds[0].line, 0);
    assert_eq!(ds[0].col, 5);
    assert!(ds[0].end_col > ds[0].col);
}

#[test]
fn diag_type_error_pos() {
    // `zzz` is undefined; the error sits on line 2 (1-based) → 0-based 1, col 6 → 5.
    let ds = diag("a := 1\nb := zzz\n");
    assert!(!ds.is_empty(), "undefined name should produce a diagnostic");
    let d = &ds[0];
    assert_eq!(d.line, 1, "0-based line of the second source line");
    assert!(d.message.contains("zzz"));
    // The squiggle covers the whole `zzz` identifier (col 5..8, 0-based).
    assert_eq!(d.col, 5);
    assert_eq!(d.end_col, 8);
}

/// TICKET-007 criterion 14: a near-miss `help` suggestion rides the LSP's `message` field.
#[test]
fn diag_help_appended_to_message() {
    let ds = diag("struct T:\n    fn tick(self) -> int:\n        return 1\nt := T()\nt.tik()\n");
    assert!(!ds.is_empty(), "method typo should produce a diagnostic");
    let d = &ds[0];
    assert!(d.message.contains("has no method 'tik'"), "got: {d:?}");
    assert!(
        d.message.contains("help: did you mean 'tick'?"),
        "got: {d:?}"
    );
}

/// W8-17 — the LSP squiggle covers the member NAME, not the receiver. `lenght` is a 6-char
/// token starting at 0-based col 3 (1-based col 10, JSON `end_col` 16 minus one at each end).
#[test]
fn diag_member_miss_squiggles_the_member_name() {
    let ds = diag("xs := [1, 2, 3]\nxs.lenght()\n");
    assert!(!ds.is_empty(), "method typo should produce a diagnostic");
    let d = &ds[0];
    assert_eq!(d.line, 1);
    assert_eq!(d.col, 3);
    assert_eq!(d.end_col, 9);
}

fn hov(src: &str, line: u32, ch: u32) -> Option<HoverInfo> {
    hover(
        Path::new("/nonexistent/chezzi_editor/buf.chz"),
        src,
        line,
        ch,
    )
}

#[test]
fn hover_through_a_leading_bom_finds_the_number_token() {
    let h = hov("\u{feff}x := 12345\n", 0, 7).expect("hover on int through a leading BOM");
    assert_eq!(h.display, "int");
}

#[test]
fn semantic_tokens_ignore_a_leading_bom() {
    let src = "x := 12345\ns := \"ab\" # c\n";
    assert_eq!(
        semantic_tokens(&format!("\u{feff}{src}")),
        semantic_tokens(src)
    );
}

/// TICKET-252 -- a string token's extent is the lexer's: a hole may nest a literal of the SAME
/// quote (`"{d["k"]}"`), so a quote scan would end the string at the inner quote. The semantic
/// token, the caret width (`word_end_col`) and a `# comment` after the literal all agree.
#[test]
fn a_string_token_extent_covers_a_same_quote_hole() {
    // line 1: print("{d["k"]}") # c      `"` col 7 .. closing `"` col 16 (1-based)
    let src = "print(\"{d[\"k\"]}\") # c\n";
    let strings: Vec<_> = semantic_tokens(src)
        .into_iter()
        .filter(|t| t.token_type == STRING)
        .collect();
    assert_eq!(strings.len(), 1, "one string token, got {strings:?}");
    assert_eq!(
        (strings[0].line, strings[0].start, strings[0].len),
        (0, 6, 10)
    );
    // The caret of a diagnostic at the opening quote spans the whole literal: 0-based end col 16.
    assert_eq!(word_end_col(src, 1, 7), 16);
    // The `#` after the literal is a comment, and the `#` inside a nested literal is not.
    let src = "print(\"{'#'}\") # c\n";
    let comment_starts: Vec<_> = semantic_tokens(src)
        .into_iter()
        .filter(|t| t.token_type == COMMENT)
        .map(|t| t.start)
        .collect();
    assert_eq!(comment_starts, vec![15]);
    // A literal that runs on past the line is measured to the end of the line, as before.
    assert_eq!(word_end_col("x := \"{a\n", 1, 6), 8);
    // A nested chain of holes deeper than the one-line allowance falls back to the line's end.
    let deep = format!("{}x{}", "\"{".repeat(20), "}\"".repeat(20));
    assert_eq!(word_end_col(&deep, 1, 1) as usize, deep.chars().count());
}

#[test]
fn diag_columns_are_counted_from_the_first_visible_char_after_a_bom() {
    let ds = diag("\u{feff}print(nope)\n");
    assert_eq!((ds[0].line, ds[0].col, ds[0].end_col), (0, 6, 10));
}

#[test]
fn hover_local_type() {
    // `x := 1` — hovering the binding `x` reports its inferred type `int`.
    let h = hov("x := 1\n", 0, 0).expect("hover on local");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_for_binding_decl() {
    // `for i in [1,2,3]:` — hovering the binding `i` at the decl site (right after `for `)
    // reports its inferred element type `int`.
    let h = hov("for i in [1,2,3]:\n    print(i)\n", 0, 4).expect("hover on for binding");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_for_binding_body() {
    // The body use-site of the loop var still resolves (additive decl-site span must not regress).
    let h = hov("for i in [1,2,3]:\n    print(i)\n", 1, 10).expect("hover on for body use");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_prints_carrier_sugar() {
    // A hover reads the one type renderer, so it shows the sugar the user writes.
    let h =
        hov("fn f(x: Map[str, int!str]):\n    print(x)\n", 1, 10).expect("hover on param body use");
    assert_eq!(h.display, "Map[str, int!str]");
}

#[test]
fn hover_destructure_first() {
    // `a, b := (1, 2)` — hovering the first binding `a` (col 0) reports its tuple-element type.
    let h = hov("a, b := (1, 2)\nprint(a)\n", 0, 0).expect("hover on destructure first");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_destructure_second() {
    // The second binding `b` (col 3) reports its own tuple-element type.
    let h = hov("a, b := (1, 2)\nprint(a)\n", 0, 3).expect("hover on destructure second");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_single_let_regression() {
    // The single-name let path must NOT regress when destructure plumbing is added.
    let h = hov("x := 1\n", 0, 0).expect("hover on single let");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_typed_empty_decl_and_use_show_the_annotation() {
    // TICKET-238: a binding's type is known on its own statement, so the decl-site hover and a
    // use before any `push` both show it. The three `hover_refined_empty_*` tests were deleted:
    // their subject was a later `b.push(0)` refining `b := []`, which is now an error.
    let src = "fn main():\n b: List[int] = []\n print(b)\n b.push(0)\nmain()\n";
    let h = hov(src, 1, 1).expect("hover on empty-list decl");
    assert_eq!(h.display, "List[int]");
    let h = hov(src, 2, 7).expect("hover on a use of b before its first push");
    assert_eq!(h.display, "List[int]");
}

#[test]
fn hover_match_variant_bind() {
    // The `n` binding inside a variant pattern `Col.Val(n)` reports the payload type.
    let src =
        "enum Col:\n    Val(int)\n\nc := Col.Val(3)\nmatch c:\n    Col.Val(n):\n        print(n)\n";
    let h = hov(src, 5, 12).expect("hover on match variant bind");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_match_tuple_bind() {
    // The `a` binding inside a tuple pattern `(a, b)` reports its element type.
    let src = "p := (1, 2)\nmatch p:\n    (a, b):\n        print(a)\n";
    let h = hov(src, 2, 5).expect("hover on match tuple bind");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_fn_param_type() {
    // The use of param `a` inside the body reports the declared param type `str`.
    let h = hov("fn f(a: str):\n    a\n", 1, 4).expect("hover on param use");
    assert_eq!(h.display, "str");
}

#[test]
fn hover_fn_name() {
    // A bare use of a function name reports its function type.
    let h = hov("fn f(a: int) -> int:\n    return a\nf\n", 2, 0).expect("hover on fn name");
    assert_eq!(h.display, "fn(a: int) -> int");
}

#[test]
fn hover_literal() {
    // An integer literal reports `int`.
    let h = hov("y := 123\n", 0, 5).expect("hover on literal");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_type_alias_transparent() {
    // Hovering the type token `Id` in `x: Id` shows the RESOLVED type (`int`, the alias body).
    let h = hov("type Id = int\nx: Id = 5\nprint(x)\n", 1, 3).expect("hover on alias type token");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_param_type_token() {
    // The `int` param-type token (line0 col8) hovers to `int`.
    let h = hov("fn f(a: int) -> int:\n    return a\nprint(f(1))\n", 0, 8)
        .expect("hover on param type token");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_return_type_token() {
    // The return-type `int` token (line0 col16) hovers to `int`.
    let h = hov("fn f(a: int) -> int:\n    return a\nprint(f(1))\n", 0, 16)
        .expect("hover on return type token");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_field_type_token() {
    // The struct field-type `int` token (line1 col7) hovers to `int`.
    let h = hov("struct S:\n    x: int\ns := S(1)\nprint(s.x)\n", 1, 7)
        .expect("hover on field type token");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_struct_name_type_token() {
    // The `P` param-type token (line2 col8) hovers to the struct `P`.
    let h = hov(
        "struct P:\n    v: int\nfn g(p: P):\n    print(p.v)\ng(P(1))\n",
        2,
        8,
    )
    .expect("hover on struct-name type token");
    assert_eq!(h.display, "P");
}

#[test]
fn hover_generic_inner_type_token() {
    // The inner `int` of `List[int]` (line0 col9) hovers via composite recursion.
    let h =
        hov("xs: List[int] = [1]\nprint(xs)\n", 0, 9).expect("hover on generic inner type token");
    assert_eq!(h.display, "int");
}

#[test]
fn hover_generic_fn_param_type_no_latch() {
    // The param-type `T` (line0 col11) must show `T` (Ty::Param), not `?` (prepass-latch guard).
    let h = hov("fn f[T](x: T) -> T:\n    return x\nprint(f(1))\n", 0, 11)
        .expect("hover on generic fn param type token");
    assert_eq!(h.display, "T");
}

#[test]
fn hover_native_type_import_shows_doc() {
    // A per-name import of a native/reserved TYPE (`import Shared from std.concurrency`) must
    // show its builtin blurb on the IMPORT-LINE token — not "No information available". `Shared`
    // is at line0 col7. (The annotation use `Shared[int]` already worked via builtin_type_doc.)
    let src = "import Shared from std.concurrency\nfn main():\n    s: Shared[int] = Shared(0)\n    print(s.get())\n";
    let h = hov(src, 0, 7).expect("hover on native-type import token");
    assert!(h.display.contains("Shared"), "display: {:?}", h.display);
    assert!(
        h.doc
            .as_deref()
            .is_some_and(|d| d.contains("cross-task shared cell")),
        "import-line hover should carry the Shared blurb, got: {:?}",
        h.doc
    );
}

#[test]
fn hover_timer_import_shows_func_doc() {
    // `timer` is an ordinary std.time FUNCTION (`timer(ms) -> Channel[bool]`); its import-line token
    // (`import timer from std.time`, `timer` at line0 col7) shows the `#` comment above its decl in
    // `std/time.chz` — the one owner of the text.
    let src = "import timer from std.time\nfn main():\n    t := timer(10)\n    print(1)\n";
    let h = hov(src, 0, 7).expect("hover on timer import token");
    assert_eq!(
        h.doc.as_deref(),
        Some("a channel that delivers `true` once after `ms` milliseconds"),
        "timer import should carry its std decl comment"
    );
}

#[test]
fn hover_generic_param_shadowing_decl_no_doc_leak() {
    // A type param that SHADOWS a documented same-named top-level decl resolves to Ty::Param —
    // an unrelated entity — so its annotation-token hover must NOT borrow the decl's docstring
    // (the name_docs fallback is keyed by bare name). `v: Item` is at line3 col20; the param
    // `Item` shadows the documented `struct Item`.
    let src = "# an item\nstruct Item:\n    x: int\nfn process[Item](v: Item) -> Item:\n    return v\nprint(1)\n";
    let h = hov(src, 3, 20).expect("hover on shadowing param type token");
    assert_eq!(h.display, "Item");
    assert_eq!(
        h.doc, None,
        "type param must not show the shadowed struct's doc"
    );
}

#[test]
fn hover_type_kind_is_type() {
    // A type-annotation hover is classified `HoverKind::Type`.
    let h = hov("x: int = 5\nprint(x)\n", 0, 3).expect("hover on let annotation type token");
    assert_eq!(h.kind, crate::checker::HoverKind::Type);
}

#[test]
fn hover_fn_shows_doc() {
    // A `#` comment immediately above a `fn` becomes its doc, surfaced on hover of the fn's use.
    let h = hov("# greet the world\nfn f():\n    1\nf\n", 3, 0).expect("hover on fn use");
    assert_eq!(h.display, "fn() -> None");
    assert_eq!(h.doc.as_deref(), Some("greet the world"));
}

#[test]
fn hover_doc_multiline_joins() {
    // Stacked `#` lines (no gap) join with a newline.
    let h = hov("# line one\n# line two\nfn f():\n    1\nf\n", 4, 0).expect("hover on fn use");
    assert_eq!(h.doc.as_deref(), Some("line one\nline two"));
}

#[test]
fn hover_doc_blank_line_detaches() {
    // A blank line between two comment blocks detaches the earlier one.
    let h = hov("# detached\n\n# attached\nfn f():\n    1\nf\n", 5, 0).expect("hover on fn use");
    assert_eq!(h.doc.as_deref(), Some("attached"));
}

#[test]
fn hover_doc_on_struct() {
    // Doc on a struct surfaces when hovering the struct constructor.
    let h = hov("# a 2D point\nstruct P:\n    x: int\nP(1)\n", 3, 0).expect("hover on struct ctor");
    assert_eq!(h.doc.as_deref(), Some("a 2D point"));
}

#[test]
fn hover_doc_on_method() {
    // Doc on a method surfaces when hovering the method call.
    let src = "struct C:\n    # double it\n    fn dbl(self) -> int:\n        return 2\nc := C()\nc.dbl()\n";
    let h = hov(src, 5, 2).expect("hover on method call");
    assert_eq!(h.doc.as_deref(), Some("double it"));
}

#[test]
fn hover_doc_on_top_level_let() {
    // Doc on a top-level let surfaces on the binding.
    let h = hov("# the answer\nanswer := 42\n", 1, 0).expect("hover on let binding");
    assert_eq!(h.display, "int");
    assert_eq!(h.doc.as_deref(), Some("the answer"));
}

#[test]
fn hover_inline_trailing_comment_not_doc() {
    // An inline trailing comment on the decl line is not picked up as a doc.
    let h = hov("fn f(): 1  # not a doc\nf\n", 1, 0).expect("hover on fn use");
    assert_eq!(h.doc, None);
}

#[test]
fn hover_local_shadowing_documented_global_has_no_doc() {
    // A param/local that shadows a documented top-level name must NOT borrow the global's doc
    // (`name_docs` is keyed by bare name). Repro from the adversarial review.
    let src = "# the seed value\nseed := 42\nfn f(seed: int) -> int:\n    return seed\n";
    // The param USE inside the body resolves to the local `seed` (scope 1) → no doc.
    let use_h = hov(src, 3, 11).expect("hover on param use");
    assert_eq!(use_h.kind, crate::checker::HoverKind::Local);
    assert_eq!(use_h.doc, None, "local use must not show the global's doc");
    // Guard: the genuine top-level `seed` binding still shows its doc.
    let global_h = hov(src, 1, 0).expect("hover on top-level let");
    assert_eq!(global_h.doc.as_deref(), Some("the seed value"));
}

#[test]
fn hover_none_on_operator() {
    // Hovering the `+` operator (a non-leaf, non-token position) yields no type.
    assert_eq!(hov("a := 1 + 2\n", 0, 7), None);
}

#[test]
fn hover_on_the_erroneous_symbol_shows_unknown() {
    // A program with an error still hovers: the erroneous binding reports the `?` inference got
    // for it, instead of silencing hover on the whole file (see `hover_survives_an_unrelated_error`).
    let h = hov("x := zzz\n", 0, 0).expect("hover on the erroneous binding");
    assert_eq!(h.display, "?");
    assert_eq!(h.kind, crate::checker::HoverKind::Local);
}

#[test]
fn hover_field_access() {
    // Hovering the field name `x` in `p.x` reports the field's type (`int`) and `Field` kind.
    // The Field node anchors recording on the field-name span, not the receiver's start span.
    let src = "struct P:\n    x: int\np := P(1)\np.x\n";
    let h = hov(src, 3, 2).expect("hover on field name");
    assert_eq!(h.display, "int");
    assert_eq!(h.kind, crate::checker::HoverKind::Field);
}

#[test]
fn hover_utf16_emoji() {
    // 🙂 is one char but TWO UTF-16 units. The cursor on `n` arrives as a UTF-16 column; the
    // reverse conversion must land on `n` (str), not slip a column because of the astral char.
    // line 1: `out := "🙂" + n` — `n` is at char col 13, UTF-16 col 14 (🙂 adds one unit).
    let src = "n := \"a\"\nout := \"\u{1f642}\" + n\n";
    let h = hov(src, 1, 14).expect("hover on n after emoji");
    assert_eq!(h.display, "str");
}

#[test]
fn utf16_to_char_col_clamps_mid_surrogate() {
    // "a🙂": 'a' is 1 UTF-16 unit, 🙂 is 2 (cols 1 and 2 both fall within the emoji).
    assert_eq!(utf16_to_char_col("a\u{1f642}", 0), 0); // 'a'
    assert_eq!(utf16_to_char_col("a\u{1f642}", 1), 1); // boundary: start of 🙂
    assert_eq!(utf16_to_char_col("a\u{1f642}", 2), 1); // MID-surrogate → clamp to 🙂's start
    assert_eq!(utf16_to_char_col("a\u{1f642}", 3), 2); // past end → char count
}

#[test]
fn hover_free_fn_callee() {
    // Hovering the CALLEE `inc` of a call `inc(3)` reports the function's signature.
    let src = "fn inc(x: int) -> int:\n    return x + 1\ninc(3)\n";
    let h = hov(src, 2, 0).expect("hover on free-fn callee");
    assert_eq!(h.display, "fn(x: int) -> int");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_struct_ctor_callee() {
    // Hovering the ctor callee `Vec2` of `Vec2(1, 2)` reports a fn from fields to the struct.
    let src = "struct Vec2:\n    x: int\n    y: int\nVec2(1, 2)\n";
    let h = hov(src, 3, 0).expect("hover on struct-ctor callee");
    assert_eq!(h.display, "fn(x: int, y: int) -> Vec2");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_generic_fn_callee() {
    // A generic fn callee reports its DECLARED signature with the type parameters intact.
    let src = "import Arithmetic from std.ops\nfn combine[T: Arithmetic](a: T, b: T) -> T:\n    return a + b\ncombine(1, 2)\n";
    let h = hov(src, 3, 0).expect("hover on generic-fn callee");
    assert_eq!(h.display, "fn(a: T, b: T) -> T");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_builtin_callee_print() {
    // `print` is the file-backed variadic decl `native fn print(...args: Any, sep, end)`, so hover
    // shows its fn type: the variadic `...Any`, then the defaulted keyword-only `sep`/`end` (part of
    // the fn type, `FnLabels::kw_fits`), returning `None`.
    let h = hov("print(\"hi\")\n", 0, 0).expect("hover on builtin print callee");
    assert_eq!(
        h.display,
        "fn(...args: Any, sep: str = …, end: str = …) -> None"
    );
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_builtin_method_str() {
    // CASE 1: a builtin `str` method reports the inference-source signature (receiver stripped).
    let src = "s := \"abc\".upper()\n";
    // `upper` starts at char col 11 (`s := "abc".` is 11 chars).
    let h = hov(src, 0, 11).expect("hover on str builtin method");
    assert_eq!(h.display, "fn() -> str");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_builtin_method_list_len() {
    // `len` is a METHOD (not a free fn): `xs.len()` reports `fn() -> int` via list_method_sig.
    let src = "xs := [1, 2]\nn := xs.len()\n";
    // line 1 `n := xs.` → `len` at char col 8.
    let h = hov(src, 1, 8).expect("hover on list len method");
    assert_eq!(h.display, "fn() -> int");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_stdlib_module_fn() {
    // CASE 2: a stdlib module fn (`math.sqrt`) reports its native FnSig.
    let src = "import std.math\nx := math.sqrt(2.0)\n";
    // line 1 `x := math.` → `sqrt` at char col 10.
    let h = hov(src, 1, 10).expect("hover on std.math.sqrt");
    assert_eq!(h.display, "fn(x: float) -> float");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_method_callee() {
    // Hovering a method name in `c.foo(2)` reports the method's CALL signature (receiver stripped).
    let src = "struct C:\n    n: int\n    fn foo(self, n: int) -> int:\n        return n\nc := C(1)\nc.foo(2)\n";
    let h = hov(src, 5, 2).expect("hover on method callee");
    assert_eq!(h.display, "fn(n: int) -> int");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_enum_variant_callee() {
    // Hovering the variant-name `Val` of `Col.Val(3)` reports the variant's ctor signature.
    let src = "enum Col:\n    Red\n    Val(int)\nCol.Val(3)\n";
    let h = hov(src, 3, 4).expect("hover on enum-variant callee");
    assert_eq!(h.display, "fn(int) -> Col");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_enum_variant_decl_name() {
    // Hovering the variant-name `Val` AT ITS DECLARATION (line 2, col 4) reports the variant's
    // ctor signature, matching the use-site hover (`fn(int) -> Col`).
    let src = "enum Col:\n    Red\n    Val(int)\nCol.Val(3)\n";
    let h = hov(src, 2, 4).expect("hover on enum-variant decl name");
    assert_eq!(h.display, "fn(int) -> Col");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_generic_enum_variant_decl_name() {
    // LATCH/shape guard: a generic enum's variant decl preserves the enum's `Ty::Param` shape —
    // `Full(T)` Displays "fn(T) -> Box[T]" (T not `?`/Unknown). `Full` token starts at line 1 col 4.
    let src = "enum Box[T]:\n    Full(T)\n    Empty\nx := Box[int].Full(3)\n";
    let h = hov(src, 1, 4).expect("hover on generic enum-variant decl name");
    assert_eq!(h.display, "fn(T) -> Box[T]");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_nullary_enum_variant_decl_name() {
    // A no-payload variant decl `Red` (line 1, col 4) Displays "fn() -> Col" — the nullary
    // convention locked by hover_enum_variant_callee.
    let src = "enum Col:\n    Red\n    Val(int)\nCol.Val(3)\n";
    let h = hov(src, 1, 4).expect("hover on nullary enum-variant decl name");
    assert_eq!(h.display, "fn() -> Col");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_enum_variant_receiver() {
    // Hovering the receiver `Col` of `Col.Val(3)` reports the enum type.
    let src = "enum Col:\n    Red\n    Val(int)\nCol.Val(3)\n";
    let h = hov(src, 3, 0).expect("hover on enum-variant receiver");
    assert_eq!(h.display, "Col");
}

#[test]
fn hover_static_method_callee() {
    // Hovering the static-method name `default` of `Foo.default()` reports its call signature.
    let src =
        "struct Foo:\n    x: int\n    fn default() -> Foo:\n        return Foo(0)\nFoo.default()\n";
    let h = hov(src, 4, 4).expect("hover on static-method callee");
    assert_eq!(h.display, "fn() -> Foo");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_builtin_static_method_shows_its_decl() {
    // `List.from_iter` is declared in `std/prelude.chz`; its hover is that declaration's signature.
    let h = hov("xs := List.from_iter([1])\n", 0, 12).expect("hover on List.from_iter");
    assert_eq!(h.display, "fn(xs: S) -> List[T]");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_static_method_receiver() {
    // Hovering the receiver `Foo` of `Foo.default()` reports the struct type.
    let src =
        "struct Foo:\n    x: int\n    fn default() -> Foo:\n        return Foo(0)\nFoo.default()\n";
    let h = hov(src, 4, 0).expect("hover on static-method receiver");
    assert_eq!(h.display, "Foo");
}

#[test]
fn hover_builtin_callee_chr() {
    // CONFIRMING (already green): a bare-name builtin callee (`chr`) records its display sig via
    // callee_display_ty -> builtin_sig. `len(...)` is method-only (not a free fn / not reserved-
    // callable), so `len(x)` is an undefined-name error and is out of scope here.
    let h = hov("chr(65)\n", 0, 0).expect("hover on builtin chr callee");
    assert_eq!(h.display, "fn(n: int) -> str");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_fn_param_decl() {
    // Hovering the param `a` at its DECL site in the signature reports its declared type.
    let h = hov("fn f(a: str):\n    a\n", 0, 5).expect("hover on fn param decl");
    assert_eq!(h.display, "str");
    assert_eq!(h.kind, crate::checker::HoverKind::Param);
}

#[test]
fn hover_method_param_decl() {
    // The same check_fn_body record also covers METHOD param decls.
    let src = "struct C:\n    n: int\n    fn foo(self, n: int) -> int:\n        return n\nc := C(1)\nc.foo(2)\n";
    let h = hov(src, 2, 17).expect("hover on method param decl");
    assert_eq!(h.display, "int");
    assert_eq!(h.kind, crate::checker::HoverKind::Param);
}

#[test]
fn hover_closure_param_decl() {
    // Hovering a closure param `a` at its DECL site reports its annotated type.
    let h =
        hov("f := fn(a: int): a + 1\nprint(f(2))\n", 0, 8).expect("hover on closure param decl");
    assert_eq!(h.display, "int");
    assert_eq!(h.kind, crate::checker::HoverKind::Param);
}

#[test]
fn hover_unannotated_closure_param_decl_in_generic_arg() {
    // An UNANNOTATED closure param passed to a generic fn: its decl-site hover must report the
    // INFERRED type (`int`), not the `?` the generic-arg unification prepass forces. Regression
    // guard for the prepass first-hit-wins latch (the record is gated on `!generic_arg_prepass`).
    let src =
        "fn apply[T](x: T, g: fn(T) -> T) -> T:\n    return g(x)\nprint(apply(1, fn(a): a + 1))\n";
    // line 2: `print(apply(1, fn(a): a + 1))` — the closure param `a` is at char 18.
    let h = hov(src, 2, 18).expect("hover on unannotated closure param decl");
    assert_eq!(h.display, "int");
    assert_eq!(h.kind, crate::checker::HoverKind::Param);
}

#[test]
fn hover_struct_field_decl() {
    // Hovering the field `x` at its DECL site reports its declared type.
    let h = hov("struct P:\n    x: int\np := P(1)\n", 1, 4).expect("hover on struct field decl");
    assert_eq!(h.display, "int");
    assert_eq!(h.kind, crate::checker::HoverKind::Field);
}

#[test]
fn hover_container_ctor_turbofish_callee() {
    // `List[int]()` callee is a bare Ident reaching builtin_sig: the empty ctor takes no argument.
    let h = hov("a := List[int]()\n", 0, 5).expect("hover on List[int] ctor callee");
    assert_eq!(h.display, "fn() -> List[?]");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_container_ctor_bare_callee() {
    // CONFIRMING (already green): bare `List()` ctor callee records the same display sig.
    // (The annotation types the empty list on its own statement — an error would make
    // `hover_type` short-circuit to None before the callee hit is returned.)
    let h = hov("b: List[int] = List()\n", 0, 15).expect("hover on bare List ctor callee");
    assert_eq!(h.display, "fn() -> List[?]");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_map_ctor_turbofish_callee() {
    // CONFIRMING (already green): `Map[str, int]()` callee records its display sig.
    let h = hov("m := Map[str, int]()\n", 0, 5).expect("hover on Map ctor callee");
    assert_eq!(h.display, "fn() -> Map[?, ?]");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

// ===== completion: the members after a `.` =====

fn comp(src: &str, line: u32, ch: u32) -> Vec<String> {
    completion(
        Path::new("/nonexistent/chezzi_editor/buf.chz"),
        src,
        line,
        ch,
    )
    .into_iter()
    .map(|m| m.name)
    .collect()
}

#[test]
fn completion_struct_members() {
    let src = "struct P:\n    x: int\n    y: str\n    fn sum(self) -> int:\n        return self.x\np := P(1, \"a\")\np.\n";
    let names = comp(src, 6, 2);
    assert_eq!(names, ["sum", "x", "y"], "sorted field + method labels");
}

#[test]
fn completion_enum_variants_and_methods() {
    let src = "enum Col:\n    Red\n    Blue\n    fn label(self) -> str:\n        return \"c\"\nc := Col.Red\nc.\n";
    assert_eq!(comp(src, 6, 2), ["label"], "a value has no variants");
    let src = src.replace("\nc.\n", "\nCol.\n");
    assert_eq!(comp(&src, 6, 4), ["Blue", "Red", "label"]);
}

#[test]
fn completion_module_members() {
    let src = "import std.math\nfn f():\n    math.\n";
    let names = comp(src, 2, 9);
    assert!(names.contains(&"sqrt".to_string()), "got: {names:?}");
    assert!(names.contains(&"gcd".to_string()), "got: {names:?}");
    assert!(
        names.contains(&"PI".to_string()),
        "const member, got: {names:?}"
    );
}

#[test]
fn completion_builtin_methods() {
    let src = "xs := List[int]()\nxs.\n";
    let names = comp(src, 1, 3);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");
    assert!(names.contains(&"pop".to_string()), "got: {names:?}");
    assert!(
        !names.iter().any(|n| n.starts_with('_')),
        "private: {names:?}"
    );
}

#[test]
fn completion_filters_by_prefix() {
    let src = "xs := [1]\nxs.pu\n";
    assert_eq!(comp(src, 1, 5), ["push"]);
}

#[test]
fn completion_includes_the_method_doc_and_detail() {
    let src = "xs := [1]\nxs.pu\n";
    let items = completion(Path::new("/nonexistent/chezzi_editor/buf.chz"), src, 1, 5);
    let push = items.first().expect("push item");
    assert_eq!(
        push.display, "fn(v: T) -> None",
        "declared receiverless sig"
    );
    assert_eq!(push.doc.as_deref(), Some("append `v` to the end"));
    assert_eq!(push.kind, crate::checker::MemberKind::Method);
}

#[test]
fn completion_static_methods_are_listed_on_the_type_only() {
    // `value.static_method()` is a type error, so only the type offers one.
    let statics = |src: &str, line: u32, name: &str| {
        let col = src.lines().nth(line as usize).unwrap().len() as u32;
        let path = Path::new("/nonexistent/chezzi_editor/buf.chz");
        completion(path, src, line, col)
            .into_iter()
            .find(|m| m.name == name)
            .map(|m| m.kind)
    };
    let made = Some(crate::checker::MemberKind::Static);
    let user = "struct P:\n    x: int\n    fn make() -> P:\n        return P(1)\n";
    let shape = "enum E:\n    A\n    fn make() -> E:\n        return E.A\n";
    assert_eq!(statics("xs := [1]\nxs.\n", 1, "from_iter"), None);
    assert_eq!(statics("a := List[int].\n", 0, "from_iter"), made);
    assert_eq!(statics(&format!("{user}p := P(1)\np.\n"), 5, "make"), None);
    assert_eq!(statics(&format!("{user}a := P.\n"), 4, "make"), made);
    assert_eq!(statics(&format!("{shape}e := E.A\ne.\n"), 5, "make"), None);
    assert_eq!(statics(&format!("{shape}a := E.\n"), 4, "make"), made);
}

#[test]
fn completion_hides_the_methods_that_hold_schema_defaults() {
    for (receiver, offered) in [("User(1)", "write"), ("User", "read")] {
        let src = format!(
            "import Schema, Decoder, Encoder from std.codec\n\
             struct User(Schema):\n    id: int = 1\na := {receiver}.\n"
        );
        let ch = format!("a := {receiver}.").len() as u32;
        let items = completion(Path::new("/nonexistent/chezzi_editor/buf.chz"), &src, 3, ch);
        let names: Vec<&str> = items.iter().map(|m| m.name.as_str()).collect();
        assert!(names.contains(&offered), "{receiver}: {names:?}");
        assert!(!names.iter().any(|n| n.contains('$')), "{names:?}");
    }
}

#[test]
fn completion_none_outside_member_context() {
    assert!(comp("print(\n", 0, 6).is_empty());
    assert!(comp("x := 1\n", 0, 6).is_empty());
}

#[test]
fn completion_after_call_and_index_receivers() {
    // A call receiver: the members of the call's RESULT type (`List[int]`).
    let src = "fn f() -> List[int]:\n    return [1]\nf().\n";
    let names = comp(src, 2, 4);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");

    // An index receiver.
    let src = "xs := [[1]]\nxs[0].\n";
    let names = comp(src, 1, 6);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");

    // A method-call receiver inside a longer chain.
    let line = "xs.map(fn(x: int) -> int: x).";
    let src = format!("xs := [1]\n{line}\n");
    let names = comp(&src, 1, line.chars().count() as u32);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");

    // A literal receiver.
    let src = "\"x\".\n";
    let names = comp(src, 0, 4);
    assert!(names.contains(&"upper".to_string()), "got: {names:?}");

    // A `)` inside a string argument is not a closer.
    let src = "fn f(s: str) -> List[int]:\n    return [1]\nf(\")\").\n";
    let names = comp(src, 2, 7);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");
}

#[test]
fn completion_self_members_inside_a_method() {
    let src = "struct Cfg:\n    name: str\nstruct App:\n    cfg: Cfg\n    fn go(self) -> str:\n        return self.cfg.\n";
    let names = comp(src, 5, 24);
    assert_eq!(names, ["name"]);
}

/// The program every grid cell is written into: `@` is the statement under test.
const MEMBER_GRID: &str = r#"import std.math
import util

struct P:
    x: int

    fn mag(self) -> int:
        return self.x

    fn next(self) -> P:
        return self

    fn maybe(self) -> P?:
        return ?self

    fn load(self) -> P!:
        return ?self

    fn make() -> P:
        return P(1)

protocol Draw:
    fn draw(self) -> int
    fn blank() -> int
    fn twice(self) -> int:
        return self.draw() * 2

struct Dot(Draw):
    y: int

    fn draw(self) -> int:
        return 1

    fn blank() -> int:
        return 0

fn on_param[T: Draw](v: T, d: util.Shown):
    pass
@T

enum Shape:
    Circle(int)
    Square(int)

    fn area(self) -> int:
        return 1

fn main() -> int!:
    p := P(1)
    opt := ?p
    s := Shape.Circle(1)
    xs := [1]
    m := {"a": [p]}
@
    print(p, opt, s, xs, m)
    return ?0

struct Later:
    late: int
"#;

/// Completion labels at the `|` of `stmt`, written into [`MEMBER_GRID`] beside a `util` module in
/// `dir`.
fn member_grid(dir: &Path, stmt: &str) -> Vec<String> {
    name_grid(dir, "", stmt)
        .into_iter()
        .map(|c| c.label)
        .collect()
}

/// A fresh directory that holds the `util` module of [`MEMBER_GRID`].
fn member_grid_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("chezzi_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("util.chz"),
        "struct Config:\n    port: int\n    fn new() -> Config:\n        return Config(1)\nfn helper() -> int:\n    return 1\nprotocol Shown:\n    fn show(self) -> int\n",
    )
    .unwrap();
    dir
}

/// Every receiver form in every place an expression can be typed: the receiver's members, whatever
/// surrounds the dot. `offered` has to be in the list, `hidden` must not be.
#[test]
fn completion_member_grid() {
    let receivers = [
        ("p", "mag", "Circle"),
        ("p.next()", "mag", "Circle"),
        ("p.next().next()", "mag", "Circle"),
        ("opt?", "mag", "unwrap"),
        ("p.maybe()?", "mag", "unwrap"),
        ("p.load()?", "mag", "unwrap"),
        ("p.maybe()", "unwrap", "mag"),
        ("m[\"a\"][0]", "mag", "push"),
        ("P(1)", "mag", "Circle"),
        ("(p)", "mag", "Circle"),
        ("[p]", "push", "mag"),
        ("{\"a\": 1}", "keys", "mag"),
        ("\"a\"", "upper", "mag"),
        ("s", "area", "Circle"),
        ("Shape", "Circle", "x"),
        ("P", "make", "x"),
        ("List[int]", "from_iter", "len"),
        ("int", "from", "to_float"),
        ("Draw", "twice", "blank"),
        ("Dot(1)", "twice", "mag"),
        ("Dot", "blank", "y"),
        ("math", "sqrt", "mag"),
        ("util", "helper", "mag"),
        ("util.Config", "new", "port"),
        ("Later(1)", "late", "mag"),
    ];
    let contexts = [
        "    @",
        "    a := @",
        "    return @",
        "    print(@)",
        "    print(@",
        "    print(1, @)",
        "    a := [@]",
        "    a := [@",
        "    a := 1 + @",
        "    if @:\n        pass",
        "    if @",
        "    while @",
        "    match @",
        "    for q in @:\n        pass",
        "    for q in @",
        "    for q in xs: print(@)",
        "    for q in xs: print(@",
        "    match s:\n        Shape.Circle(r): print(@)\n        Shape.Square(n): print(n)",
        "    a := xs.map(fn(q: int) -> int: @)",
        "    a := xs.map(fn(q: int) -> int: @",
        "    print(\n        1,\n        @\n    )",
        "    print(\n        @,\n        1)",
        "    print(\"{@}\")",
        "    f := fn(): @",
        "    spawn @",
        "    spawn print(@",
        "    defer @",
        "    assert @",
        "    a, b := 1, @",
        "    a := 1\n    a += @",
        "    if true:\n        pass\n    elif @",
        "    if true: @",
        "    a := ?@",
        "    a := if @",
        "    a := if true: @",
        "    a := opt ?? @",
        "    a := opt else: @",
        "    a := xs[@",
        "    a := {\"k\": @",
        "    a := match @",
    ];
    let dir = member_grid_dir("member_grid");
    let mut failed = Vec::new();
    for (recv, offered, hidden) in receivers {
        for ctx in contexts {
            // `{{` in a string is an escaped brace, so a map literal cannot open a hole.
            if ctx.contains("\"{") && recv.starts_with('{') {
                continue;
            }
            // `spawn` and `defer` take a call, never a `?.` one (grammar.bnf `<taskCall>`).
            if ["    spawn @", "    defer @"].contains(&ctx) && recv.ends_with('?') {
                continue;
            }
            let names = member_grid(&dir, &ctx.replace('@', &format!("{recv}.|")));
            let has = |n: &str| names.iter().any(|x| x == n);
            if !has(offered) || has(hidden) {
                failed.push(format!("{ctx:?} with {recv}: {names:?}"));
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        failed.is_empty(),
        "{} cells failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Receivers that only a binder on the cursor's own line or a surrounding construct gives a type.
#[test]
fn completion_members_by_position() {
    let cases = [
        ("    a := [p].map(fn(q): q.|)", "mag"),
        ("    a := [p].map(fn(q: P) -> int: q.|", "mag"),
        ("    for q in [p]: print(q.|)", "mag"),
        ("    a := [q.| for q in [p]]", "mag"),
        (
            "    match opt:\n        ?q: print(q.|)\n        None: pass",
            "mag",
        ),
        ("    match s:\n        Shape.|", "Circle"),
        (
            "    match s:\n        Shape.Circle(r): pass\n        Shape.S|",
            "Square",
        ),
        ("    match s:\n        Shape.|(r): pass", "Circle"),
        ("    c: util.|", "Config"),
        ("    c: util.| = 1", "Config"),
        ("    c: List[util.|]", "Config"),
        ("    fn g(c: util.|", "Config"),
        ("    fn g(c: util.|) -> int:\n        return 1", "Config"),
        ("    p.|= 3", "x"),
        ("    p.m|ag()", "mag"),
        ("    p.|()", "mag"),
        ("    a := p\n        .|", "mag"),
        ("    a := p.next()\n        .next()\n        .|", "mag"),
        ("    a := (p\n        .next()\n        .m|)", "mag"),
        ("    a := p\n        .|\n        .next()", "mag"),
        ("    a := p.next(\n    ).|", "mag"),
        ("    a := p.maybe()\n        ?.|", "mag"),
        (
            "    match s:\n        Shape.Circle(_) | Shape.|: pass",
            "Square",
        ),
        ("    match s:\n        Shape.Circle(_) | Shape.|", "Square"),
        ("    print(\"\"\"\n{p.|}\"\"\")", "mag"),
        ("    nope(a=p.|)", "mag"),
        ("    nope(p.|)", "mag"),
        ("^    print(v.|)", "draw"),
        ("^    print(v.|)", "twice"),
        ("^    print(T.|)", "blank"),
        ("^    print(d.|)", "show"),
        ("^type Z = util.|", "Config"),
        // A later line is broken, and the cursor's line is a complete block header.
        ("    if p.|x > 0:\n        pass\n    zz := )", "mag"),
        ("    while p.|x > 0:\n        pass\n    zz := )", "mag"),
        ("    for q in p.|:\n        pass\n    zz := )", "mag"),
        ("    match p.|x:\n        _: pass\n    zz := )", "mag"),
        (
            "    fn g(c: util.|Config):\n        pass\n    zz := )",
            "Config",
        ),
    ];
    let dir = member_grid_dir("member_position");
    let mut failed = Vec::new();
    for (stmt, offered) in cases {
        let names = member_grid(&dir, stmt);
        if !names.iter().any(|n| n == offered) {
            failed.push(format!("{stmt:?}: {names:?}"));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
    // Only a protocol can be a bound or a listed protocol.
    for stmt in [
        "^fn g[T: util.|](c: T):\n    pass",
        "^struct Q(util.|):\n    z: int",
    ] {
        assert_eq!(member_grid(&dir, stmt), ["Shown"], "{stmt:?}");
    }
    for stmt in ["    # see p.|", "    a := \"p.|\"", "    a := 1..|"] {
        let names = member_grid(&dir, stmt);
        assert!(!names.iter().any(|n| n == "mag"), "{stmt:?}: {names:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

// ===== a half-typed line BELOW the cursor must not take hover/completion down =====

/// An unterminated `"` after the cursor line: the probe trims it, so completion still answers and a
/// hover on an earlier line still shows the type.
#[test]
fn unterminated_string_after_the_cursor_keeps_completion_and_hover() {
    let src = "fn f():\n    xs := [1]\n    xs.\n\"unclosed\n";
    let names = comp(src, 2, 7);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");
    let h = hov(src, 1, 4).expect("hover on xs above the broken line");
    assert_eq!(h.display, "List[int]");
}

/// The same buffer with the unterminated `"` on the line BEFORE the cursor: the probe would be
/// inside the broken text, so both answer nothing rather than guess.
#[test]
fn unterminated_string_before_the_cursor_fails_honestly() {
    let src = "fn f():\n    \"unclosed\n    xs := [1]\n    xs.\n";
    assert!(comp(src, 3, 7).is_empty());
    assert!(hov(&src.replace("    xs.\n", ""), 2, 4).is_none());
}

/// An unclosed `(` after the cursor is a PARSE error (the lexer succeeds), so the repair drops it
/// and completion still answers. `diagnostics` never sees the repair: it reports the raw buffer's
/// first real error, at its real span.
#[test]
fn unclosed_paren_after_the_cursor_keeps_completion() {
    let src = "fn f():\n    xs := [1]\n    xs.\nf(\n";
    let names = comp(src, 2, 7);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");
    let ds = diag(src);
    assert!(
        !ds.is_empty(),
        "diagnostics must still report the raw buffer"
    );
    assert_eq!(ds[0].line, 2, "the first raw error is the half-typed `xs.`");
}

/// A probe line inside a bracket opened above it: the kept prefix is still unclosed, so the repair
/// appends the missing `]` and the probe runs.
#[test]
fn repair_appends_the_closers_open_on_the_kept_prefix() {
    let src = "xs := [1]\nys := [\n  xs.\n]\n";
    let names = comp(src, 2, 5);
    assert!(names.contains(&"push".to_string()), "got: {names:?}");
}

/// A valid buffer takes the ordinary path: no truncation, the normal probe.
#[test]
fn valid_buffer_probe_is_unchanged() {
    let src = "fn f():\n    xs := [1]\n    xs\n";
    assert_eq!(hov(src, 1, 4).expect("hover on xs").display, "List[int]");
    assert!(comp(src, 2, 7).is_empty(), "no dot, no member context");
}

#[test]
fn completion_none_inside_a_string_or_a_comment() {
    // Prose in a string literal or a comment is not a member access, so no popup (and no insertion
    // into the literal). `xs` exists so the probe WOULD find List members if it were one.
    assert!(comp("xs := [1]\ns := \"xs.\"\n", 1, 9).is_empty());
    assert!(
        comp("xs := [1]\ns := \"xs.\n", 1, 9).is_empty(),
        "an unterminated literal has no Dot token either"
    );
    assert!(comp("xs := [1]\n# see xs.\n", 1, 9).is_empty());
}

#[test]
fn completion_after_an_int_literal_is_a_member_context() {
    // `1.` lexes as Int then Dot (`measure_number` only eats a dot followed by a digit), and
    // `1.to_float()` is valid, so the int method table is the right answer.
    let names = comp("x := 1.\n", 0, 7);
    assert!(
        names.contains(&"to_float".to_string()),
        "int literal methods, got: {names:?}"
    );
}

// ===== builtin / stdlib doc-on-hover (Tier C) =====

#[test]
fn hover_builtin_type_list_shows_methods() {
    // Hovering the `List` ctor callee surfaces its usage blurb + the "methods:" line.
    let h = hov("xs := List[int]()\n", 0, 6).expect("hover on List ctor callee");
    let doc = h
        .doc
        .as_deref()
        .expect("List ctor should carry a Tier-C doc");
    assert!(doc.contains("methods:"), "missing methods line: {doc:?}");
    assert!(doc.contains("push"), "missing push method: {doc:?}");
}

#[test]
fn hover_builtin_type_token_str_shows_doc() {
    // Hovering the `str` type token in an annotation surfaces its usage blurb + methods.
    let h = hov("s: str = \"x\"\n", 0, 3).expect("hover on str type token");
    let doc = h
        .doc
        .as_deref()
        .expect("str token should carry a Tier-C doc");
    assert!(doc.contains("methods:"), "missing methods line: {doc:?}");
    assert!(doc.contains("upper"), "missing upper method: {doc:?}");
}

#[test]
fn hover_native_ctor_shows_its_std_comment() {
    // A `native ctor` is not a first-class fn, so it is not in `functions`; hover must read its
    // harvested sig (the `#` line above the decl in `std/prelude.chz`), not the type's blurb.
    let h = hov("x := float()\n", 0, 5).expect("hover on the float ctor");
    assert_eq!(h.doc.as_deref(), Some("zero float: `0.0`"));
    let h = hov("b := bool()\n", 0, 5).expect("hover on the bool ctor");
    assert_eq!(h.doc.as_deref(), Some("zero bool: `false`"));
}

#[test]
fn hover_native_method_shows_its_std_comment() {
    // A builtin method's doc is the `#` comment above its `native fn` in `std/prelude.chz` — the one
    // owner of the text (no hand-written table).
    let h = hov("xs := List[int]()\nxs.push(1)\n", 1, 3).expect("hover on push");
    assert_eq!(h.doc.as_deref(), Some("append `v` to the end"));
}

#[test]
fn hover_native_struct_method_shows_its_std_comment() {
    // Same path for a scalar's method table (`native struct str` in the prelude).
    let h = hov("s := \"x\"\nu := s.upper()\nprint(u)\n", 1, 7).expect("hover on upper");
    assert_eq!(
        h.doc.as_deref(),
        Some("a new string with every letter uppercased")
    );
}

#[test]
fn hover_module_fn_sqrt_shows_doc() {
    // Hovering `math.sqrt` surfaces the `#` comment above its decl in `std/math.chz`.
    let h = hov("import std.math\nr := math.sqrt(2.0)\n", 1, 10).expect("hover on math.sqrt");
    let doc = h
        .doc
        .as_deref()
        .expect("math.sqrt should carry its std decl comment");
    assert!(
        doc.to_lowercase().contains("square root"),
        "expected 'square root' blurb, got: {doc:?}"
    );
}

#[test]
fn hover_native_fn_value_and_call_show_the_same_doc() {
    // A native module fn's authored doc is attached after the harvest; both the value read
    // (`os.getcwd`) and the call (`os.getcwd()`) must read that ONE post-attach doc, never the
    // harvest-time `std/os.chz` comment for one spelling and the authored blurb for the other.
    let src = "import std.os\ng := os.getcwd\ny := os.getcwd()\n";
    let value = hov(src, 1, 8).expect("hover on os.getcwd as a value");
    let call = hov(src, 2, 8).expect("hover on the os.getcwd call");
    assert!(value.doc.is_some(), "value read lost its doc");
    assert_eq!(value.doc, call.doc, "value and call must show one doc");
}

#[test]
fn hover_builtin_does_not_break_user_doc() {
    // The `.or_else(builtin_type_doc)` fallback must not shadow a user fn's own docstring:
    // a documented user fn still surfaces ITS doc at the call-callee hover (Tier A intact).
    let src = "# doubles n\nfn dbl(n: int) -> int:\n    return n * 2\ndbl(3)\n";
    let h = hov(src, 3, 0).expect("hover on user fn callee");
    assert_eq!(h.doc.as_deref(), Some("doubles n"));
}

#[test]
fn hover_generic_annotation_head_shows_doc() {
    // Hovering the GENERIC head `List` in `xs: List[int]` (goes through Type::Generic) surfaces
    // the builtin usage+methods blurb (Tier-C), same as the non-generic `str` token does.
    let h = hov("xs: List[int] = []\n", 0, 4).expect("hover on List generic head");
    let doc = h
        .doc
        .as_deref()
        .expect("List head should carry a Tier-C doc");
    assert!(doc.contains("methods:"), "missing methods line: {doc:?}");
    assert!(doc.contains("push"), "missing push method: {doc:?}");
}

#[test]
fn hover_imported_type_shows_doc() {
    // Hovering the imported user type `Heap` on the import line surfaces a doc (its own decl
    // docstring carried across the module boundary, else a kind+module fallback).
    let h = hov("import Heap from std.collections\n", 0, 7).expect("hover on imported Heap");
    assert!(
        h.doc.is_some(),
        "imported type should carry a doc, got: {:?}",
        h.doc
    );
}

#[test]
fn hover_imported_generic_head_shows_doc() {
    // Case (a)+(b) together: a later GENERIC use of the imported type (`Heap[int]` head) surfaces
    // the imported doc carried into name_docs by the import-line binding.
    let src = "import Heap from std.collections\nfn f(h: Heap[int]):\n    print(h.len())\n";
    let h = hov(src, 1, 8).expect("hover on Heap generic head in param annotation");
    assert!(
        h.doc.is_some(),
        "imported generic head should carry a doc, got: {:?}",
        h.doc
    );
}

// ===== decl-site NAME-token hovers (Tier A) =====

#[test]
fn hover_struct_decl_name() {
    // Hovering the declared name `P` at `struct P:` reports the struct type.
    let h = hov("struct P:\n    x: int\n", 0, 7).expect("hover on struct decl name");
    assert_eq!(h.display, "P");
    assert_eq!(h.kind, crate::checker::HoverKind::Struct);
}

#[test]
fn hover_struct_decl_name_shows_doc() {
    // A `#` doc immediately above the struct surfaces on its decl-name hover.
    let h = hov("# a point\nstruct P:\n    x: int\n", 1, 7)
        .expect("hover on documented struct decl name");
    assert_eq!(h.display, "P");
    assert_eq!(h.doc.as_deref(), Some("a point"));
}

#[test]
fn hover_enum_decl_name() {
    let h = hov("enum Col:\n    Val(int)\n", 0, 5).expect("hover on enum decl name");
    assert_eq!(h.display, "Col");
    assert_eq!(h.kind, crate::checker::HoverKind::Struct);
}

#[test]
fn hover_type_alias_decl_name() {
    // The alias name reports the aliased type it stands for.
    let h = hov("type Id = int\n", 0, 5).expect("hover on type alias decl name");
    assert_eq!(h.display, "int");
    assert_eq!(h.kind, crate::checker::HoverKind::Struct);
}

#[test]
fn hover_protocol_decl_name() {
    let h = hov("protocol Bar:\n    fn f(self)\n", 0, 9).expect("hover on protocol decl name");
    assert_eq!(h.display, "Bar");
    assert_eq!(h.kind, crate::checker::HoverKind::Struct);
}

#[test]
fn hover_listed_protocol() {
    // A protocol in a struct's or enum's list hovers as the protocol.
    let src = "protocol Bar:\n    fn f(self) -> int\nstruct S(Bar):\n    x: int\n    fn f(self) -> int:\n        return 1\nenum E(Bar):\n    A\n    fn f(self) -> int:\n        return 2\n";
    let h = hov(src, 2, 9).expect("hover on a struct's listed protocol");
    assert_eq!(h.display, "Bar");
    let h = hov(src, 6, 7).expect("hover on an enum's listed protocol");
    assert_eq!(h.display, "Bar");
}

#[test]
fn hover_type_param_decl_fn() {
    // Hovering `T` at the fn DECLARATION `fn id[T](...)` reports the param name.
    let h = hov("fn id[T](x: T) -> T:\n    return x\n", 0, 6).expect("hover on fn type-param decl");
    assert_eq!(h.display, "T");
}

#[test]
fn hover_type_param_decl_struct() {
    // The same enter_type_params record covers a struct's `[T]`.
    let h = hov("struct Box[T]:\n    x: T\n", 0, 11).expect("hover on struct type-param decl");
    assert_eq!(h.display, "T");
}

#[test]
fn hover_assign_lhs() {
    // Hovering the LHS `i` of a reassignment reports its type.
    let h = hov("i := 0\ni = i + 1\n", 1, 0).expect("hover on assign lhs");
    assert_eq!(h.display, "int");
    assert_eq!(h.kind, crate::checker::HoverKind::Local);
}

#[test]
fn hover_method_decl_name() {
    // Hovering the method name at its definition reports the call signature (receiver stripped),
    // matching the call-site method hover.
    let src = "struct C:\n    n: int\n    fn dbl(self) -> int:\n        return self.n * 2\n";
    let h = hov(src, 2, 7).expect("hover on method decl name");
    assert_eq!(h.display, "fn() -> int");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_free_fn_decl_name() {
    // Hovering the free-function name at its definition reports the function signature (no `self`
    // to strip for a free fn), matching the call-site hover. `foo` token starts at col 3.
    let h = hov("fn foo(bar: int) -> int:\n    return bar\n", 0, 3)
        .expect("hover on free fn decl name");
    assert_eq!(h.display, "fn(bar: int) -> int");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_free_fn_decl_name_shows_doc() {
    // The fn-name token surfaces the decl's doc-comment (unlike a param, which has none).
    let h = hov(
        "# doubles it\nfn foo(bar: int) -> int:\n    return bar\n",
        1,
        3,
    )
    .expect("hover on free fn decl name with doc");
    assert_eq!(h.display, "fn(bar: int) -> int");
    assert_eq!(h.doc.as_deref(), Some("doubles it"));
}

#[test]
fn hover_generic_free_fn_decl_name() {
    // LATCH guard: the generic-arg prepass must NOT latch a `?`/Unknown at the fn name; the
    // generic sig Displays its type params. `pick` token starts at col 3.
    let h = hov("fn pick[T](a: T, b: T) -> T:\n    return a\n", 0, 3)
        .expect("hover on generic free fn decl name");
    assert_eq!(h.display, "fn(a: T, b: T) -> T");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

#[test]
fn hover_import_module() {
    let h = hov("import std.math\n", 0, 11).expect("hover on import module name");
    assert_eq!(h.display, "module math");
}

#[test]
fn hover_import_module_alias() {
    let h = hov("import std.math as m\n", 0, 19).expect("hover on import alias");
    assert_eq!(h.display, "module m");
}

#[test]
fn hover_from_import_name() {
    let h = hov("import sqrt from std.math\n", 0, 7).expect("hover on from-import name");
    assert_eq!(h.display, "fn(x: float) -> float");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

/// The `token_type` of the semantic token starting at 0-based `(line, start)`, or `None`.
fn role_at(toks: &[SemTok], line: u32, start: u32) -> Option<u32> {
    toks.iter()
        .find(|t| t.line == line && t.start == start)
        .map(|t| t.token_type)
}

#[test]
fn overlay_roles() {
    // One buffer exercising every AST-derived role. Columns are 0-based UTF-16 (all ASCII here).
    let src = "fn f(p: int) -> int:\n    return p\nstruct S:\n    fld: int\nm := S(1)\na := m.fld\nb := f(2)\nc := 5\n";
    let toks = semantic_tokens(src);
    // fn-decl name → function; param decl → parameter; type annotations (param + return) → type.
    assert_eq!(role_at(&toks, 0, 3), Some(FUNCTION), "fn-decl name");
    assert_eq!(role_at(&toks, 0, 5), Some(PARAMETER), "param decl");
    assert_eq!(role_at(&toks, 0, 8), Some(TYPE), "param type annotation");
    assert_eq!(role_at(&toks, 0, 16), Some(TYPE), "return type annotation");
    // struct field decl → property; its type annotation → type.
    assert_eq!(role_at(&toks, 3, 4), Some(PROPERTY), "struct field decl");
    assert_eq!(role_at(&toks, 3, 9), Some(TYPE), "field type annotation");
    // ctor / fn-call callee → function; field access → property.
    assert_eq!(role_at(&toks, 4, 5), Some(FUNCTION), "ctor callee");
    assert_eq!(role_at(&toks, 5, 7), Some(PROPERTY), "field access");
    assert_eq!(role_at(&toks, 6, 5), Some(FUNCTION), "fn-call callee");
    // A plain local binding + a param USE stay variable (only DECL sites are roled).
    assert_eq!(role_at(&toks, 7, 0), Some(VARIABLE), "plain local");
    assert_eq!(role_at(&toks, 1, 11), Some(VARIABLE), "param use");
}

/// Each protocol a struct or enum lists is a type name, and so is a type argument of one.
#[test]
fn protocol_list_roles() {
    let src = "protocol P:\n    fn f(self) -> int\nstruct S(P, m.Q[int]):\n    x: int\nenum E(P):\n    A\n";
    let toks = semantic_tokens(src);
    assert_eq!(role_at(&toks, 2, 9), Some(TYPE), "listed protocol");
    assert_eq!(
        role_at(&toks, 2, 12),
        Some(TYPE),
        "qualified listed protocol"
    );
    assert_eq!(
        role_at(&toks, 2, 16),
        Some(TYPE),
        "listed protocol's type argument"
    );
    assert_eq!(role_at(&toks, 4, 7), Some(TYPE), "enum's listed protocol");
}

/// `from` is a keyword, but as a member or method name it is highlighted as one; `import a from m`
/// keeps the keyword.
#[test]
fn from_member_name_roles() {
    let src = "import a from m\nstruct Q:\n    fn from(x: int) -> int:\n        return x\nprotocol P:\n    fn from(x: int) -> int\nb := Q.from(2)\nc := q?.from\n";
    let toks = semantic_tokens(src);
    assert_eq!(role_at(&toks, 0, 9), Some(KEYWORD), "import ... from");
    assert_eq!(role_at(&toks, 2, 7), Some(FUNCTION), "struct method name");
    assert_eq!(role_at(&toks, 5, 7), Some(FUNCTION), "protocol method name");
    assert_eq!(role_at(&toks, 6, 7), Some(FUNCTION), "static call");
    assert_ne!(role_at(&toks, 7, 8), Some(KEYWORD), "optional-chain member");
}

#[test]
fn overlay_graceful_on_parse_error() {
    // A mid-edit unparseable buffer: the overlay is empty and semantic_tokens degrades to
    // lexer-only (every ident VARIABLE) WITHOUT panicking and still emits tokens.
    let toks = semantic_tokens("fn f( := = bad\n");
    assert!(
        !toks.is_empty(),
        "tokens must still be emitted on a parse error"
    );
    for t in &toks {
        assert_ne!(
            t.token_type, FUNCTION,
            "no overlay role should leak from an unparseable buffer"
        );
    }
    // The identifiers `f` and `bad` are present and classified VARIABLE (no role override).
    assert_eq!(
        role_at(&toks, 0, 3),
        Some(VARIABLE),
        "ident f stays variable"
    );
}

/// An unterminated `"` on a later line must not throw away the tokens already scanned: a buffer is
/// mid-edit most of the time it is being typed, so line 1 keeps its highlighting.
#[test]
fn unterminated_string_keeps_earlier_tokens() {
    let toks = semantic_tokens("fn f()\n    \"oops\n");
    assert_eq!(role_at(&toks, 0, 0), Some(KEYWORD), "fn before the error");
    assert_eq!(
        role_at(&toks, 0, 3),
        Some(VARIABLE),
        "name before the error"
    );
}

/// Same for an unterminated bytes literal (`b"…`), whose opener is two chars.
#[test]
fn unterminated_bytes_keeps_earlier_tokens() {
    let toks = semantic_tokens("x := 1\ny := b\"oops\n");
    assert_eq!(
        role_at(&toks, 0, 0),
        Some(VARIABLE),
        "name before the error"
    );
    assert_eq!(
        role_at(&toks, 0, 5),
        Some(NUMBER),
        "number before the error"
    );
}

/// An unclosed bracket is not a lex error (layout is suppressed inside brackets), so the whole
/// buffer highlights. Pinned: this must not regress to an empty token list.
#[test]
fn unclosed_bracket_keeps_base_tokens() {
    for src in ["f(\n", "xs := [1,\n", "m := {\n"] {
        let toks = semantic_tokens(src);
        assert!(!toks.is_empty(), "no tokens for {src:?}");
    }
    assert_eq!(
        role_at(&semantic_tokens("xs := [1,\n"), 0, 0),
        Some(VARIABLE)
    );
}

/// Build the measured worst-parser-accepted-depth source: `R(0) = "a"`, `R(k) = "f(g(" +
/// R(k-1) + ")" + ".f".repeat(498) + ")"`. `lv = 15` is the deepest level the parser still
/// accepts; `lv = 16` trips the parser's own "expression nested too deeply" — this is a
/// MEASURED value, not re-derived here.
fn deep_but_legal_source(lv: usize) -> String {
    fn r(k: usize) -> String {
        if k == 0 {
            "a".to_string()
        } else {
            format!("f(g({}){})", r(k - 1), ".f".repeat(498))
        }
    }
    format!("x := {}\n", r(lv))
}

/// Regression for W7-50: `semantic_tokens` used to run its post-parse AST walk (`overlay_expr`,
/// recursing once per node) on the CALLER's stack. `chezzi-lsp`'s `textDocument/semanticTokens/full`
/// calls it from a `#[tokio::main]` worker with the default ~2 MiB stack — far smaller than the
/// 8 MiB CLI main thread — so a deep-but-PARSER-ACCEPTED buffer (a left-leaning chain the parser's
/// own recursive `MAX_DEPTH` guard never sees, only its `MAX_AST_DEPTH` fold-depth bound) would
/// SIGABRT the language server. `semantic_tokens` now hops onto the dedicated 1 GiB front-end
/// stack (`crate::on_frontend_stack`), same as `diagnostics`/`hover`.
///
/// On regression this test ABORTS the whole test-process run rather than failing a single
/// assertion — the same honesty `parser::tests::deep_nesting_errors_not_crash`'s doc-comment
/// gives its own stack-overflow class: a red run here looks like a killed `cargo test` process,
/// not a reported failure line.
#[test]
fn deep_but_legal_input_does_not_crash_semantic_tokens() {
    use crate::{lexer, parser};
    let src = deep_but_legal_source(15);
    // Fails loudly (not silently going shallow) if `MAX_DEPTH`/`MAX_AST_DEPTH` ever move.
    assert!(
        parser::parse(lexer::tokenize(&src).unwrap()).is_ok(),
        "fixture must still be parser-accepted at lv=15"
    );
    let handle = std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024) // matches the tokio default the LSP worker actually gets
        .spawn(move || crate::editor::semantic_tokens(&src))
        .expect("spawn 2 MiB probe thread");
    let toks = handle
        .join()
        .expect("semantic_tokens must not crash the 2 MiB worker");
    assert!(!toks.is_empty());
}

fn st(line: u32, start: u32, len: u32, ty: u32) -> SemTok {
    SemTok {
        line,
        start,
        len,
        token_type: ty,
    }
}

#[test]
fn semtok_fn_keyword() {
    assert_eq!(semantic_tokens("fn"), vec![st(0, 0, 2, KEYWORD)]);
}

#[test]
fn semtok_number_string_ident_op() {
    assert_eq!(semantic_tokens("123"), vec![st(0, 0, 3, NUMBER)]);
    // quotes are part of the highlighted string → `"hi"` is 4 chars.
    assert_eq!(semantic_tokens("\"hi\""), vec![st(0, 0, 4, STRING)]);
    assert_eq!(semantic_tokens("foo"), vec![st(0, 0, 3, VARIABLE)]);
    // `a+b` → variable, operator, variable, all length 1.
    assert_eq!(
        semantic_tokens("a+b"),
        vec![
            st(0, 0, 1, VARIABLE),
            st(0, 1, 1, OPERATOR),
            st(0, 2, 1, VARIABLE)
        ]
    );
}

#[test]
fn semtok_i64_min_magnitude_is_number() {
    // `-9223372036854775808`: the minus is an OPERATOR, the 2^63 magnitude (an IntMinMagnitude
    // token) still highlights as a NUMBER (19 digit chars), same as any int literal.
    assert_eq!(
        semantic_tokens("-9223372036854775808"),
        vec![st(0, 0, 1, OPERATOR), st(0, 1, 19, NUMBER)]
    );
}

#[test]
fn semtok_float_and_raw_and_byte_string() {
    assert_eq!(semantic_tokens("3.14"), vec![st(0, 0, 4, NUMBER)]);
    // r"ab" → 4 chars (r + quotes + ab), classified STRING.
    assert_eq!(semantic_tokens("r\"ab\""), vec![st(0, 0, 5, STRING)]);
    // b"x" → 4 chars.
    assert_eq!(semantic_tokens("b\"x\""), vec![st(0, 0, 4, STRING)]);
}

#[test]
fn semtok_comment_and_hash_in_string() {
    // `x # c` → VARIABLE over x, COMMENT over `# c` (3 chars).
    assert_eq!(
        semantic_tokens("x # c"),
        vec![st(0, 0, 1, VARIABLE), st(0, 2, 3, COMMENT)]
    );
    // A `#` inside a string is part of the STRING, never a comment.
    assert_eq!(semantic_tokens("\"#\""), vec![st(0, 0, 3, STRING)]);
}

#[test]
fn semtok_delta_encode() {
    // "fn\nx" → keyword then variable on the next line.
    let toks = semantic_tokens("fn\nx");
    assert_eq!(toks, vec![st(0, 0, 2, KEYWORD), st(1, 0, 1, VARIABLE)]);
    // delta-encoded: [dLine, dStart, len, type, modifiers] per token.
    assert_eq!(
        encode_semantic_tokens(&toks),
        vec![0, 0, 2, KEYWORD, 0, 1, 0, 1, VARIABLE, 0]
    );
}

#[test]
fn semtok_multiline_string_splits_per_line() {
    // A triple-quoted string spanning lines must NOT emit one token whose length runs past
    // end-of-line (LSP tokens are single-line). It splits into one STRING token per line.
    let toks = semantic_tokens("\"\"\"\nab\n\"\"\"\n");
    let strs: Vec<SemTok> = toks
        .into_iter()
        .filter(|t| t.token_type == STRING)
        .collect();
    assert_eq!(
        strs,
        vec![
            st(0, 0, 3, STRING), // opening """
            st(1, 0, 2, STRING), // ab
            st(2, 0, 3, STRING), // closing """
        ]
    );
}

#[test]
fn semtok_utf16_astral_columns() {
    // 🙂 is one Unicode scalar but TWO UTF-16 code units. LSP positions default to UTF-16, so
    // the `+` and `x` after the string must land at UTF-16 columns 4 and 5, not char columns 3/4.
    let toks = semantic_tokens("\"🙂\"+x");
    assert_eq!(
        toks,
        vec![
            st(0, 0, 4, STRING),   // "🙂" = 1 + 2 + 1 UTF-16 units
            st(0, 4, 1, OPERATOR), // +
            st(0, 5, 1, VARIABLE), // x
        ]
    );
}

#[test]
fn diag_utf16_astral_column() {
    // An emoji before the error token shifts every later column by one UTF-16 unit.
    let ds = diag("a := \"🙂\" + zzz\n");
    assert!(!ds.is_empty(), "undefined name should produce a diagnostic");
    let d = &ds[0];
    assert!(d.message.contains("zzz"));
    // `zzz` starts at char col 11 (0-based); UTF-16 col is 12 (🙂 adds one extra unit).
    assert_eq!(d.col, 12);
    assert_eq!(d.end_col, 15); // 12 + 3 chars of "zzz"
}

/// W7-21 — a CALL through a module global that holds a fn value (`l.BARE()`) hovers the member
/// name with its function type, exactly like a call on a declared module `fn`. The value form
/// (`x := l.BARE`) always hovered; the call form did not exist until the member became callable,
/// so it would have shipped as a silent hole. Needs real files on disk: `hover` resolves the
/// module graph from the entry PATH.
#[test]
fn hover_module_fn_value_member_call() {
    let dir = std::env::temp_dir().join(format!("chezzi_hov_w721_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("k.chz"), "fn one() -> int:\n    return 1\n").unwrap();
    std::fs::write(
        dir.join("l.chz"),
        "import k\n# the bare fn value\nBARE := k.one\n",
    )
    .unwrap();
    let src = "import l\nprint(l.BARE())\nprint(l.BARE)\n";
    let entry = dir.join("main.chz");
    std::fs::write(&entry, src).unwrap();
    // `BARE` starts at char col 8 on both lines (`print(l.BARE...)`).
    let call = hover(&entry, src, 1, 8);
    let value = hover(&entry, src, 2, 8);
    let _ = std::fs::remove_dir_all(&dir);
    let call = call.expect("hover on a module fn-value member call");
    let value = value.expect("hover on a module fn-value member read");
    assert_eq!(call.display, "fn() -> int");
    assert_eq!(value.display, "fn() -> int");
    assert_eq!(
        call.doc.as_deref(),
        Some("the bare fn value"),
        "the call form must read the same member doc as the value form"
    );
    assert_eq!(value.doc, call.doc);
    assert_eq!(call.kind, crate::checker::HoverKind::Func);
}

/// An unrelated type error must not silence hover: the probe still returns the type recorded for
/// a symbol that checks cleanly on another line.
#[test]
fn hover_survives_an_unrelated_error() {
    let src = "fn f(a: int) -> int:\n    return a\nbad: int = \"no\"\nf(1)\n";
    let h = hov(src, 3, 0).expect("hover on a good symbol beside an unrelated error");
    assert_eq!(h.display, "fn(a: int) -> int");
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

/// A struct ctor reached through a module path (`lib.Point`) hovers like the bare `Point`: each
/// field's name is a label, and the struct's doc crosses the module boundary.
#[test]
fn hover_qualified_struct_ctor_shows_fields_and_doc() {
    let dir = std::env::temp_dir().join(format!("chezzi_hov_qctor_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("lib.chz"),
        "# a point\nstruct Point:\n    x: int\n    y: int\n",
    )
    .unwrap();
    let src = "import lib\np := lib.Point(1, 2)\n";
    let entry = dir.join("main.chz");
    std::fs::write(&entry, src).unwrap();
    let h = hover(&entry, src, 1, 9);
    let _ = std::fs::remove_dir_all(&dir);
    let h = h.expect("hover on a module-qualified struct ctor");
    assert_eq!(h.display, "fn(x: int, y: int) -> Point");
    assert_eq!(h.doc.as_deref(), Some("a point"));
    assert_eq!(h.kind, crate::checker::HoverKind::Func);
}

/// A module-level value's doc-comment crosses the module boundary on its use-site hover.
#[test]
fn hover_module_value_shows_its_doc() {
    let dir = std::env::temp_dir().join(format!("chezzi_hov_mdoc_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.chz"), "# a constant\nVALUE := 42\n").unwrap();
    let src = "import lib\nprint(lib.VALUE)\n";
    let entry = dir.join("main.chz");
    std::fs::write(&entry, src).unwrap();
    let qualified = hover(&entry, src, 1, 10);
    // The per-name import must carry the same doc: on its import line AND at the bare use.
    let from_src = "import VALUE from lib\nprint(VALUE)\n";
    let from_entry = dir.join("fromimp.chz");
    std::fs::write(&from_entry, from_src).unwrap();
    let import_line = hover(&from_entry, from_src, 0, 7);
    let bare_use = hover(&from_entry, from_src, 1, 6);
    let _ = std::fs::remove_dir_all(&dir);

    let qualified = qualified.expect("hover on an imported module value");
    assert_eq!(qualified.display, "int");
    assert_eq!(qualified.doc.as_deref(), Some("a constant"));
    assert_eq!(qualified.kind, crate::checker::HoverKind::Field);

    let import_line = import_line.expect("hover on the from-imported value's name");
    assert_eq!(import_line.doc.as_deref(), Some("a constant"));
    let bare_use = bare_use.expect("hover on the from-imported value's use");
    assert_eq!(bare_use.display, "int");
    assert_eq!(bare_use.doc.as_deref(), Some("a constant"));
}

/// A5 — a type error inside an IMPORTED module carries its own path (not the entry's), and its
/// range is computed against the imported module's own text. The entry's `import core.badmod` line
/// (19 chars) and badmod's own line 1 (16 chars) deliberately differ — and, at the error's column,
/// badmod's char OPENS a six-char string literal (`"oops"`, so `word_end_col` runs to col 15)
/// while the entry's char at that same column is the `r` of `core` (so it would stop at 11) — so
/// computing the range against the WRONG source is detectable rather than coincidentally correct.
#[test]
fn cross_module_diagnostic_carries_its_own_file_and_range() {
    let dir = std::env::temp_dir().join(format!("chezzi_editor_a5_cross_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("core")).unwrap();
    let badmod_path = dir.join("core").join("badmod.chz");
    std::fs::write(&badmod_path, "y: int = \"oops\"\n").unwrap();
    let expected_file = std::fs::canonicalize(&badmod_path).unwrap();
    let entry = dir.join("app.chz");
    let src = "import core.badmod\n";
    let ds = diagnostics(&entry, src);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(ds.len(), 1, "expected exactly one diagnostic: {ds:?}");
    let d = &ds[0];
    assert_eq!(
        d.file.as_deref(),
        Some(expected_file.as_path()),
        "diagnostic must be attributed to the imported module, not the entry"
    );
    assert!(d.message.contains("core.badmod"), "{}", d.message);
    assert_eq!(d.line, 0);
    assert_eq!(d.col, 9);
    assert_eq!(
        d.end_col, 15,
        "range must come from badmod's OWN text (a six-char string literal) — computed against \
             the entry's text at the same column it would wrongly stop at the end of 'core' (11)"
    );
}

/// Negative control for the test above: a diagnostic that genuinely originates in the entry module
/// itself must NOT claim a module path — `Diag::file` stays `None`.
#[test]
fn entry_module_diagnostic_has_no_file() {
    let ds = diag("a := 1\nb := zzz\n");
    assert!(!ds.is_empty(), "undefined name should produce a diagnostic");
    assert_eq!(
        ds[0].file, None,
        "an entry-module diagnostic must not claim a module path"
    );
}

/// A5 — a lex/parse (resolve) error INSIDE an imported module is also attributed to that module,
/// not the entry buffer: the `Err(e)` arm of `diagnostics_inner` gets the same treatment as the
/// `Ok(graph)` arm above.
#[test]
fn resolve_error_in_an_imported_module_is_attributed_to_it() {
    let dir = std::env::temp_dir().join(format!(
        "chezzi_editor_a5_resolve_err_{}",
        std::process::id()
    ));
    std::fs::create_dir_all(dir.join("core")).unwrap();
    let badmod_path = dir.join("core").join("badmod.chz");
    // Syntactically broken — a parse error, not a type error.
    std::fs::write(&badmod_path, "x := = 5\n").unwrap();
    let expected_file = std::fs::canonicalize(&badmod_path).unwrap();
    let entry = dir.join("app.chz");
    let src = "import core.badmod\n";
    let ds = diagnostics(&entry, src);
    let _ = std::fs::remove_dir_all(&dir);

    assert_eq!(ds.len(), 1, "expected exactly one diagnostic: {ds:?}");
    let d = &ds[0];
    assert_eq!(
        d.file.as_deref(),
        Some(expected_file.as_path()),
        "a parse error in an imported module must be attributed to it, not the entry"
    );
    assert_eq!(d.severity, Severity::Error);
    // Same fixture as `diag_parse_error_pos`: col 6 (1-based) → 5 (0-based), computed off badmod's
    // OWN line 1 ("x := = 5"), not the entry's ("import core.badmod").
    assert_eq!(d.line, 0);
    assert_eq!(d.col, 5);
}

/// F1 (Critical regression) — the `Err(e)` arm decided entry-vs-imported with RAW path equality
/// (`p.as_path() != path`). `e.path` for the entry's OWN parse failure is `id.0 =
/// canonical_or_abs(entry_abs)`, which resolves symlinks whenever the file exists; the caller's
/// `path` (from `uri.to_file_path()`) never does. So on a project reached through a symlinked
/// component the two differ even though it IS the entry, the guard wrongly takes the
/// imported-module arm, and the entry's own error is (a) computed against a stale on-disk read
/// instead of the live buffer, and (b) tagged `file: Some(canonical_path)`, which
/// `chezzi-lsp::publish` maps to a DIFFERENT URI than the one the editor has open — the diagnostic
/// is published where nothing listens and silently vanishes.
///
/// Repro: a real symlinked directory, an entry file that EXISTS on disk with stale content, and a
/// live (unsaved) buffer that differs from that stale content but has a parse error at the same
/// structural position. `expected` is computed by running the SAME live source through an ordinary
/// (non-symlinked, non-existent-on-disk) path — that's what a correct implementation must also
/// produce for the symlinked entry: `file: None`, and a range computed from the LIVE buffer, not
/// the stale disk text (the disk text is deliberately built so a wrong-source read is detectable —
/// its char at the error column starts an 8-char word, so a buggy end_col overruns to 14 instead of
/// the live buffer's 7).
#[cfg(unix)]
#[test]
fn entry_own_error_survives_a_symlinked_project_path() {
    use std::os::unix::fs::symlink;

    let base =
        std::env::temp_dir().join(format!("chezzi_editor_a5_symlink_{}", std::process::id()));
    let real_dir = base.join("real");
    let link_dir = base.join("link");
    std::fs::create_dir_all(&real_dir).unwrap();

    // Stale on-disk content: deliberately NOT what the live buffer holds, and its char at the
    // error column (index 6) starts a long word — so misreading it produces a clearly wrong,
    // over-long end_col instead of a merely-off-by-one one.
    let stale_disk_src = "012345abcdefgh\n";
    let entry_real = real_dir.join("app.chz");
    std::fs::write(&entry_real, stale_disk_src).unwrap();

    symlink(&real_dir, &link_dir).unwrap();
    let entry_via_symlink = link_dir.join("app.chz");

    // Live (unsaved) buffer: same broken-`:=` shape as `diag_parse_error_pos`'s fixture
    // ("x := = 5"), with the identifier lengthened by one char so its error column (7, 1-based)
    // lands on the stale disk text's word-starting index.
    let live_src = "xx := = 5\n";

    // Control: the SAME live source at an ordinary path with nothing on disk — ground truth for
    // what the symlinked entry's diagnostic must also look like.
    let expected = diagnostics(
        Path::new("/nonexistent/chezzi_editor/control_app.chz"),
        live_src,
    );
    let actual = diagnostics(&entry_via_symlink, live_src);
    let _ = std::fs::remove_dir_all(&base);

    assert_eq!(
        expected.len(),
        1,
        "control fixture should produce exactly one diagnostic: {expected:?}"
    );
    assert_eq!(
        actual.len(),
        1,
        "expected exactly one diagnostic: {actual:?}"
    );
    let (e, a) = (&expected[0], &actual[0]);

    assert_eq!(
        a.file, None,
        "the entry's OWN parse error must be attributed to the live buffer (file: None), not \
             misrouted to the imported-module arm because canonicalize() resolved the symlink; got {a:?}"
    );
    assert_eq!(a.line, e.line);
    assert_eq!(
        a.col, e.col,
        "start column must be computed from the LIVE buffer, not the stale on-disk copy"
    );
    assert_eq!(
        a.end_col, e.end_col,
        "range must be computed from the LIVE buffer, not the stale on-disk copy"
    );
    assert_eq!(a.message, e.message);
}

/// TICKET-228 (D6) — the prelude still spells the long names in its code; every reader of it
/// must keep parsing it, this one from source text alone.
#[test]
fn prelude_source_gets_a_semantic_overlay() {
    let src = crate::native::std_embed::lookup("prelude.chz").unwrap();
    assert!(!semantic_overlay(src).is_empty());
}

/// TICKET-228 (D6) — hover and diagnostics print a carrier as the user writes it.
#[test]
fn hover_and_diagnostics_name_no_removed_spelling() {
    fn clean(text: &str) {
        let hit = text
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .find(|w| ["Option", "Result", "Some", "Ok", "Err"].contains(w));
        assert_eq!(hit, None, "{text}");
    }
    let cells = [
        ("xs := [1]\ny := xs.pop()\n", 1, 8, "fn() -> int?"),
        ("xs := [1]\ny := xs.pop()\n", 1, 0, "int?"),
        (
            "fn f() -> int!str:\n    return ?1\nz := f()\n",
            2,
            5,
            "fn() -> int!str",
        ),
        ("p := \"1\".to_int()\n", 0, 9, "fn() -> int!"),
    ];
    for (src, line, ch, want) in cells {
        let h = hov(src, line, ch).unwrap_or_else(|| panic!("no hover: {src}"));
        assert_eq!(h.display, want, "{src}");
        clean(&h.display);
        clean(h.doc.as_deref().unwrap_or(""));
    }
    let ds = diag("x: option = 1\n");
    assert_eq!(ds.len(), 1, "{ds:?}");
    assert!(
        ds[0].message.contains("unknown type 'option'"),
        "{}",
        ds[0].message
    );
    clean(&ds[0].message);
}

/// TICKET-271 -- a CRLF file highlights like the same file with LF line breaks, line by line: a
/// multi-line string's extent, a `#` on its last line and a trailing comment end where they end
/// in the LF form. The hover lookup (`token_at`) agrees at every cursor position.
#[test]
fn a_crlf_file_highlights_and_hovers_like_lf() {
    let cells = [
        ("plain string", "s := \"a\nb\nc\n#\"\nx := 1\n"),
        ("triple string", "s := \"\"\"a\n\n\n\n#\"\"\"\nx := 1\n"),
        (
            "hash on the last line",
            "s := \"\"\"a\nb # c\"\"\"  # d\nx := 1  # e\n",
        ),
    ];
    let mut red = Vec::new();
    for (cell, lf) in cells {
        let crlf = lf.replace('\n', "\r\n");
        let (want, got) = (semantic_tokens(lf), semantic_tokens(&crlf));
        for (line0, text) in lf.lines().enumerate() {
            let on = |toks: &[SemTok]| -> Vec<SemTok> {
                toks.iter()
                    .filter(|t| t.line as usize == line0)
                    .cloned()
                    .collect()
            };
            if on(&got) != on(&want) {
                red.push(format!("{cell}: highlight line {line0}: {:?}", on(&got)));
            }
            for col in 0..=text.chars().count() {
                if token_at(&crlf, line0, col) != token_at(lf, line0, col) {
                    red.push(format!("{cell}: token_at line {line0} col {col}"));
                }
            }
        }
        if got.len() != want.len() {
            red.push(format!(
                "{cell}: {} highlights, LF has {}",
                got.len(),
                want.len()
            ));
        }
    }
    assert!(red.is_empty(), "CRLF highlights unlike LF in: {red:#?}");
}

/// TICKET-281 — the hover doc of an annotation head comes from the arm the resolver took: a user
/// `struct str` shows its own docstring, not the builtin `str` blurb.
#[test]
fn hover_user_struct_str_annotation_shows_its_own_doc() {
    let src = "# my text\nstruct str:\n    x: int\nfn f(s: str):\n    pass\n";
    let h = hov(src, 3, 8).expect("hover on user str annotation");
    assert_eq!(h.doc.as_deref(), Some("my text"));
}

/// TICKET-281 — same for a generic head: a user `struct List[T]` shows its own docstring.
#[test]
fn hover_user_generic_list_head_shows_its_own_doc() {
    let src = "# my list\nstruct List[T]:\n    v: T\nfn f(xs: List[int]):\n    pass\n";
    let h = hov(src, 3, 9).expect("hover on user List head");
    assert_eq!(h.doc.as_deref(), Some("my list"));
}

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
    let loc = def("fn f() -> int:\n    return 1\nf()\n", 2, 0).expect("definition on fn call");
    assert_eq!((loc.line, loc.col, loc.end_col), (0, 3, 4));
}

#[test]
fn definition_param_use_jumps_to_param() {
    let loc = def("fn f(a: int):\n    return a\n", 1, 11).expect("definition on param use");
    assert_eq!((loc.line, loc.col), (0, 5));
}

#[test]
fn definition_global_use_jumps_to_top_level_let() {
    let loc = def("LIM := 10\nprint(LIM)\n", 1, 6).expect("definition on global use");
    assert_eq!((loc.line, loc.col), (0, 0));
}

#[test]
fn definition_struct_annotation_jumps_to_struct_decl() {
    let loc = def("struct P:\n    x: int\np: P = P(1)\n", 2, 3).expect("definition on type token");
    assert_eq!((loc.line, loc.col, loc.end_col), (0, 7, 8));
}

#[test]
fn definition_enum_variant_jumps_to_variant_decl() {
    let loc = def("enum E:\n    A\n    B\nx := E.A\n", 3, 7).expect("definition on variant");
    assert_eq!((loc.line, loc.col, loc.end_col), (1, 4, 5));
}

#[test]
fn definition_for_binding_use_jumps_to_loop_var() {
    let loc = def("for i in [1,2]:\n    print(i)\n", 1, 10).expect("definition on loop var");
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
    std::fs::write(&lib, "fn helper() -> int:\n    return 7\n").unwrap();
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
    let src = "enum E:\n    A(int)\n    B(int)\nfn f(v: E):\n    match v:\n        E.A(x) | E.B(x):\n            print(x)\n";
    let loc = def(src, 6, 18).expect("definition on an or-pattern binder use");
    assert_eq!((loc.line, loc.col, loc.end_col), (5, 12, 13));
}

// ---------------------------------------------------------------------------
// Completion: import paths, std modules, bare names.
// ---------------------------------------------------------------------------

fn comp_all(src: &str, line: u32, ch: u32) -> Vec<Completion> {
    completions(
        Path::new("/nonexistent/chezzi_editor/buf.chz"),
        src,
        line,
        ch,
    )
}

fn comp_labels(items: &[Completion]) -> Vec<&str> {
    items.iter().map(|c| c.label.as_str()).collect()
}

#[test]
fn completion_import_std_lists_std_modules() {
    let items = comp_all("import std.\n", 0, 11);
    let names = comp_labels(&items);
    assert!(names.contains(&"std.math"), "got: {names:?}");
    assert!(names.contains(&"std.string"), "got: {names:?}");
    assert!(
        names.contains(&"std.concurrency.collection"),
        "got: {names:?}"
    );
}

#[test]
fn completion_from_import_lists_std_modules() {
    let items = comp_all("import sqrt from std.\n", 0, 21);
    let names = comp_labels(&items);
    assert!(names.contains(&"std.math"), "got: {names:?}");
}

#[test]
fn completion_import_lists_project_modules() {
    let dir = std::env::temp_dir().join(format!(
        "chezzi_comp_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let main = dir.join("main.chz");
    std::fs::write(&main, "").unwrap();
    std::fs::write(dir.join("lib.chz"), "").unwrap();
    std::fs::create_dir_all(dir.join("core")).unwrap();
    std::fs::write(dir.join("core").join("db.chz"), "").unwrap();
    let items = completions(&main, "import \n", 0, 7);
    let names = comp_labels(&items);
    assert!(names.contains(&"lib"), "got: {names:?}");
    assert!(names.contains(&"core.db"), "got: {names:?}");
    assert!(names.contains(&"std.math"), "got: {names:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn completion_bare_name_lists_a_local() {
    let items = comp_all("alpha := 1\nal\n", 1, 2);
    assert!(
        comp_labels(&items).contains(&"alpha"),
        "got: {:?}",
        comp_labels(&items)
    );
}

#[test]
fn completion_bare_name_lists_a_builtin() {
    let items = comp_all("pr\n", 0, 2);
    assert!(
        comp_labels(&items).contains(&"print"),
        "got: {:?}",
        comp_labels(&items)
    );
}

#[test]
fn completion_bare_name_lists_a_param() {
    let items = comp_all("fn f(beta: int):\n    be\n", 1, 6);
    assert!(
        comp_labels(&items).contains(&"beta"),
        "got: {:?}",
        comp_labels(&items)
    );
}

#[test]
fn completion_member_context_still_works() {
    let items = comp_all("struct P:\n    x: int\np := P(1)\np.\n", 3, 2);
    assert!(
        comp_labels(&items).contains(&"x"),
        "got: {:?}",
        comp_labels(&items)
    );
}

/// Adversarial-review regression (critical): the import branch sliced `chars[start..char_col]` with
/// `start` past the cursor for a cursor at or inside the `import` keyword, panicking the whole
/// language-server process (`slice index starts at 6 but ends at 0`). No completion request may
/// panic, whatever column the client asks about.
#[test]
fn completion_import_at_a_column_before_the_keyword_does_not_panic() {
    for ch in 0..6 {
        let _ = comp_all("import std.math\n", 0, ch);
    }
}

/// Adversarial-review regression (high): the `textEdit` range ended at the cursor, so accepting a
/// module with the cursor inside the path produced `import std.mathstd.math`. It must cover the
/// whole typed dotted path.
#[test]
fn completion_import_text_edit_covers_the_whole_typed_path() {
    let items = comp_all("import std.math\n", 0, 7);
    let item = items
        .iter()
        .find(|c| c.label == "std.math")
        .expect("std.math offered with the cursor right after `import `");
    assert_eq!(
        item.replace,
        Some((7, 15)),
        "replace must cover `std.math`, not stop at the cursor"
    );
    let item = comp_all("import std.math\n", 0, 10)
        .into_iter()
        .find(|c| c.label == "std.math")
        .expect("std.math offered with the cursor inside the path");
    assert_eq!(item.replace, Some((7, 15)));
}

/// Adversarial-review regression: `find_word` scanned the whole line, so a later word `from` in a
/// trailing comment was read as the import's `from` and completion answered nothing.
#[test]
fn completion_import_ignores_from_inside_a_comment() {
    let items = comp_all("import std.  # from the docs\n", 0, 11);
    assert!(
        comp_labels(&items).contains(&"std.math"),
        "got: {:?}",
        comp_labels(&items)
    );
}

/// Adversarial-review regression: import detection was a char scan, so a line inside a raw string
/// was treated as an import and the item rewrote the string's text. Only a real `import` token
/// opens the module-path context.
#[test]
fn completion_import_inside_a_raw_string_is_not_a_module_path() {
    let items = comp_all("s := r\"\"\"\nimport std.\n\"\"\"\n", 1, 11);
    assert!(
        !comp_labels(&items).iter().any(|l| l.starts_with("std.")),
        "got: {:?}",
        comp_labels(&items)
    );
}

/// Adversarial-review regression: `str::lines` drops the empty line after a trailing newline, so a
/// cursor on the fresh last line (the usual place to start one) answered nothing.
#[test]
fn completion_on_the_fresh_last_line_lists_bare_names() {
    for (src, line) in [("alpha := 1\n", 1), ("", 0)] {
        let items = comp_all(src, line, 0);
        assert!(
            comp_labels(&items).contains(&"print"),
            "src {src:?} line {line}: got {:?}",
            comp_labels(&items)
        );
    }
}

/// Adversarial-review regression: every builtin type was offered, including the ones whose std
/// module must be imported first (`Socket` is `std.net`), so accepting the item produced an
/// `unknown type` error.
#[test]
fn completion_bare_names_skip_module_owned_builtin_types() {
    let items = comp_all("x := 1\n", 1, 0);
    let names = comp_labels(&items);
    for gated in ["Socket", "Writer", "Shared", "ptr"] {
        assert!(
            !names.contains(&gated),
            "{gated} is import-gated: {names:?}"
        );
    }
    for global in ["int", "List", "print"] {
        assert!(names.contains(&global), "missing {global}: {names:?}");
    }
}

/// Adversarial-review regression: the probe-binder filter hid every user name with that prefix.
#[test]
fn completion_bare_names_keep_a_chezzi_prefixed_binding() {
    let items = comp_all("chezzi_data := 1\nchez\n", 1, 4);
    assert!(
        comp_labels(&items).contains(&"chezzi_data"),
        "got: {:?}",
        comp_labels(&items)
    );
}

/// Adversarial-review regression: the index walked every package in the set, listing a transitive
/// dependency under an alias the resolver rejects (`'tool' is not a direct dependency`). Only the
/// entry package's own modules and its DIRECT dependencies are importable.
#[test]
fn completion_import_lists_only_direct_dependencies() {
    let dir = std::env::temp_dir().join(format!(
        "chezzi_compdeps_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    let app = dir.join("app");
    let hello = app.join("deps").join("hello");
    let tool = hello.join("deps").join("tool");
    for d in [&app, &hello, &tool] {
        std::fs::create_dir_all(d).unwrap();
        std::fs::write(d.join("chezzi.toml"), "[project]\nname = \"p\"\n").unwrap();
    }
    std::fs::write(
        app.join("chezzi.toml"),
        "[project]\nname = \"app\"\n\n[dependencies]\nhello = { path = \"deps/hello\" }\n",
    )
    .unwrap();
    std::fs::write(
        hello.join("chezzi.toml"),
        "[project]\nname = \"hello\"\n\n[dependencies]\ntool = { path = \"deps/tool\" }\n",
    )
    .unwrap();
    std::fs::write(app.join("lib.chz"), "").unwrap();
    std::fs::write(hello.join("hello.chz"), "").unwrap();
    std::fs::write(tool.join("thing.chz"), "").unwrap();
    let main = app.join("main.chz");
    std::fs::write(&main, "").unwrap();

    let items = completions(&main, "import \n", 0, 7);
    let names = comp_labels(&items);
    assert!(names.contains(&"lib"), "got: {names:?}");
    assert!(names.contains(&"hello.hello"), "got: {names:?}");
    assert!(
        !names.contains(&"hello"),
        "a dependency's own modules are not importable unprefixed: {names:?}"
    );
    assert!(
        !names.contains(&"tool.thing") && !names.contains(&"thing"),
        "a transitive dependency is not importable: {names:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

// ---------------------------------------------------------------------------
// Signature help and parameter-name inlay hints.
// ---------------------------------------------------------------------------

fn sig(src: &str, line: u32, ch: u32) -> Option<Signature> {
    signature_help(
        Path::new("/nonexistent/chezzi_editor/buf.chz"),
        src,
        line,
        ch,
    )
}

fn hints(src: &str) -> Vec<InlayHint> {
    inlay_hints(Path::new("/nonexistent/chezzi_editor/buf.chz"), src)
}

#[test]
fn signature_help_lists_a_direct_call() {
    let src = "fn add(a: int, b: str) -> bool:\n    return true\nx := add(\n";
    let s = sig(src, 2, 9).expect("cursor in the argument list");
    assert_eq!(s.signature, "fn(a: int, b: str) -> bool");
    assert_eq!(s.params, ["a: int", "b: str"]);
    assert_eq!(s.active, 0);
}

#[test]
fn signature_help_tracks_the_active_parameter() {
    let src = "fn add(a: int, b: str) -> bool:\n    return true\nx := add(1, \n";
    assert_eq!(sig(src, 2, 12).expect("second argument").active, 1);
    // The outermost call wins: the inner one is closed.
    let src = "fn add(a: int, b: int) -> int:\n    return a\nx := add(add(1, 2), \n";
    assert_eq!(sig(src, 2, 20).expect("outer call").active, 1);
}

#[test]
fn signature_help_reports_a_method_without_the_receiver() {
    let src = "struct P:\n    n: int\n    fn bump(self, by: int) -> int:\n        return by\np := P(1)\np.bump(\n";
    let s = sig(src, 5, 8).expect("cursor in the method's argument list");
    assert_eq!(s.signature, "fn(by: int) -> int");
    assert_eq!(s.params, ["by: int"]);
}

#[test]
fn signature_help_none_outside_a_call() {
    assert_eq!(sig("x := 1\n", 0, 6), None);
    // A `(` inside a string is not a call.
    assert_eq!(sig("s := \"add(1, \"\n", 0, 12), None);
    // A call of a call result has no signature to show.
    assert_eq!(sig("x := f()(\n", 0, 9), None);
}

#[test]
fn inlay_hints_name_each_argument() {
    let src = "fn add(a: int, b: str) -> bool:\n    return true\nx := add(1, \"s\")\n";
    assert_eq!(
        hints(src),
        vec![
            InlayHint {
                line: 2,
                col: 9,
                label: "a:".into()
            },
            InlayHint {
                line: 2,
                col: 12,
                label: "b:".into()
            },
        ]
    );
}

#[test]
fn inlay_hints_skip_a_keyword_argument() {
    let src = "fn add(a: int, b: str) -> bool:\n    return true\nx := add(a=1, b=\"s\")\n";
    assert_eq!(hints(src), Vec::new());
    // A mixed call labels only the positional argument.
    let src = "fn add(a: int, b: str) -> bool:\n    return true\nx := add(1, b=\"s\")\n";
    assert_eq!(
        hints(src),
        vec![InlayHint {
            line: 2,
            col: 9,
            label: "a:".into()
        }]
    );
}

#[test]
fn inlay_hints_skip_a_defaulted_slot() {
    let src = "fn f(a: int, b: int = 2) -> int:\n    return a\nx := f(1)\n";
    assert_eq!(
        hints(src),
        vec![InlayHint {
            line: 2,
            col: 7,
            label: "a:".into()
        }]
    );
}

#[test]
fn inlay_hints_ignore_commas_inside_a_string() {
    let src = "fn f(a: str, b: str) -> None:\n    pass\nf(\"x, y\", \"z\")\n";
    assert_eq!(
        hints(src),
        vec![
            InlayHint {
                line: 2,
                col: 2,
                label: "a:".into()
            },
            InlayHint {
                line: 2,
                col: 10,
                label: "b:".into()
            },
        ]
    );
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
    let src = "x := 1\nfn f():\n    x := 2\n    print(x)\nprint(x)\n";
    let locs = refs(src, 0, 0);
    assert_eq!(ref_ranges(&locs), vec![(0, 0), (4, 6)]);
}

#[test]
fn references_none_on_a_value_receiver_method() {
    // A method reached through a VALUE (`p.bump()`) has no declaration span yet (the go-to-definition
    // gap this plan still carries), so references stay empty rather than guessing by spelling.
    let src = "struct P:\n    n: int\n    fn bump(self) -> int:\n        return self.n\np := P(1)\np.bump()\n";
    assert!(refs(src, 5, 3).is_empty());
}

#[test]
fn references_a_struct_declaration() {
    let src = "struct P:\n    x: int\np: P = P(1)\n";
    assert_eq!(ref_ranges(&refs(src, 0, 7)), vec![(0, 7), (2, 3), (2, 7)]);
}

#[test]
fn references_an_enum_variant_declaration() {
    let src = "enum E:\n    A\n    B\nx := E.A\n";
    assert_eq!(ref_ranges(&refs(src, 1, 4)), vec![(1, 4), (3, 7)]);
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
    std::fs::write(dir.join("lib.chz"), "fn helper() -> int:\n    return 1\n").unwrap();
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
    std::fs::write(dir.join("lib.chz"), "fn helper() -> int:\n    return 1\n").unwrap();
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
    std::fs::write(dir.join("lib.chz"), "fn helper() -> int:\n    return 1\n").unwrap();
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

// ---------------------------------------------------------------------------
// Completion: names by position.
// ---------------------------------------------------------------------------

/// The completions at the `|` of `stmt` in the [`MEMBER_GRID`] buffer, below the lines of `head`.
fn name_grid(dir: &Path, head: &str, stmt: &str) -> Vec<Completion> {
    // `^` puts the statement into the function with a type parameter, not into `main`.
    let (in_param, in_main) = match stmt.strip_prefix('^') {
        Some(s) => (s, "    pass"),
        None => ("", stmt),
    };
    let src = format!("{head}{MEMBER_GRID}")
        .replace("@T", "\0")
        .replace('@', in_main)
        .replace('\0', in_param);
    // The last `|`: an earlier one is an or-pattern's.
    let at = src.rfind('|').expect("a cursor");
    let line = src[..at].matches('\n').count() as u32;
    let ch = (at - src[..at].rfind('\n').map_or(0, |n| n + 1)) as u32;
    completions(
        &dir.join("main.chz"),
        &format!("{}{}", &src[..at], &src[at + 1..]),
        line,
        ch,
    )
}

/// Every kind of name in every place that takes one. Each cell types the first letters of a name.
#[test]
fn completion_name_grid() {
    // A name, and whether a type may start with it.
    let names = [
        ("Later", true),
        ("Shape", true),
        ("Draw", true),
        ("Imported", true),
        ("Atomic", true),
        ("Alias", true),
        ("List", true),
        ("util", true),
        ("xs", false),
        ("print", false),
        ("sqrt", false),
        ("later_fn", false),
    ];
    let head = "import Config as Imported from util\nimport Atomic from std.concurrency\n\
                import sqrt from std.math\n\
                type Alias = Later\nfn later_fn():\n    pass\n";
    let values = [
        "    @",
        "    a := @",
        "    print(@",
        "    print(@)",
        "    nope(@)",
        "    print(1, @",
        "    print(\n        @\n    )",
        "    print(\n        1,\n        @",
        "    return @",
        "    if @",
        "    if @:\n        pass",
        "    for q in xs: print(@",
        "    a := xs.map(fn(q: int) -> int: @)",
        "    a := xs.map(fn(q: int) -> int: @",
        "    a := [@",
        "    a := {\"k\": @",
        "    a := 1 + @",
        "    a += @",
        "    spawn @",
        "    match s:\n        Shape.Circle(r): print(@",
        "    print(\"{@}\")",
        "    print(\"{@",
        "    print(\"got {@",
        "    print(\"got {@\")",
        "    print('got {@",
        "    print(\"\"\"got {@",
        "    print(\"\"\"\n  got {@",
    ];
    let types = [
        "    a: @",
        "    a: @ = 1",
        "    a: List[@",
        "    a: List[@]",
        "    a := List[@]()",
        "    a: @?",
        "    fn g(a: @",
        "    fn g(a: @)",
        "    fn g(a: @) -> int:\n        return 1",
        "    fn g() -> @",
        "    fn g(a: int, b: @",
        "    a := fn(q: @",
        "^fn g(a: @",
        "^fn g() -> @",
        "^type Z = @",
        "^struct Q:\n    f: @",
        "^struct Q:\n    f: @\n    g: int",
        "^struct Q:\n    fn g(self, a: @",
        "^enum Q:\n    A(@",
        "^enum Q:\n    A(@)",
    ];
    let dir = member_grid_dir("name_grid");
    let mut failed = Vec::new();
    for (name, is_type) in names {
        for (ctx, wants_type) in values
            .iter()
            .map(|c| (c, false))
            .chain(types.iter().map(|c| (c, true)))
        {
            let typed = &name[..2];
            let items = name_grid(&dir, head, &ctx.replace('@', &format!("{typed}|")));
            let labels = comp_labels(&items);
            if labels.contains(&name) != (is_type || !wants_type) {
                failed.push(format!("{ctx:?} with {name}: {labels:?}"));
            }
            if labels.iter().any(|l| l.contains("::") || l.contains('$')) {
                failed.push(format!("{ctx:?}: an internal name in {labels:?}"));
            }
        }
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(
        failed.is_empty(),
        "{} cells failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Names that one place binds, imports, call labels, and the places that offer nothing.
#[test]
fn completion_names_by_position() {
    // statement, offered, hidden
    let cases = [
        ("    a := xs.map(fn(quux: int) -> int: qu|)", "quux", ""),
        ("    a := xs.map(fn(quux: int) -> int: qu|", "quux", ""),
        ("    for quux in xs: print(qu|", "quux", ""),
        ("    a := [qu| for quux in xs]", "quux", ""),
        (
            "    match s:\n        Shape.Circle(quux): print(qu|)\n        Shape.Square(n): pass",
            "quux",
            "",
        ),
        ("    match opt:\n        ?quux: qu|", "quux", ""),
        ("    ret|", "return", ""),
        ("    @pri|", "print", ""),
        ("    a := @pri|(1)", "print", ""),
        ("^@pri|\nstruct Q:\n    z: int", "print", ""),
        ("    x| = 1", "xs", ""),
        ("    match s:\n        Sh|", "Shape", "xs"),
        ("    match s:\n        Sh|: pass", "Shape", ""),
        ("    match s:\n        |", "Shape", "xs"),
        ("^fn g[T: Dr|](c: T):\n    pass", "Draw", "Dot"),
        ("^fn g[T: Dr|", "Draw", "Dot"),
        ("^struct Q(Dr|):\n    z: int", "Draw", "Dot"),
        ("^struct Q(Dr|", "Draw", "Dot"),
        ("^struct Q(|):\n    z: int", "Error", "Iterator"),
        ("    a: |", "int", "return"),
        ("^fn g[Tee](a: Te|", "Tee", ""),
        // Call labels.
        (
            "^fn g(alpha: int, beta: int):\n    g(al|",
            "alpha=",
            "beta=",
        ),
        ("^fn g(alpha: int, beta: int):\n    g(|)", "beta=", ""),
        (
            "^fn g(alpha: int, beta: int):\n    g(1, |)",
            "beta=",
            "alpha=",
        ),
        (
            "^fn g(alpha: int, beta: int):\n    g(beta=1, |)",
            "alpha=",
            "beta=",
        ),
        (
            "^fn g(alpha: int, beta: int):\n    g(beta=1, al|",
            "alpha=",
            "alpha",
        ),
        (
            "^fn g(alpha: int, beta: int):\n    g(al|=1, beta=1)",
            "alpha=",
            "xs",
        ),
        ("    a := Later(la|", "late=", ""),
        ("    a := util.Config(po|", "port=", ""),
    ];
    let dir = member_grid_dir("name_position");
    let mut failed = Vec::new();
    for (stmt, offered, hidden) in cases {
        let items = name_grid(&dir, "", stmt);
        let labels = comp_labels(&items);
        if !labels.contains(&offered) || labels.contains(&hidden) {
            failed.push(format!("{stmt:?}: {labels:?}"));
        }
    }
    let items = name_grid(&dir, "", "^struct Q:\n    fn g(self) -> Se|");
    assert!(comp_labels(&items).contains(&"Self"), "{items:?}");
    // A closure parameter and a match binder show their types.
    for stmt in [
        "    a := xs.map(fn(quux): qu|)",
        "    match s:\n        Shape.Circle(quux): print(qu|)\n        Shape.Square(n): pass",
    ] {
        let items = name_grid(&dir, "", stmt);
        let hit = items.iter().find(|c| c.label == "quux");
        assert_eq!(
            hit.and_then(|c| c.detail.as_deref()),
            Some("int"),
            "{stmt:?}"
        );
    }
    // A comment, a string, a new name and a name after `as` offer nothing.
    for stmt in [
        "    # see pr|",
        "    a := \"pr|\"",
        "    a := \"pr|",
        "    a := \"\"\"pr|",
        "    a := \"{p:pr|}\"",
        "    pr| := 1",
        "    fn pr|",
        "    fn g(pr|",
        "    for pr| in xs:\n        pass",
        "^import util as pr|",
        "^struct pr|",
    ] {
        let items = name_grid(&dir, "", stmt);
        if !items.is_empty() {
            failed.push(format!("{stmt:?} offers {:?}", comp_labels(&items)));
        }
    }
    // No std-internal name and no protocol that needs an import.
    let items = name_grid(&dir, "", "    |");
    for hidden in ["_ToJson", "Iterator", "Shared", "Schema"] {
        assert!(!comp_labels(&items).contains(&hidden), "{hidden}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// The names of an import list come from the module (or the enum) after `from`.
#[test]
fn completion_import_names() {
    let cases = [
        ("import | from util", "helper", "print"),
        ("import | from util", "Config", "Shape"),
        ("import hel| from util", "helper", "Config"),
        ("import hel|", "", "help"),
        ("import helper, Con| from util", "Config", "helper"),
        ("import helper, | from util", "Shown", ""),
        ("import Con|, helper from util", "Config", ""),
        ("import sq| from std.math", "sqrt", "print"),
        ("import At| from std.concurrency", "Atomic", ""),
        ("import Dec| from std.codec", "Decoder", "Schema"),
        ("import Cir| from Shape", "Circle", "Square"),
        ("import helper as hel| from util", "", "helper"),
        ("import helper fr|", "from", "print"),
        ("import helper |", "from", "print"),
        ("import helper as h |", "from", "print"),
        ("import helper |", "as", "print"),
    ];
    let dir = member_grid_dir("import_names");
    let mut failed = Vec::new();
    for (stmt, offered, hidden) in cases {
        let items = name_grid(&dir, "", &format!("^{stmt}"));
        let labels = comp_labels(&items);
        if (!offered.is_empty() && !labels.contains(&offered)) || labels.contains(&hidden) {
            failed.push(format!("{stmt:?}: {labels:?}"));
        }
    }
    let items = name_grid(&dir, "", "^import sq| from std.math");
    let sqrt = items.iter().find(|c| c.label == "sqrt").map(|c| &c.detail);
    assert_eq!(sqrt, Some(&Some("fn(x: float) -> float".to_string())));
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `src` with the item `label` (from `module`) accepted at its `|`: the whole name under the cursor is
/// replaced, and the import edit is applied. `None` when it is not offered.
fn accept(path: &Path, src: &str, label: &str, module: Option<&str>) -> Option<String> {
    let at = src.find('|').expect("a cursor");
    let src = src.replacen('|', "", 1);
    let line = src[..at].matches('\n').count();
    let line_start = src[..at].rfind('\n').map_or(0, |n| n + 1);
    let item = completions(path, &src, line as u32, (at - line_start) as u32)
        .into_iter()
        .find(|c| c.label == label && c.module.as_deref() == module)?;
    let (start, end) = match item.replace {
        Some((s, e)) => (line_start + s as usize, line_start + e as usize),
        None => {
            let word = |c: char| crate::lexer::is_word(c);
            let before = src[..at].trim_end_matches(word).len();
            (before, src.len() - src[at..].trim_start_matches(word).len())
        }
    };
    let new = item.insert_text.unwrap_or(item.label);
    let mut out = format!("{}{new}{}", &src[..start], &src[end..]);
    if let Some(edit) = item.import {
        let line_at: usize = out
            .split_inclusive('\n')
            .take(edit.line as usize)
            .map(str::len)
            .sum();
        out.insert_str(line_at + edit.col as usize, &edit.text);
    }
    Some(out)
}

/// Accepting a name that is not in scope gives a buffer where the name resolves.
#[test]
fn completion_auto_import() {
    let conc = Some("std.concurrency");
    let cases = [
        // No import yet.
        (
            "a := Shar|(1)\n",
            "Shared",
            conc,
            "import Shared from std.concurrency\na := Shared(1)\n",
        ),
        // An import of the module is extended, with an alias too.
        (
            "import Atomic from std.concurrency\na := Shar|(1)\nb := Atomic(1)\n",
            "Shared",
            conc,
            "import Atomic, Shared from std.concurrency\na := Shared(1)\nb := Atomic(1)\n",
        ),
        (
            "import Atomic as At from std.concurrency\nimport util\na := Shar|(1)\n",
            "Shared",
            conc,
            "import Atomic as At, Shared from std.concurrency\nimport util\na := Shared(1)\n",
        ),
        // After the last import above.
        (
            "import util\n\nfn f():\n    print(Shar|(1))\n",
            "Shared",
            conc,
            "import util\nimport Shared from std.concurrency\n\nfn f():\n    print(Shared(1))\n",
        ),
        // A header comment stays first; the comment of the first function stays on it.
        (
            "#!/usr/bin/env chezzi\n# header\n\n# doc\nfn f():\n    print(Shar|(1))\n",
            "Shared",
            conc,
            "#!/usr/bin/env chezzi\n# header\n\nimport Shared from std.concurrency\n# doc\nfn f():\n    print(Shared(1))\n",
        ),
        // A project module, and one name in two modules.
        (
            "a := help|()\n",
            "helper",
            Some("util"),
            "import helper from util\na := helper()\n",
        ),
        (
            "a := help|()\n",
            "helper",
            Some("sub.other"),
            "import helper from sub.other\na := helper()\n",
        ),
        // A type, a bound.
        (
            "fn f(a: Conf|):\n    pass\n",
            "Config",
            Some("util"),
            "import Config from util\nfn f(a: Config):\n    pass\n",
        ),
        (
            "fn f[T: Show|](a: T):\n    pass\n",
            "Shown",
            Some("util"),
            "import Shown from util\nfn f[T: Shown](a: T):\n    pass\n",
        ),
        // The whole import statement.
        (
            "import sq|\n",
            "sqrt",
            Some("std.math"),
            "import sqrt from std.math\n",
        ),
        (
            "import h|\n",
            "helper",
            Some("util"),
            "import helper from util\n",
        ),
    ];
    let dir = member_grid_dir("auto_import");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(
        dir.join("sub/other.chz"),
        "fn helper() -> int:\n    return 2\n",
    )
    .unwrap();
    std::fs::write(dir.join("broken.chz"), "fn half(:\n").unwrap();
    let back = "import own from main\nfn back_to_main():\n    pass\n";
    std::fs::write(dir.join("back.chz"), back).unwrap();
    // It parses, but it does not load.
    std::fs::write(dir.join("lost.chz"), "import x from nowhere\n").unwrap();
    let main = dir.join("main.chz");
    std::fs::write(&main, "fn own():\n    pass\n").unwrap();
    let mut failed = Vec::new();
    for (src, label, module, want) in cases {
        match accept(&main, src, label, module) {
            Some(got) if got == want => {
                let errors: Vec<String> = diagnostics(&main, &got)
                    .into_iter()
                    .filter(|d| d.severity == Severity::Error)
                    .map(|d| d.message)
                    .collect();
                if !errors.is_empty() {
                    failed.push(format!("{src:?}: {errors:?}"));
                }
            }
            got => failed.push(format!("{src:?}: {got:?}")),
        }
    }
    // Not offered: too few letters, a name in scope, a value in a type, a type in a bound, a private
    // name, a name being declared, a string.
    for (src, label) in [
        ("a := Sh|\n", "Shared"),
        ("import Shared from std.concurrency\na := Shar|\n", "Shared"),
        ("fn helper():\n    pass\nhelp|\n", "helper"),
        ("a: help|\n", "helper"),
        ("fn f[T: Conf|](a: T):\n    pass\n", "Config"),
        ("a := _ToJ|\n", "_ToJson"),
        ("fn help|():\n    pass\n", "helper"),
        ("a := \"help|\"\n", "helper"),
        ("import |\n", "helper"),
        // A protocol is no value, a name is bound once, and a module that imports this file cannot be
        // imported here.
        ("a := Show|\n", "Shown"),
        (
            "fn Config():\n    pass\nfn f(a: Conf|):\n    pass\n",
            "Config",
        ),
        ("import help| as h\n", "helper"),
        ("a := back|\n", "back_to_main"),
    ] {
        for module in ["util", "back", "std.concurrency", "std.json"] {
            if let Some(got) = accept(&main, src, label, Some(module)) {
                failed.push(format!("{src:?} offers {label} from {module}: {got:?}"));
            }
        }
    }
    // A saved change of a project module is seen, also in one that only imports it.
    let offered = |name: &str, module: &str| {
        accept(&main, &format!("a := {name}|\n"), name, Some(module)).is_some()
    };
    let mut at = std::time::SystemTime::now();
    let mut save = |file: &str, text: &str| {
        at += std::time::Duration::from_secs(5);
        std::fs::write(dir.join(file), text).unwrap();
        let file = std::fs::File::options()
            .append(true)
            .open(dir.join(file))
            .unwrap();
        file.set_modified(at).unwrap();
    };
    save("user.chz", "import util\nfn uses_util():\n    pass\n");
    assert!(offered("uses_util", "user") && !offered("fresh_name", "util"));
    save("util.chz", "fn fresh_name(:\n");
    assert!(!offered("uses_util", "user"), "its import does not parse");
    save("util.chz", "fn fresh_name():\n    pass\n");
    assert!(offered("uses_util", "user") && offered("fresh_name", "util"));
    // A module that cannot be imported hides no other one, and a cause outside the project neither.
    std::fs::create_dir_all(dir.join("std")).unwrap();
    for file in [
        "my-tool.chz",
        "01_intro.chz",
        "match.chz",
        "std.chz",
        "std/math.chz",
    ] {
        save(file, "fn odd_one():\n    pass\n");
    }
    for i in 0..9 {
        save(
            &format!("lost{i}.chz"),
            "import x from nowhere\nfn odd_one():\n    pass\n",
        );
    }
    save("late.chz", "fn late_name():\n    pass\n");
    assert!(offered("late_name", "late") && offered("fresh_name", "util"));
    let odd = completions(&main, "a := odd_one\n", 0, 12);
    assert!(odd.is_empty(), "{odd:?}");
    let paths = completions(&main, "import \n", 0, 7);
    let paths = comp_labels(&paths);
    for bad in ["my-tool", "01_intro", "match", "std"] {
        assert!(!paths.contains(&bad), "{bad} is no import path");
    }
    assert_eq!(paths.iter().filter(|p| **p == "std.math").count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// An unfinished statement above the cursor, in each place it can stand, takes nothing away from the
/// code after it.
#[test]
fn completion_below_an_unfinished_line() {
    let broken = [
        "b := 1 +",
        "b := (",
        "b := [1,",
        "b := [1, 2",
        "b := {\"a\":",
        "b := f(1,",
        "b := p.",
        "b :=",
        "b: ",
        "b = = 2",
        "if a >",
        "if a",
        "if a >:\n        q := 1",
        "for x in",
        "for x in:\n        q := x",
        "while true:",
        "match a:",
        "match a:\n        1 pass",
        "fn g(",
        "fn g(a: int:\n        q := a",
        "import x from",
        ")",
        "a b c",
        "p.next(",
        "b := 1 +\n    e := 2 *",
    ];
    // `@` is the unfinished statement, `|` the cursor: the same function, one further down, the module.
    let body = "struct P:\n    x: int\n    fn next(self) -> P:\n        return self\n\n\
                fn f(a: int, p: P) -> int:\n    c := 2\n    @\n    dd := 3\n    KEEP\n    return c\n\n\
                fn two(pp: P):\n    ee := 4\n    CURSOR\n\nstruct Later:\n    y: int\n";
    let same = body.replace("CURSOR", "pass");
    let other = body.replace("KEEP", "print(c)");
    let module = format!("{}CURSOR\n", other.replace("CURSOR", "pass"));
    let top = "@\nstruct P:\n    x: int\nfn two(pp: P):\n    CURSOR\n";
    let method = "struct P:\n    x: int\n    fn m(self):\n        @\n    fn two(self, pp: P):\n        CURSOR\n";
    // place, statement under the cursor, a name it offers
    let cases = [
        ("same", same.as_str(), "KEEP", "print(d|", "dd"),
        ("same", &same, "KEEP", "p.|", "next"),
        ("same", &same, "KEEP", "z: Lat|", "Later"),
        ("other", &other, "CURSOR", "print(e|", "ee"),
        ("other", &other, "CURSOR", "pp.|", "next"),
        ("other", &other, "CURSOR", "for q in pp.next().|", "x"),
        ("other", &other, "CURSOR", "z: Lat|", "Later"),
        ("other", &other, "CURSOR", "Shar|", "Shared"),
        ("module", &module, "CURSOR", "tw|", "two"),
        ("top", top, "CURSOR", "pp.|", "x"),
        ("method", method, "CURSOR", "self.|", "two"),
        ("method", method, "CURSOR", "print(p|", "pp"),
    ];
    let mut failed = Vec::new();
    for line in broken {
        for (place, text, mark, stmt, want) in cases {
            let indent = |by: usize| line.replace("\n    ", &format!("\n{}", " ".repeat(by)));
            let line = match place {
                "top" => indent(0),
                "method" => indent(8),
                _ => indent(4),
            };
            let src = text.replace('@', &line).replace(mark, stmt);
            let at = src.find('|').expect("a cursor");
            let row = src[..at].matches('\n').count() as u32;
            let ch = (at - src[..at].rfind('\n').map_or(0, |n| n + 1)) as u32;
            let items = comp_all(&src.replacen('|', "", 1), row, ch);
            if !comp_labels(&items).contains(&want) {
                failed.push(format!(
                    "{line:?}, {place}, {stmt}: {:?}",
                    comp_labels(&items)
                ));
            }
        }
    }
    assert!(
        failed.is_empty(),
        "{} cells failed:\n{}",
        failed.len(),
        failed.join("\n")
    );
    // An unfinished declaration or an indent too deep takes nothing else away, and keeps its own name.
    let cases: [(&str, &[&str]); 16] = [
        (
            "struct Q:\n    ww: int\n    yy:\nfn f(q: Q):\n    q.|\n",
            &["ww", "yy"],
        ),
        (
            "enum Q:\n    Aa\n    Bb\n    Cc(int,\n    Dd\nfn f():\n    Q.|\n",
            &["Aa", "Bb", "Cc"],
        ),
        (
            "struct Q:\n    yy:\n    fn m(self, dd: int):\n        |\n",
            &["dd", "self"],
        ),
        ("fn f(aa: int):\n    if aa:\n    |\n", &["aa", "f"]),
        ("fn f(aa: int):\n    fn g():\n    |\n", &["aa", "g"]),
        ("import\nfn f(aa: int):\n    |\n", &["aa"]),
        ("@\nfn f(aa: int):\n    |\n", &["aa"]),
        (
            "struct P:\n    aa: int\n    bb:\n    cc: int\nfn f(p: P):\n    p.|\n",
            &["aa", "bb", "cc"],
        ),
        (
            "struct P:\n    aa: int\n    bb: \nfn f(p: P):\n    p.|\n",
            &["aa", "bb"],
        ),
        (
            "struct P:\n    aa: int\n    bb: List[\nfn f(p: P):\n    p.|\n",
            &["aa", "bb"],
        ),
        (
            "struct P:\n    aa: int\n    fn m(\n    fn n(self):\n        pass\nfn f(p: P):\n    p.|\n",
            &["aa", "n"],
        ),
        (
            "enum E:\n    A\n    B(\n    C\nfn f():\n    E.|\n",
            &["A", "B"],
        ),
        (
            "fn f():\n    loc := 1\n        yy := 2\n    zz := 3\n    |\n",
            &["loc", "yy", "zz"],
        ),
        (
            "fn f():\n    loc := 1\n        yy := 2\n    |\n",
            &["loc", "yy"],
        ),
        ("fn g(aa: int, bb:\n    pass\nfn f():\n    |\n", &["f", "g"]),
        (
            "fn f(aa: int:\n    bb := aa\n    for cc in\n        |\n",
            &["aa", "bb", "cc"],
        ),
    ];
    for (src, want) in cases {
        let at = src.find('|').unwrap();
        let row = src[..at].matches('\n').count() as u32;
        let ch = (at - src[..at].rfind('\n').unwrap() - 1) as u32;
        let items = comp_all(&src.replace('|', ""), row, ch);
        let labels = comp_labels(&items);
        assert!(
            want.iter().all(|w| labels.contains(w)),
            "{src:?}: {labels:?}"
        );
    }
    // The name an unfinished `:=` binds stays known; prose after it still offers nothing.
    let src = "fn f():\n    total := 1 +\n    c := 2\n    tot\n";
    assert!(comp_labels(&comp_all(src, 3, 7)).contains(&"total"));
    for (src, row, ch) in [
        ("b := 1 +\nc := 2\n# pri\n", 2, 5),
        ("b := 1 +\nc := 2\nd := \"pri\"\n", 2, 9),
        ("b := 1 +\nc := 2\nd := \"\"\"\npri\n", 3, 3),
    ] {
        assert!(comp_all(src, row, ch).is_empty(), "{src:?}");
    }
}

/// `front.chz` declares nothing: each name it holds is `lib.chz`'s, under the same name or another.
const REEXPORT_LIB: &str = "fn foo() -> int:\n    return 1\nstruct Box:\n    n: int\nK := 3\n";
const REEXPORT_FRONT: &str =
    "import foo, Box, K from lib\nimport foo as other from lib\nimport foo as _foo from lib\n";

fn reexport_dir(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("chezzi_{name}_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("lib.chz"), REEXPORT_LIB).unwrap();
    std::fs::write(dir.join("front.chz"), REEXPORT_FRONT).unwrap();
    dir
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
        ("import front\nprint(front.B|ox(1))\n", (2, 7)),
        ("import front\nprint(front.|K)\n", (4, 0)),
        ("import f|oo from front\n", (0, 3)),
        ("import foo from front\nprint(f|oo())\n", (0, 3)),
        ("import foo as g from front\nprint(|g())\n", (0, 3)),
        ("import other from front\nprint(o|ther())\n", (0, 3)),
        ("import Box from front\nprint(B|ox(1))\n", (2, 7)),
        ("import K from front\nprint(|K)\n", (4, 0)),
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

#[test]
fn completion_through_another_modules_import() {
    let dir = reexport_dir("reexport_complete");
    let main = dir.join("main.chz");
    let hits = completions(&main, "import front\nfront.\n", 1, 6);
    let mut labels = comp_labels(&hits);
    labels.sort_unstable();
    assert_eq!(labels, ["Box", "K", "foo", "other"]);
    // Auto-import names the module that declares the name, and no other one.
    let from = |name: &str, module: &str| {
        accept(&main, &format!("a := {name}|\n"), name, Some(module)).is_some()
    };
    assert!(from("foo", "lib") && from("Box", "lib"));
    assert!(!from("foo", "front") && !from("Box", "front") && !from("other", "front"));
    std::fs::remove_dir_all(&dir).unwrap();
}
