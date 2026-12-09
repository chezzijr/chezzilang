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
fn a_member_list_reports_one_line_per_spliced_member() {
    let (out, err, ok) = expand(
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
                 fn dump_json(self) -> str:\n            \
                     return \"b\"\n",
    );
    assert!(ok, "stderr: {err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 2, "one line per spliced member: {out}");
    assert!(
        lines[0].contains("@generated_by(m) dump -> fn dump(self) -> str"),
        "{out}"
    );
    assert!(
        lines[1].contains("@generated_by(m) dump_json -> fn dump_json(self) -> str"),
        "{out}"
    );
}

#[test]
fn expanding_the_same_file_twice_is_byte_identical() {
    // Two PROCESSES: a process-wide counter (the gensym/freshen counters are per run by design)
    // would show here, and a hash-ordered walk would too.
    let src = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/expand_gensym.chz"),
    )
    .expect("read expand_gensym.chz");
    let (first, err1, ok1) = expand(&src);
    let (second, err2, ok2) = expand(&src);
    assert!(ok1 && ok2, "stderr: {err1}{err2}");
    assert!(!first.is_empty(), "the fixture must expand to something");
    // The report renders the macro's returned source; splice freshening (\`v$1$0\`, \`v$1$1\`) happens
    // after the wire decode, so the report shows the pre-splice spelling.
    assert!(first.contains("v$1"), "fixture: {first}");
    assert_eq!(first, second, "expansion output must be stable across runs");
}

#[test]
fn reports_arrive_in_source_order_across_macro_spellings() {
    // Expansion runs in phases (one batch per macro spelling, generated members first), but the
    // contract is source order: lines 6, 7, 8 must be reported 6, 7, 8.
    let (out, err, ok) = expand(
        "import std.meta\n\
         @macro\n\
         fn aa(e: std.meta.Expr) -> std.meta.Expr:\n    return @quote: $(e) + 1\n\
         @macro\n\
         fn bb(e: std.meta.Expr) -> std.meta.Expr:\n    return @quote: $(e) * 2\n\
         print(@aa(1))\n\
         print(@bb(2))\n\
         print(@aa(3))\n",
    );
    assert!(ok, "stderr: {err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert!(lines[0].starts_with("8:7 @aa"), "{out}");
    assert!(lines[1].starts_with("9:7 @bb"), "{out}");
    assert!(lines[2].starts_with("10:7 @aa"), "{out}");
}

#[test]
fn a_file_without_macros_reports_nothing() {
    let (out, err, ok) = expand("print(1)\n");
    assert!(ok, "stderr: {err}");
    assert_eq!(out, "", "no expansion, no report");
}
