//! Completion: import paths, bare names, names by position and auto-import.

use super::*;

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
    .items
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
    assert!(names.contains(&"std.signal"), "got: {names:?}");
    // An internal module is not offered.
    assert!(!names.contains(&"std._signal"), "got: {names:?}");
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
    let items = completions(&main, "import \n", 0, 7).items;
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
    let items = comp_all("fn f(beta: int) {\n    be\n}\n", 1, 6);
    assert!(
        comp_labels(&items).contains(&"beta"),
        "got: {:?}",
        comp_labels(&items)
    );
}

#[test]
fn completion_member_context_still_works() {
    let items = comp_all("struct P {\n    x: int\n}\np := P(1)\np.\n", 4, 2);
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
    for gated in ["Socket", "File", "Shared", "ptr"] {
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

    let items = completions(&main, "import \n", 0, 7).items;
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
// Completion: names by position.
// ---------------------------------------------------------------------------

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
                type Alias = Later\nfn later_fn() {}\n";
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
        "    if @ {}",
        "    for q in xs: print(@",
        "    a := xs.map(fn(q: int) -> int: @)",
        "    a := xs.map(fn(q: int) -> int: @",
        "    a := [@",
        "    a := {\"k\": @",
        "    a := 1 + @",
        "    a += @",
        "    spawn @",
        "    match s {\n        Shape.Circle(r): print(@\n    }",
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
        "    fn g(a: @) -> int {\n        return 1\n    }",
        "    fn g() -> @",
        "    fn g(a: int, b: @",
        "    a := fn(q: @",
        "^fn g(a: @",
        "^fn g() -> @",
        "^type Z = @",
        "^struct Q {\n    f: @",
        "^struct Q {\n    f: @\n    g: int\n}",
        "^struct Q {\n    fn g(self, a: @",
        "^enum Q {\n    A(@",
        "^enum Q {\n    A(@)\n}",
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
            "    match s {\n        Shape.Circle(quux): print(qu|)\n        Shape.Square(n) {}\n    }",
            "quux",
            "",
        ),
        ("    match opt {\n        ?quux: qu|\n    }", "quux", ""),
        ("    ret|", "return", ""),
        ("    @pri|", "print", ""),
        ("    a := @pri|(1)", "print", ""),
        ("^@pri|\nstruct Q {\n    z: int\n}", "print", ""),
        ("    x| = 1", "xs", ""),
        ("    match s {\n        Sh|\n    }", "Shape", "xs"),
        ("    match s {\n        Sh| {}\n    }", "Shape", ""),
        ("    match s {\n        |\n    }", "Shape", "xs"),
        ("^fn g[T: Dr|](c: T) {}", "Draw", "Dot"),
        ("^fn g[T: Dr|", "Draw", "Dot"),
        ("^struct Q(Dr|) {\n    z: int\n}", "Draw", "Dot"),
        ("^struct Q(Dr|", "Draw", "Dot"),
        ("^struct Q(|) {\n    z: int\n}", "Error", "Iterator"),
        ("    a: |", "int", "return"),
        ("    a: |", "fn", "None"),
        ("^fn g[Tee](a: Te|", "Tee", ""),
        // Call labels.
        (
            "^fn g(alpha: int, beta: int) {\n    g(al|",
            "alpha=",
            "beta=",
        ),
        ("^fn g(alpha: int, beta: int) {\n    g(|)\n}", "beta=", ""),
        (
            "^fn g(alpha: int, beta: int) {\n    g(1, |)\n}",
            "beta=",
            "alpha=",
        ),
        (
            "^fn g(alpha: int, beta: int) {\n    g(beta=1, |)\n}",
            "alpha=",
            "beta=",
        ),
        (
            "^fn g(alpha: int, beta: int) {\n    g(beta=1, al|",
            "alpha=",
            "alpha",
        ),
        (
            "^fn g(alpha: int, beta: int) {\n    g(al|=1, beta=1)\n}",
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
    let items = name_grid(&dir, "", "^struct Q {\n    fn g(self) -> Se|");
    assert!(comp_labels(&items).contains(&"Self"), "{items:?}");
    // A closure parameter and a match binder show their types.
    for stmt in [
        "    a := xs.map(fn(quux): qu|)",
        "    match s {\n        Shape.Circle(quux): print(qu|)\n        Shape.Square(n) {}\n    }",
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
        "    for pr| in xs {}",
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
        .items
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
            "import util\n\nfn f() {\n    print(Shar|(1))\n}\n",
            "Shared",
            conc,
            "import util\nimport Shared from std.concurrency\n\nfn f() {\n    print(Shared(1))\n}\n",
        ),
        // A header comment stays first; the comment of the first function stays on it.
        (
            "#!/usr/bin/env chezzi\n# header\n\n# doc\nfn f() {\n    print(Shar|(1))\n}\n",
            "Shared",
            conc,
            "#!/usr/bin/env chezzi\n# header\n\nimport Shared from std.concurrency\n# doc\nfn f() {\n    print(Shared(1))\n}\n",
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
            "fn f(a: Conf|) {}\n",
            "Config",
            Some("util"),
            "import Config from util\nfn f(a: Config) {}\n",
        ),
        (
            "fn f[T: Show|](a: T) {}\n",
            "Shown",
            Some("util"),
            "import Shown from util\nfn f[T: Shown](a: T) {}\n",
        ),
        // The enum is declared in a part internal to std, and offered from the public module.
        (
            "fn f(a: Signa|) {}\n",
            "Signal",
            Some("std.signal"),
            "import Signal from std.signal\nfn f(a: Signal) {}\n",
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
        "fn helper() -> int {\n    return 2\n}\n",
    )
    .unwrap();
    std::fs::write(dir.join("broken.chz"), "fn half( {\n").unwrap();
    let back = "import own from main\nfn back_to_main() {}\n";
    std::fs::write(dir.join("back.chz"), back).unwrap();
    // It parses, but it does not load.
    std::fs::write(dir.join("lost.chz"), "import x from nowhere\n").unwrap();
    let main = dir.join("main.chz");
    std::fs::write(&main, "fn own() {}\n").unwrap();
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
        ("fn helper() {}\nhelp|\n", "helper"),
        ("a: help|\n", "helper"),
        ("fn f[T: Conf|](a: T) {}\n", "Config"),
        ("a := _ToJ|\n", "_ToJson"),
        ("fn help|() {}\n", "helper"),
        ("a := \"help|\"\n", "helper"),
        ("import |\n", "helper"),
        // A protocol is no value, a name is bound once, and a module that imports this file cannot be
        // imported here.
        ("a := Show|\n", "Shown"),
        ("fn Config() {}\nfn f(a: Conf|) {}\n", "Config"),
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
    save("user.chz", "import util\nfn uses_util() {}\n");
    assert!(offered("uses_util", "user") && !offered("fresh_name", "util"));
    save("util.chz", "fn fresh_name( {\n");
    assert!(!offered("uses_util", "user"), "its import does not parse");
    save("util.chz", "fn fresh_name() {}\n");
    assert!(offered("uses_util", "user") && offered("fresh_name", "util"));
    // A module that cannot be imported hides no other one, and a cause outside the project neither.
    for sub in ["std", "shapes"] {
        std::fs::create_dir_all(dir.join(sub)).unwrap();
    }
    for file in [
        "my-tool.chz",
        "01_intro.chz",
        "match.chz",
        "std.chz",
        "std/math.chz",
    ] {
        save(file, "fn odd_one() {}\n");
    }
    for i in 0..9 {
        save(
            &format!("lost{i}.chz"),
            "import x from nowhere\nfn odd_one() {}\n",
        );
    }
    save("late.chz", "fn late_name() {}\n");
    assert!(offered("late_name", "late") && offered("fresh_name", "util"));
    let odd = completions(&main, "a := odd_one\n", 0, 12).items;
    assert!(odd.is_empty(), "{odd:?}");
    save("shapes/mod.chz", "fn area() {}\n");
    save("mod.chz", "fn odd_one() {}\n");
    let paths = completions(&main, "import \n", 0, 7).items;
    let paths = comp_labels(&paths);
    assert!(paths.contains(&"shapes"), "a front file is its directory");
    for bad in [
        "my-tool",
        "01_intro",
        "match",
        "std",
        "mod",
        "shapes.mod",
        "",
    ] {
        assert!(!paths.contains(&bad), "{bad} is no import path");
    }
    assert_eq!(paths.iter().filter(|p| **p == "std.math").count(), 1);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

/// `import .` lists the modules in the directory of the file, each with its dot. The whole path is
/// replaced, and what a relative import binds is known to the member list and to auto-import.
#[test]
fn completion_relative_import() {
    let dir = crate::test_support::TmpDir::new();
    dir.write("chezzi.toml", "");
    dir.write("top.chz", "fn at_top() {}\n");
    dir.write("app/util.chz", "fn helper() {}\n");
    dir.write("app/shapes/mod.chz", "import area from .circle\n");
    dir.write("app/shapes/circle.chz", "fn area() {}\n");
    dir.write("app/user.chz", "import .shapes\nfn uses_shapes() {}\n");
    let main = dir.write("app/main.chz", "");
    let all = [".main", ".shapes", ".shapes.circle", ".user", ".util"];
    for (line, want, range) in [
        ("import .|", &all[..], (7, 8)),
        ("import .ut|", &[".util"], (7, 10)),
        ("import .shapes.|", &[".shapes.circle"], (7, 15)),
        ("import .|util as u", &all, (7, 12)),
        ("import helper from .|", &all, (19, 20)),
        ("import helper from .u|", &[".user", ".util"], (19, 21)),
        ("import ..|", &[], (0, 0)),
    ] {
        let at = line.find('|').unwrap();
        let src = format!("{}\n", line.replace('|', ""));
        let items = completions(&main, &src, 0, at as u32).items;
        assert_eq!(comp_labels(&items), want, "{line}");
        for item in &items {
            assert_eq!(item.insert_text.as_ref(), Some(&item.label), "{line}");
            assert_eq!(item.replace, Some(range), "{line}");
        }
    }
    let labels = |src: &str, line, ch| {
        let items = completions(&main, src, line, ch).items;
        items.into_iter().map(|c| c.label).collect::<Vec<_>>()
    };
    assert_eq!(labels("import he from .util\n", 0, 9), ["helper"]);
    assert_eq!(labels("import .shapes\nshapes.\n", 1, 7), ["area"]);
    // A module is read again when a file that it imports by a relative path changes.
    let offered = || labels("uses_sh\n", 0, 7).contains(&"uses_shapes".to_string());
    assert!(offered());
    let circle = dir.write("app/shapes/circle.chz", "fn area( {\n");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
    let file = std::fs::File::options().write(true).open(circle).unwrap();
    file.set_modified(later).unwrap();
    assert!(!offered(), "a file it reaches does not parse");
}

/// A module that a front file passes on is listed after the dot of the front file, never as a dotted
/// name, as a name to import from it, or twice.
#[test]
fn completion_front_file_modules() {
    let dir = crate::test_support::TmpDir::new();
    dir.write("chezzi.toml", "");
    dir.write("util.chz", "K := 1\n");
    let front = "import .circle\nimport .solid.cube\nimport util\nfn own() {}\n";
    dir.write("shapes/mod.chz", front);
    dir.write("shapes/circle.chz", "fn area() {}\n");
    dir.write("shapes/solid/cube.chz", "fn volume() {}\n");
    let main = dir.write("main.chz", "");
    let list = |src: &str, line, ch| {
        let items = completions(&main, src, line, ch).items;
        let items = items.into_iter().map(|c| (c.label, c.kind));
        items.collect::<Vec<_>>()
    };
    let own = ("own".to_string(), CompletionKind::Function);
    let circle = ("circle".to_string(), CompletionKind::Module);
    let area = ("area".to_string(), CompletionKind::Function);
    assert_eq!(
        list("import shapes\nshapes.\n", 1, 7),
        [circle, own.clone()]
    );
    assert_eq!(
        list("import shapes as s\ns.circle.\n", 1, 9),
        std::slice::from_ref(&area)
    );
    assert_eq!(list("import  from shapes\n", 0, 7), [own]);
    let names = list("import shapes\nsha\n", 1, 3);
    let modules: Vec<_> = names
        .iter()
        .filter(|c| c.1 == CompletionKind::Module)
        .collect();
    assert_eq!(modules, [&("shapes".to_string(), CompletionKind::Module)]);
    let found = list("are\n", 0, 3);
    assert_eq!(found.iter().filter(|c| **c == area).count(), 1, "{found:?}");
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
        "if a > {\n        q := 1\n    }",
        "for x in",
        "for x in {\n        q := x\n    }",
        "while true {",
        "match a {",
        "match a {\n        1 pass\n    }",
        "fn g(",
        "fn g(a: int {\n        q := a\n    }",
        "import x from",
        ")",
        "a b c",
        "p.next(",
        "b := 1 +\n    e := 2 *",
    ];
    // `@` is the unfinished statement, `|` the cursor: the same function, one further down, the module.
    let body = "struct P {\n    x: int\n    fn next(self) -> P {\n        return self\n    }\n}\n\n\
                fn f(a: int, p: P) -> int {\n    c := 2\n    @\n    dd := 3\n    KEEP\n    return c\n}\n\n\
                fn two(pp: P) {\n    ee := 4\n    CURSOR\n}\n\nstruct Later {\n    y: int\n}\n";
    let same = body.replace("CURSOR", "");
    let other = body.replace("KEEP", "print(c)");
    let module = format!("{}CURSOR\n", other.replace("CURSOR", ""));
    let top = "@\nstruct P {\n    x: int\n}\nfn two(pp: P) {\n    CURSOR\n}\n";
    let method = "struct P {\n    x: int\n    fn m(self) {\n        @\n    }\n    fn two(self, pp: P) {\n        CURSOR\n    }\n}\n";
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
            "struct Q {\n    ww: int\n    yy:\n}\nfn f(q: Q) {\n    q.|\n}\n",
            &["ww", "yy"],
        ),
        (
            "enum Q {\n    Aa\n    Bb\n    Cc(int,\n    Dd\n}\nfn f() {\n    Q.|\n}\n",
            &["Aa", "Bb", "Cc"],
        ),
        (
            "struct Q {\n    yy:\n    fn m(self, dd: int) {\n        |\n    }\n}\n",
            &["dd", "self"],
        ),
        ("fn f(aa: int) {\n    if aa {\n    |\n}\n", &["aa", "f"]),
        ("fn f(aa: int) {\n    fn g() {\n    |\n}\n", &["aa", "g"]),
        ("import\nfn f(aa: int) {\n    |\n}\n", &["aa"]),
        ("@\nfn f(aa: int) {\n    |\n}\n", &["aa"]),
        (
            "struct P {\n    aa: int\n    bb:\n    cc: int\n}\nfn f(p: P) {\n    p.|\n}\n",
            &["aa", "bb", "cc"],
        ),
        (
            "struct P {\n    aa: int\n    bb: \n}\nfn f(p: P) {\n    p.|\n}\n",
            &["aa", "bb"],
        ),
        (
            "struct P {\n    aa: int\n    bb: List[\n}\nfn f(p: P) {\n    p.|\n}\n",
            &["aa", "bb"],
        ),
        (
            "struct P {\n    aa: int\n    fn m(\n    fn n(self) {}\n}\nfn f(p: P) {\n    p.|\n}\n",
            &["aa", "n"],
        ),
        (
            "enum E {\n    A\n    B(\n    C\n}\nfn f() {\n    E.|\n}\n",
            &["A", "B"],
        ),
        (
            "fn f() {\n    loc := 1\n        yy := 2\n    zz := 3\n    |\n}\n",
            &["loc", "yy", "zz"],
        ),
        (
            "fn f() {\n    loc := 1\n        yy := 2\n    |\n}\n",
            &["loc", "yy"],
        ),
        ("fn g(aa: int, bb {}\nfn f() {\n    |\n}\n", &["f", "g"]),
        (
            "fn f(aa: int {\n    bb := aa\n    for cc in\n        |\n}\n",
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
    // A bracket that is missing or one too many: the indentation says where the block ends, and the
    // declarations on both sides of the cursor stay.
    let tail = "struct Later {\n    y: int\n}\n";
    let cases: [(&str, &[&str]); 12] = [
        // No `}` for a block above, around and at the end.
        (
            "fn f(aa: int) {\n    if aa > 1 {\n        q := 1\n    dd := 2\n    |\n}\n",
            &["aa", "dd", "Later"],
        ),
        (
            "fn f(aa: int) {\n    dd := 1\n    |\n",
            &["aa", "dd", "Later"],
        ),
        (
            "fn f(aa: int) {\n    match aa {\n        1: |\n}\n",
            &["aa", "Later"],
        ),
        (
            "struct Q {\n    ww: int\nfn f(q: Q) {\n    |\n}\n",
            &["q", "Q", "Later"],
        ),
        (
            "fn g() {\n    a := 1 # no } here\nfn f(aa: int) {\n    |\n}\n",
            &["aa", "g", "Later"],
        ),
        (
            "fn f(aa: int) {\n    for q in 0..2 {\n        |\n}\n",
            &["aa", "q", "Later"],
        ),
        // One `}` too many.
        (
            "fn g() {\n}\n}\nfn f(aa: int) {\n    |\n}\n",
            &["aa", "g", "Later"],
        ),
        (
            "fn f(aa: int) {\n    if aa > 1 {\n    }\n    }\n    |\n}\n",
            &["aa", "Later"],
        ),
        // A header that lost its `{`.
        (
            "fn f(aa: int) {\n    if aa > 1\n        q := 1\n    }\n    |\n}\n",
            &["aa", "Later"],
        ),
        (
            "fn g(bb: int)\n    q := 1\n}\nfn f(aa: int) {\n    |\n}\n",
            &["aa", "g", "Later"],
        ),
        // An `else` chain.
        (
            "fn f(aa: int) {\n    if aa > 1 {\n        q := 1\n    } elif aa > {\n        q := 2\n    } else {\n        zz := 3\n        |\n    }\n}\n",
            &["aa", "zz", "Later"],
        ),
        (
            "fn f(aa: int) {\n    if aa > 1 {\n        q := 1\n    } else {\n        zz := 3\n    dd := 1\n    |\n}\n",
            &["aa", "dd", "Later"],
        ),
    ];
    for (src, want) in cases {
        let at = src.find('|').unwrap();
        let row = src[..at].matches('\n').count() as u32;
        let ch = (at - src[..at].rfind('\n').unwrap() - 1) as u32;
        let items = comp_all(&format!("{}{tail}", src.replace('|', "")), row, ch);
        let labels = comp_labels(&items);
        assert!(
            want.iter().all(|w| labels.contains(w)),
            "{src:?}: {labels:?}"
        );
    }
    // The name an unfinished `:=` binds stays known; prose after it still offers nothing.
    let src = "fn f() {\n    total := 1 +\n    c := 2\n    tot\n}\n";
    assert!(comp_labels(&comp_all(src, 3, 7)).contains(&"total"));
    for (src, row, ch) in [
        ("b := 1 +\nc := 2\n# pri\n", 2, 5),
        ("b := 1 +\nc := 2\nd := \"pri\"\n", 2, 9),
        ("b := 1 +\nc := 2\nd := \"\"\"\npri\n", 3, 3),
    ] {
        assert!(comp_all(src, row, ch).is_empty(), "{src:?}");
    }
}

#[test]
fn completion_through_another_modules_import() {
    let dir = reexport_dir("reexport_complete");
    let main = dir.join("main.chz");
    let hits = completions(&main, "import front\nfront.\n", 1, 6).items;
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
