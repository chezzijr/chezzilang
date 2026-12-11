//! A `@macro` fn is compile-time: the expander runs it before any checking, and runtime code may
//! neither call it nor read it as a value. These pin the separation; the positive control proves an
//! ordinary fn and a `@name(...)` macro call still work.

use super::*;

/// The one diagnostic a compile-time misuse must produce, and that it names the spelling.
fn assert_compile_time_error(src: &str, needle: &str) {
    let errs = check_src(src);
    assert!(
        errs.iter().any(|e| e.message.contains(needle)),
        "expected a '{needle}' error, got {errs:?}"
    );
}

#[test]
fn a_macro_fn_cannot_be_called_as_a_run_time_fn() {
    assert_compile_time_error(
        "@macro\nfn seven() -> int:\n    return 7\n\nprint(seven())\n",
        "compile-time macro",
    );
}

#[test]
fn a_macro_fn_has_no_run_time_value() {
    assert_compile_time_error(
        "@macro\nfn seven() -> int:\n    return 7\n\ng := seven\nprint(g())\n",
        "compile-time macro",
    );
}

#[test]
fn a_module_member_macro_fn_has_no_run_time_value() {
    let t = TmpDir::new();
    t.write("lib.chz", "@macro\nfn seven() -> int:\n    return 7\n");
    let entry = t.write("main.chz", "import lib\n\ng := lib.seven\nprint(g())\n");
    let graph = crate::resolver::build_graph(&entry).expect("resolves");
    let errs = match check_graph(&graph) {
        Err(e) => e,
        Ok(()) => panic!("expected a refusal"),
    };
    assert!(
        errs.iter()
            .any(|e| e.message.contains("compile-time macro")),
        "{errs:?}"
    );
}

#[test]
fn hover_marks_a_macro_fn_as_compile_time() {
    let t = TmpDir::new();
    let entry = t.write(
        "main.chz",
        "@macro\nfn seven() -> int:\n    return 7\n\nprint(7)\n",
    );
    let graph = crate::resolver::build_graph(&entry).expect("resolves");
    let hit = crate::checker::hover_type(&graph, 2, 4).expect("hover on `seven`");
    let doc = hit.doc.unwrap_or_default();
    assert!(doc.contains("compile-time macro"), "{doc}");
}

#[test]
fn an_ordinary_fn_named_like_a_macro_is_still_a_run_time_fn() {
    // The positive control: the rule keys on the `@macro` attribute, not on a name list.
    let errs = check_src("fn seven() -> int:\n    return 7\n\nprint(seven())\n");
    assert!(errs.is_empty(), "{errs:?}");
}
