//! `chezzi expand <file>`: the expansion report (plan item 8).
//!
//! One line per expansion, in source order: `<line>:<col> @<macro> -> <expanded source>`. The
//! source is the macro's own `to_source()` render, so what a reader sees is exactly the AST that
//! was spliced in.

use std::path::Path;

fn expand(src: &str) -> (String, String, bool) {
    expand_files(&[("main.chz", src)])
}

/// Expand `main.chz` in a scratch dir holding every `(name, source)` file (an entry plus the
/// dependency modules it imports).
fn expand_files(files: &[(&str, &str)]) -> (String, String, bool) {
    expand_one(files, "main.chz")
}

/// Expand `name` in a scratch dir holding every `(name, source)` file.
fn expand_one(files: &[(&str, &str)], name: &str) -> (String, String, bool) {
    run_one("expand", files, name)
}

/// `chezzi <command> <name>` in a scratch dir holding every `(name, source)` file.
fn run_one(command: &str, files: &[(&str, &str)], name: &str) -> (String, String, bool) {
    // One directory per call: `cargo test` runs this file's tests on parallel threads, and a shared
    // scratch path let one test overwrite another's entry mid-run.
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("chezzi_expand_{}_{n}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    for (file, src) in files {
        std::fs::write(dir.join(file), src).expect("write scratch file");
    }
    let path = dir.join(name);
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg(command)
        .arg(&path)
        .output()
        .expect("run chezzi");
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
         fn twice(e: std.meta.Expr) -> std.meta.Expr {\n    \
             return @quote: $(e) + $(e)\n}\n\
         print(@twice(21))\n",
    );
    assert!(ok, "stderr: {err}");
    assert_eq!(out.trim(), "6:7 @twice -> 21 + 21", "report: {out}");
}

