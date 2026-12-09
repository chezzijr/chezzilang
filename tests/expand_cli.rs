//! `chezzi expand <file>`: the expansion report (plan item 8).
//!
//! One line per expansion, in source order: `<line>:<col> @<macro> -> <expanded source>`. The
//! source is the macro's own `to_source()` render, so what a reader sees is exactly the AST that
//! was spliced in.

use std::path::Path;

fn expand(src: &str) -> (String, String, bool) {
    // One directory per call: `cargo test` runs this file's tests on parallel threads, and a shared
    // scratch path let one test overwrite another's entry mid-run.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chezzi_expand_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    let path = dir.join("main.chz");
    std::fs::write(&path, src).expect("write entry");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("expand")
        .arg(&path)
        .output()
        .expect("run chezzi expand");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

#[test]
fn an_expression_macro_reports_its_rendered_expansion() {
    let (out, err, ok) = expand(
        "import std.meta\n\
         @macro\n\
         fn twice(e: std.meta.Expr) -> std.meta.Expr:\n    \
             return @quote: $(e) + $(e)\n\
         print(@twice(21))\n",
    );
    assert!(ok, "stderr: {err}");
    assert_eq!(out.trim(), "5:7 @twice -> 21 + 21", "report: {out}");
}

#[test]
fn a_generated_member_reports_its_body() {
    let (out, err, ok) = expand(
        "import std.meta\n\
         import Item from std.meta\n\
         protocol P:\n    \
             @generated_by(m)\n    \
             fn shape() -> int\n\
         struct S(P):\n    x: int\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr:\n    \
             match item:\n        \
                 Item.Struct(_):\n            return @quote: 7\n        \
                 Item.Enum(_):\n            return std.meta.compile_error(\"struct only\", sig.span)\n",
    );
    assert!(ok, "stderr: {err}");
    assert_eq!(
        out.trim(),
        "5:8 @generated_by(m) shape -> 7",
        "report: {out}"
    );
}

#[test]
fn a_file_without_macros_reports_nothing() {
    let (out, err, ok) = expand("print(1)\n");
    assert!(ok, "stderr: {err}");
    assert_eq!(out, "", "no expansion, no report");
}