#[test]
fn a_generated_member_reports_its_body() {
    let (out, err, ok) = expand(
        "import std.meta\n\
         import Item from std.meta\n\
         protocol P {\n    \
             @generated_by(m)\n    \
             fn shape() -> int\n}\n\
         struct S(P) {\n    x: int\n}\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> std.meta.Expr {\n    \
             match item {\n        \
                 Item.Struct(_) {\n            return @quote: 7\n        }\n        \
                 Item.Enum(_) {\n            return std.meta.compile_error(\"struct only\", sig.span)\n        }\n    }\n}\n",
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
         protocol P {\n    \
             @generated_by(m)\n    \
             fn dump(self) -> str\n}\n\
         struct S(P) {\n    x: int\n}\n\
         @macro\n\
         fn m(sig: std.meta.Member, item: Item) -> List[std.meta.Member] {\n    \
             return @quote {\n        \
                 fn dump(self) -> str {\n            \
                     return \"a\"\n        }\n        \
                 fn dump_json(self) -> str {\n            \
                     return \"b\"\n        }\n    }\n}\n",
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
fn quoted_code_prints_as_written_and_the_same_twice() {
    let src = "import std.meta\n\
               @macro\n\
               fn m(e: std.meta.Expr) -> std.meta.Expr {\n    \
                   t := std.meta.gensym(\"t\")\n    \
                   return @quote: fn() -> int {\n        \
                       for i in 0..2 {\n            \
                           print(i, \"\\n\", $(t))\n        }\n        \
                       return 0\n    }\n}\n\
               print(@m(1))\n";
    let (first, err, ok) = expand(src);
    assert!(ok, "stderr: {err}");
    assert_eq!(first, expand(src).0);
    assert_eq!(
        first,
        "12:7 @m -> fn() -> int {\n        for i in 0..2 {\n            print(i, \"\\n\", t$1)\n        }\n        return 0\n    }\n"
    );
}

#[test]
fn reports_arrive_in_source_order_across_macro_spellings() {
    // Expansion runs in phases (one batch per macro spelling, generated members first), but the
    // contract is source order: lines 10, 11, 12 must be reported 10, 11, 12.
    let (out, err, ok) = expand(
        "import std.meta\n\
         @macro\n\
         fn aa(e: std.meta.Expr) -> std.meta.Expr {\n    return @quote: $(e) + 1\n}\n\
         @macro\n\
         fn bb(e: std.meta.Expr) -> std.meta.Expr {\n    return @quote: $(e) * 2\n}\n\
         print(@aa(1))\n\
         print(@bb(2))\n\
         print(@aa(3))\n",
    );
    assert!(ok, "stderr: {err}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines.len(), 3, "{out}");
    assert!(lines[0].starts_with("10:7 @aa"), "{out}");
    assert!(lines[1].starts_with("11:7 @bb"), "{out}");
    assert!(lines[2].starts_with("12:7 @aa"), "{out}");
}

#[test]
fn a_dep_marking_reports_at_the_entry_type_span() {
    // T4/D42: the marking lives in `codec.chz` (its signature is at 8:8 THERE), but the report is
    // about the entry file, so the line carries the ENTRY TYPE's name span (`User` at 2:8) —
    // never a span belonging to the dependency file. Running it twice is byte-identical.
    let lib = "# padding\n# padding\n# padding\n\
               import std.meta\n\
               import Item from std.meta\n\
               protocol Schema {\n    \
                   @generated_by(derive_schema)\n    \
                   fn dump(self) -> str\n}\n\
               @macro\n\
               fn derive_schema(sig: std.meta.Member, item: Item) -> std.meta.Expr {\n    \
                   match item {\n        \
                       Item.Struct(_) {\n            \
                           return @quote: \"from lib\"\n        }\n        \
                       Item.Enum(_) {\n            \
                           return std.meta.compile_error(\"structs only\", sig.span)\n        }\n    }\n}\n";
    let main = "import Schema from codec\nstruct User(Schema) {\n    id: int\n}\n";
    let files = [("main.chz", main), ("codec.chz", lib)];
    let (out, err, ok) = expand_files(&files);
    assert!(ok, "stderr: {err}");
    assert_eq!(
        out.trim(),
        "2:8 @generated_by(derive_schema) dump -> \"from lib\"",
        "report: {out}"
    );
    let (again, err, ok) = expand_files(&files);
    assert!(ok, "stderr: {err}");
    assert_eq!(out, again, "two expansions are byte-identical");
}

#[test]
fn mixed_local_and_imported_markings_report_in_source_order() {
    // T4: expanding the T2 fixture (`tests/chz/macro/xmod_codec_test.chz` + its lib) reports the
    // local marking at its signature span (14:8, today's shape) and each imported marking at its
    // entry type's name span (33:8 dotted, 37:8 aliased), in source order.
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/chz/macro");
    let main = std::fs::read_to_string(dir.join("xmod_codec_test.chz")).expect("read fixture");
    let lib = std::fs::read_to_string(dir.join("xmod_codec_lib.chz")).expect("read lib fixture");
    let (out, err, ok) = expand_files(&[("main.chz", &main), ("xmod_codec_lib.chz", &lib)]);
    assert!(ok, "stderr: {err}");
    assert_eq!(
        out.trim(),
        "14:8 @generated_by(derive_local) dump -> \"from local\"\n\
         33:8 @generated_by(derive_schema) dump -> \"from lib\"\n\
         37:8 @generated_by(derive_schema) dump -> \"from lib\"",
        "report: {out}"
    );
}

#[test]
fn a_report_holds_the_named_files_expansions_only() {
    let mac = "import std.meta\n\
               import Item from std.meta\n\
               protocol Tagged {\n    @generated_by(derive)\n    fn tag(self) -> str\n}\n\
               @macro\n\
               fn derive(sig: std.meta.Member, item: Item) -> std.meta.Expr {\n    \
                   return @quote: \"t\"\n}\n\
               @macro\n\
               fn twice(e: std.meta.Expr) -> std.meta.Expr {\n    return @quote: $(e) + $(e)\n}\n\
               @macro\n\
               fn key(e: std.meta.Expr) -> std.meta.Attr {\n    \
                   return std.meta.Attr(\"key\", [e.to_source()])\n}\n";
    let models = "import Tagged, twice, key from mac\n\
                  struct User(Tagged) {\n    @key(\"u\")\n    id: int\n}\n\
                  fn four() -> int {\n    return @twice(2)\n}\n";
    let main = "import Tagged, twice, key from mac\n\
                import User, four from models\n\
                struct Team(Tagged) {\n    @key(\"t\")\n    lead: User\n}\n\
                print(@twice(3), four())\n";
    let files = [("mac.chz", mac), ("models.chz", models), ("main.chz", main)];
    for (file, want) in [
        (
            "main.chz",
            ["3:8 @generated_by(derive) tag", "4:5 @key", "7:7 @twice"],
        ),
        (
            "models.chz",
            ["2:8 @generated_by(derive) tag", "3:5 @key", "7:12 @twice"],
        ),
    ] {
        let (out, err, ok) = expand_one(&files, file);
        assert!(ok, "{file}: {err}");
        let lines: Vec<&str> = out.lines().collect();
        assert_eq!(lines.len(), want.len(), "{file}: {out}");
        for (line, start) in lines.iter().zip(want) {
            assert!(line.starts_with(start), "{file}: {out}");
        }
    }
}

#[test]
fn a_refusal_in_an_imported_type_names_its_own_file_and_line() {
    let models = "import Schema, Decoder, Encoder from std.codec\n\
                  struct User(Schema) {\n    id: int\n    t: (int, int)\n}\n";
    let main = "import User from models\nprint(1)\n";
    let (_, err, ok) = expand_files(&[("models.chz", models), ("main.chz", main)]);
    assert!(!ok);
    assert!(err.contains("models.chz:4:5"), "{err}");
}

/// One line per macro, at its `@name`; the outer one shows the text that the inner one made.
#[test]
fn a_rewritten_fn_reports_one_line_per_macro() {
    let (out, err, ok) = expand(
        "import std.meta\n\
         @macro\n\
         fn timed(f: std.meta.Member) -> std.meta.Member {\n    \
             return f.with_body(@quote {\n        \
                 defer print(\"end\")\n        \
                 $(f.code)\n    })\n}\n\
         @macro\n\
         fn called(f: std.meta.Member) -> std.meta.Member {\n    \
             return f.with_body(@quote: $(f.run))\n}\n\
         @called\n\
         @timed\n\
         fn load(path: str) -> str {\n    \
             return path\n}\n\
         print(load(\"a\"))\n",
    );
    assert!(ok, "stderr: {err}");
    assert_eq!(
        out,
        "13:1 @called load -> fn load(path: str) -> str {(fn(path: str) -> str {\n    \
             defer print(\"end\"); {return path}\n})(path)}\n\
         14:1 @timed load -> fn load(path: str) -> str {defer print(\"end\"); {return path}}\n"
    );
}

/// A binding that a macro adds is not set above its `fn`: the fault names the `@name` line and the name
/// that the macro's author wrote.
#[test]
fn an_early_call_faults_at_the_macro_line() {
    let src = "import std.meta\n\
         @macro\n\
         fn counted(f: std.meta.Member) -> List[std.meta.Decl] {\n    \
             calls := std.meta.gensym(\"calls\")\n    \
             return [\n        \
                 std.meta.Decl.Let(calls, std.meta.TypeExpr(\"List[int]\", f.span), @quote: []),\n        \
                 std.meta.Decl.Fn(f.with_body(@quote {\n            \
                     $calls.push(1)\n            \
                     $(f.code)\n        })),\n    ]\n}\n\
         print(size(1))\n\
         @counted\n\
         fn size(n: int) -> int {\n    return n\n}\n";
    let (_, err, ok) = run_one("run", &[("main.chz", src)], "main.chz");
    assert!(!ok);
    let line = src.lines().position(|l| l == "@counted").unwrap() + 1;
    let want =
        format!("main.chz:{line}:1): 'calls' is read before its initialization at line {line}");
    assert!(err.contains(&want), "{err}");
    assert!(!err.contains('$') && !err.contains("0:0"), "{err}");
}

#[test]
fn a_file_without_macros_reports_nothing() {
    let (out, err, ok) = expand("print(1)\n");
    assert!(ok, "stderr: {err}");
    assert_eq!(out, "", "no expansion, no report");
}

/// A field default that a derive copies keeps its own position: a fault in it names the user's file
/// and line, not the derive's module.
#[test]
fn a_fault_in_a_copied_default_names_the_users_file() {
    let dir = std::env::temp_dir().join(format!("chezzi_default_fault_{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create scratch dir");
    let path = dir.join("main.chz");
    std::fs::write(
        &path,
        "import std.json\n\
         import Schema, Decoder, Encoder from std.codec\n\
         zero := 0\n\
         struct V(Schema) {\n    a: int = 1 / zero\n}\n\
         print(json.decode[V](\"{{}}\"))\n",
    )
    .expect("write scratch file");
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .arg("run")
        .arg(&path)
        .output()
        .expect("run chezzi");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("main.chz:5:14): division by zero"),
        "the fault names the default: {err}"
    );
}
