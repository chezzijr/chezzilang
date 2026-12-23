//! One owner per fact (`docs/contributing/owners.md`, CLAUDE.md "Derive, don't mirror"). Each rule names a
//! spelling that decides a fact and the one file allowed to hold it. The scan reads production code
//! only: comments, string literals and `#[cfg(test)] mod NAME { .. }` blocks are removed first, and
//! test files (a `tests/` directory, `*tests.rs`, `test_support.rs`) are skipped. A second copy of a
//! fact fails here, at build time, instead of in review.

use std::fs;
use std::path::{Path, PathBuf};

/// (spelling, the one `src/`-relative file that may hold it, the fact and its owner)
const RULES: &[(&str, &str, &str)] = &[
    (
        "== \"_\"",
        "ast/mod.rs",
        "is this name the blank `_`: call `ast::is_blank_name`",
    ),
    (
        "!= \"_\"",
        "ast/mod.rs",
        "is this name the blank `_`: call `ast::is_blank_name`",
    ),
    (
        "\"_\" ==",
        "ast/mod.rs",
        "is this name the blank `_`: call `ast::is_blank_name`",
    ),
    (
        "== \"self\"",
        "ast/mod.rs",
        "is this the receiver `self`: call `ast::is_self_name` / `Param::is_self` / `FnDecl::takes_self`",
    ),
    (
        "!= \"self\"",
        "ast/mod.rs",
        "is this the receiver `self`: call `ast::is_self_name` / `Param::is_self` / `FnDecl::takes_self`",
    ),
    (
        "\"self\".to_string()",
        "ast/mod.rs",
        "the receiver's name: use `ast::SELF`",
    ),
    (
        "ExprKind::Ident(_) | ExprKind::Field { .. })",
        "ast/mod.rs",
        "may `head[X]` take type arguments: call `ExprKind::is_named_head`",
    ),
    (
        "struct TmpDir",
        "test_support.rs",
        "the unit-test fixture directory: use `test_support::TmpDir`",
    ),
];

/// (message text, the one `src/`-relative file that may hold it, the fact and its owner). Unlike
/// [`RULES`], these match inside string literals.
const MESSAGE_RULES: &[(&str, &str, &str)] = &[(
    "not allowed inside a",
    "checker/boundary.rs",
    "what may cross a spawn, defer, recover or generator block: read `boundary::RULES`",
)];

fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in fs::read_dir(&d).unwrap_or_else(|e| panic!("read {}: {e}", d.display())) {
            let path = entry.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|x| x == "rs") {
                out.push(path);
            }
        }
    }
    out.sort();
    out
}

fn is_test_file(rel: &Path) -> bool {
    let name = rel.file_name().unwrap().to_string_lossy();
    rel.components().any(|c| c.as_os_str() == "tests")
        || name.ends_with("tests.rs")
        || name == "test_support.rs"
}

/// `text` without `//` comments, string-literal contents and inline `#[cfg(test)] mod NAME { .. }`
/// blocks. String delimiters stay (`""`), so a spelling with quotes still matches only code. With
/// `keep_strings`, string contents stay.
fn production_code(text: &str, keep_strings: bool) -> String {
    let mut out = String::new();
    let mut lines = text.lines().peekable();
    let mut skipping = false;
    while let Some(line) = lines.next() {
        if skipping {
            if line.starts_with('}') {
                skipping = false;
            }
            continue;
        }
        if line == "#[cfg(test)]"
            && lines
                .peek()
                .is_some_and(|n| n.starts_with("mod ") && n.trim_end().ends_with('{'))
        {
            lines.next();
            skipping = true;
            continue;
        }
        out.push_str(&strip_line(line, keep_strings));
        out.push('\n');
    }
    out
}

/// One line without its `//` comment; a string literal keeps its quotes and loses its contents,
/// except a short identifier-like literal (`"_"`, `"self"`, `"Add"`): the fact spellings this test
/// looks for are names, never prose.
fn strip_line(line: &str, keep_strings: bool) -> String {
    let mut out = String::new();
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '/' && chars.get(i + 1) == Some(&'/') {
            break;
        }
        if c == '\'' && chars.get(i + 2) == Some(&'\'') {
            out.extend(&chars[i..i + 3]);
            i += 3;
            continue;
        }
        if c == '"' {
            let start = i;
            i += 1;
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' {
                    i += 1;
                }
                i += 1;
            }
            let body: String = chars[start + 1..i.min(chars.len())].iter().collect();
            out.push('"');
            let is_name = keep_strings
                || body.chars().count() <= 16
                    && !body.is_empty()
                    && body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            if is_name {
                out.push_str(&body);
            }
            out.push('"');
            i += 1;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

#[test]
fn each_fact_is_spelled_only_by_its_owner() {
    let src = Path::new("src");
    let mut copies = Vec::new();
    for path in rust_files(src) {
        let rel = path.strip_prefix(src).unwrap();
        if is_test_file(rel) {
            continue;
        }
        let text = fs::read_to_string(&path).unwrap();
        let code = production_code(&text, false);
        let with_strings = production_code(&text, true);
        let rules = RULES
            .iter()
            .map(|r| (r, &code))
            .chain(MESSAGE_RULES.iter().map(|r| (r, &with_strings)));
        for ((spelling, owner, fact), code) in rules {
            if rel == Path::new(owner) {
                continue;
            }
            for (n, line) in code.lines().enumerate() {
                if line.contains(spelling) {
                    copies.push(format!(
                        "src/{}:{}: `{spelling}` ({fact}; owner {owner})",
                        rel.display(),
                        n + 1
                    ));
                }
            }
        }
    }
    assert!(
        copies.is_empty(),
        "a second copy of a fact with an owner:\n{}",
        copies.join("\n")
    );
}

/// The scan itself: a spelling inside a comment or a longer string never counts; one in code does.
#[test]
fn the_scan_reads_code_only() {
    let code = production_code(
        "let a = x == \"_\"; // y == \"_\"\nlet b = \"a == \\\"_\\\" here\";\n",
        false,
    );
    assert_eq!(code.matches("== \"_\"").count(), 1, "{code}");
    let gated = production_code(
        "#[cfg(test)]\nmod tests {\n    fn f() { x == \"_\" }\n}\nfn g() {}\n",
        false,
    );
    assert!(!gated.contains("== \"_\""), "{gated}");
    assert!(gated.contains("fn g()"), "{gated}");
    let named = production_code(
        "if p.name == \"self\" {}\nlet m = \"say p == \\\"self\\\" here\";\n",
        false,
    );
    assert_eq!(named.matches("== \"self\"").count(), 1, "{named}");
    let message = production_code(
        "// is not allowed inside a\nlet m = \"is not allowed inside a x\";\n",
        true,
    );
    assert_eq!(
        message.matches("not allowed inside a").count(),
        1,
        "{message}"
    );
}

/// Every line of `code` that spells a protocol method name (a `PROTOCOL_METHODS` row) as a literal
/// in a place that decides a method: a comparison (`== "add"`), a `matches!(x, .. "add" ..)`, an
/// arm of a `match` (`"add" =>`, `("add", 1) =>`), a `"Add", "add"` protocol and method pair, or a
/// `name: "add"` field. The std decl owns the name: such a site reads `Hook::method` or
/// `Unhooked::method`.
fn protocol_method_literals(code: &str) -> Vec<(usize, String)> {
    let rows = chezzi::native::std_embed::PROTOCOL_METHODS;
    let mut hits = Vec::new();
    let mut in_match: Option<usize> = None;
    for (n, line) in code.lines().enumerate() {
        let indent = line.len() - line.trim_start().len();
        if in_match.is_some_and(|at| !line.trim().is_empty() && indent <= at) {
            in_match = None;
        }
        let arm = in_match.is_some();
        let trimmed = line.trim();
        if (trimmed.starts_with("match ") || trimmed.contains(" match ")) && trimmed.ends_with('{')
        {
            in_match = Some(indent);
        }
        let in_matches = line.find("matches!(");
        for (protocol, method) in rows {
            let lit = format!("\"{method}\"");
            let decides = line.contains(&format!("== {lit}"))
                || line.contains(&format!("!= {lit}"))
                || line.contains(&format!("{lit} =="))
                || line.contains(&format!("\"{protocol}\", {lit}"))
                || line.contains(&format!("name: {lit}"))
                || in_matches.is_some_and(|at| line[at..].contains(&lit))
                || arm
                    && (trimmed.starts_with(&format!("{lit} "))
                        || trimmed.starts_with(&format!("({lit},")));
            if decides && !hits.contains(&(n + 1, method.to_string())) {
                hits.push((n + 1, method.to_string()));
            }
        }
    }
    hits
}

/// The sites that spell a protocol method's name for a method of another owner:
/// `(src-relative file, the code on the line, why it is not a protocol method)`.
const NOT_PROTOCOL_METHODS: &[(&str, &str, &str)] = &[
    (
        "checker/method_call.rs",
        "matches!(method, \"add\" | \"sub\")",
        "the `Atomic` `add`/`sub` methods; the native `Atomic` decl owns their names",
    ),
    (
        "checker/builtin_methods.rs",
        "\"str\" => \"\"",
        "the builtin type name `str` in `builtin_type_doc` (the scan blanks the long doc text)",
    ),
    (
        "checker/builtin_methods.rs",
        "\"int\" => \"\"",
        "the builtin type name `int` in `builtin_type_doc`",
    ),
    (
        "checker/builtin_methods.rs",
        "\"float\" => \"\"",
        "the builtin type name `float` in `builtin_type_doc`",
    ),
    (
        "checker/hoist.rs",
        "name == \"int\" || name == \"float\"",
        "the scalar type names a native type's underlying type may be",
    ),
    (
        "checker/method_call.rs",
        "if method == \"read\" {",
        "`Shared.read`; the native `Shared` decl owns its name",
    ),
];

#[test]
fn a_protocol_method_name_is_read_from_its_std_decl() {
    let mut copies = Vec::new();
    for dir in ["checker", "compiler", "vm", "base"] {
        let root = Path::new("src");
        for path in rust_files(&root.join(dir)) {
            let rel = path.strip_prefix(root).unwrap();
            if is_test_file(rel) {
                continue;
            }
            let code = production_code(&fs::read_to_string(&path).unwrap(), false);
            let lines: Vec<&str> = code.lines().collect();
            for (line, method) in protocol_method_literals(&code) {
                let exempt = NOT_PROTOCOL_METHODS.iter().any(|(file, site, _)| {
                    rel == Path::new(file) && lines[line - 1].contains(site)
                });
                if !exempt {
                    copies.push(format!("src/{}:{line}: \"{method}\"", rel.display()));
                }
            }
        }
    }
    assert!(
        copies.is_empty(),
        "a protocol method name spelled outside its std decl (read `Hook::method` or \
         `hooks::protocol_methods`):\n{}",
        copies.join("\n")
    );
    // The rule itself: each shape counts once; a type name or an arity text does not.
    let sample = "if method == \"add\" {}\nmatch (method, n) {\n    (\"neg\", 0) => 1,\n    \"str\" => 2,\n}\nself.hook_method(ty, \"Eq\", \"eq\");\nOp::CallMethod { name: \"next\".to_string() };\nlet t = \"str\";\nself.arity_err(\"contains\", args, 1, span);\nif matches!(m, \"shl\" | \"x\") {}\nmatch name {\n    \"hash\" => 3,\n}\n";
    let found: Vec<String> = protocol_method_literals(&production_code(sample, false))
        .into_iter()
        .map(|(_, m)| m)
        .collect();
    assert_eq!(
        found,
        ["add", "neg", "str", "eq", "next", "shl", "hash"],
        "{found:?}"
    );
    // Each exemption still names a live site: a deleted site takes its row with it.
    for (file, site, why) in NOT_PROTOCOL_METHODS {
        let code = production_code(
            &fs::read_to_string(Path::new("src").join(file)).unwrap(),
            false,
        );
        assert!(
            code.contains(site),
            "stale exemption src/{file}: `{site}` ({why})"
        );
    }
}

/// A builtin type with a static `from_iter` (its `native struct` decl in `std/prelude.chz`) builds a
/// value from an iterable only there: a call on the type's name with an argument is a type error that
/// names the static. The type list is `NativeStatic::ALL`, generated from the decls, so a new
/// `from_iter` decl joins the rule, and a ctor arm that starts to accept an argument again fails it.
#[test]
fn a_builtin_type_with_from_iter_has_no_ctor_with_an_argument() {
    use chezzi::base::builtin::Builtin;
    use chezzi::base::builtin_method::NativeStatic;
    let mut seen = 0;
    for s in NativeStatic::ALL {
        let (ty, method) = s.key();
        if method != "from_iter" {
            continue;
        }
        assert!(
            Builtin::from_name(ty).is_some(),
            "`{ty}` declares from_iter but is no builtin ctor"
        );
        seen += 1;
        let dir = std::env::temp_dir().join(format!("chezzi-ctor-arg-{ty}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("main.chz"), format!("x := {ty}([1])\n")).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["check", "main.chz"])
            .current_dir(&dir)
            .output()
            .expect("run chezzi");
        let _ = fs::remove_dir_all(&dir);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success()
                && text.contains(&format!("{ty}() takes no argument"))
                && text.contains(&format!("{ty}.from_iter(xs)")),
            "`{ty}([1])` must reject and name `{ty}.from_iter`:\n{text}"
        );
    }
    assert!(seen > 0, "no builtin type declares from_iter");
}

/// A call on a builtin type's name sets no field (owner rule: a constructor sets fields only), so
/// every `native ctor` in `std/prelude.chz` declares no parameter, and a call with an argument is a
/// type error. A conversion is a method on the source value. The ctor list is read from the decls,
/// so a ctor that starts to accept an argument again fails here.
#[test]
fn a_prelude_ctor_takes_no_argument() {
    let prelude = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("std/prelude.chz"))
        .expect("read std/prelude.chz");
    let ctors: Vec<&str> = prelude
        .lines()
        .filter_map(|l| l.strip_prefix("native ctor "))
        .collect();
    assert!(!ctors.is_empty(), "std/prelude.chz declares no native ctor");
    for decl in ctors {
        let (name, rest) = decl
            .split_once('(')
            .expect("a ctor decl has a parameter list");
        assert!(
            rest.starts_with(')'),
            "`native ctor {decl}` declares a parameter: a conversion is a method on the source value"
        );
        let dir =
            std::env::temp_dir().join(format!("chezzi-ctor-noarg-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("main.chz"),
            format!("x := {name}(1)\ny := {name}()\n"),
        )
        .unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["check", "main.chz"])
            .current_dir(&dir)
            .output()
            .expect("run chezzi");
        let _ = fs::remove_dir_all(&dir);
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            !out.status.success()
                && text.matches("takes no argument").count() == 1
                && text.contains("chezzi: 1 type error"),
            "`{name}(1)` must reject with one error and `{name}()` must check clean:\n{text}"
        );
    }
}

/// The lines of production code `code` that give a native argument a default by hand: an
/// `args.get(i)` / `args.first()` read whose next lines take a literal for the absent case
/// (`.unwrap_or(..)`, `unwrap_or_default`, `None => <literal>`), or a count test `arg_count() >`.
/// A native's defaults belong to its decl: the call site fills them (`Checker::bind_call`), and a
/// call through a fn value is filled by `Vm::fill_decl_defaults` from the generated table.
fn hand_defaults(code: &str) -> Vec<usize> {
    let lines: Vec<&str> = code.lines().collect();
    let literal_arm = |l: &str| {
        l.split_once("None =>").is_some_and(|(_, rest)| {
            let r = rest.trim_start();
            r.starts_with(|c: char| c.is_ascii_digit() || c == '"' || c == '-')
                || r.starts_with("true")
                || r.starts_with("false")
        })
    };
    let mut hits = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        if line.contains("arg_count() >") || line.contains("arg_count() <") {
            hits.push(n + 1);
            continue;
        }
        if !(line.contains("args.get(") || line.contains("args.first()")) {
            continue;
        }
        let window = &lines[n..(n + 5).min(lines.len())];
        if window
            .iter()
            .any(|l| l.contains(".unwrap_or(") || l.contains("unwrap_or_default") || literal_arm(l))
        {
            hits.push(n + 1);
        }
    }
    hits
}

#[test]
fn a_native_argument_takes_its_default_from_its_decl() {
    let mut copies = Vec::new();
    for dir in ["src/vm", "src/native"] {
        let root = Path::new(dir);
        for path in rust_files(root) {
            let rel = path.strip_prefix(root).unwrap();
            if is_test_file(rel) {
                continue;
            }
            let code = production_code(&fs::read_to_string(&path).unwrap(), false);
            for n in hand_defaults(&code) {
                copies.push(format!("{dir}/{}:{n}", rel.display()));
            }
        }
    }
    assert!(
        copies.is_empty(),
        "a native argument defaulted by hand (its decl owns the default):\n{}",
        copies.join("\n")
    );
    // The scan fires on each shape this rule deleted (`io_buffered`'s size, `parse_timeout_ms`'s
    // and `read_timeout`'s absent case, `signed_arg`'s `false`), and not on a plain read.
    for (shape, fires) in [
        ("let cap = match args.get(1) {\n    None => 8192,\n", true),
        (
            "let s = args.get(1).and_then(|v| v.as_bool()).unwrap_or(false);\n",
            true,
        ),
        ("if h.arg_count() > idx {\n", true),
        (
            "let Some(&v) = args.get(idx) else {\n    return Err(bad());\n};\n",
            false,
        ),
    ] {
        assert_eq!(!hand_defaults(shape).is_empty(), fires, "{shape}");
    }
}

/// The identifiers of `code`, in order (a word of `[A-Za-z0-9_]`).
fn idents(code: &str) -> impl Iterator<Item = &str> {
    code.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
}

/// The deadlock verdict is decided once, as Go's `checkdead` decides it: `MnSched::on_deadlock` in
/// `vm/deadlock.rs` is its one definition, and no error carries a deadlock flag of its own (a
/// deadlock is `RunHalt::Deadlock`, read through `run_halt()`), so no `is_deadlock` field or read
/// is left anywhere in `src`, tests included.
#[test]
fn the_deadlock_verdict_has_one_definition() {
    let src = Path::new("src");
    let mut defs = Vec::new();
    let mut flags = Vec::new();
    for path in rust_files(src) {
        let rel = path.strip_prefix(src).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        let code = production_code(&text, false);
        for (n, line) in code.lines().enumerate() {
            if !is_test_file(rel) && line.contains("fn on_deadlock(") {
                defs.push(format!("src/{}:{}", rel.display(), n + 1));
            }
            if idents(line).any(|w| w == "is_deadlock") {
                flags.push(format!("src/{}:{}", rel.display(), n + 1));
            }
        }
    }
    assert!(
        defs.len() == 1 && defs[0].starts_with("src/vm/deadlock.rs:"),
        "`fn on_deadlock` must be defined once, in src/vm/deadlock.rs; found:\n{}",
        defs.join("\n")
    );
    assert!(
        flags.is_empty(),
        "a deadlock is `RunHalt::Deadlock`, never an `is_deadlock` flag:\n{}",
        flags.join("\n")
    );
}

/// The run's awake count (`quiesce::Awake`) changes only at a task's start, park, wake and end:
/// its word (`awake` and `alive`) is written only by `task_started`, `task_ended`, `asleep` and
/// `woken`. The fields are private, so only `vm/quiesce.rs` can reach them; inside it, a write to
/// the word from any other fn, or a reach into `awake.0` from outside `impl Awake`, fails here.
#[test]
fn the_awake_count_has_four_writers() {
    const WRITERS: &[&str] = &["task_started", "task_ended", "asleep", "woken"];
    const WRITES: &[&str] = &["fetch_", "store(", "swap(", "compare_exchange"];
    let code = production_code(&fs::read_to_string("src/vm/quiesce.rs").unwrap(), false);
    let decl = code
        .lines()
        .find(|l| l.contains("struct Awake("))
        .expect("quiesce.rs declares `struct Awake(..)`");
    let fields = &decl[decl.find("struct Awake(").unwrap()..];
    assert!(
        !fields.contains("pub"),
        "Awake's fields must stay private: {decl}"
    );
    let mut bad = Vec::new();
    let mut in_impl = false;
    let mut func = "";
    for (n, line) in code.lines().enumerate() {
        if line.starts_with("impl Awake {") {
            in_impl = true;
            continue;
        }
        if in_impl && line.starts_with('}') {
            in_impl = false;
            continue;
        }
        if in_impl {
            if let Some(at) = line.find("fn ") {
                let name = &line[at + 3..];
                func = &name[..name.find('(').unwrap_or(name.len())];
            }
            let writes_word = line.contains("self.0.") && WRITES.iter().any(|w| line.contains(w));
            if writes_word && !WRITERS.contains(&func) {
                bad.push(format!("src/vm/quiesce.rs:{} in fn `{func}`", n + 1));
            }
        } else if line.contains("awake.0") {
            bad.push(format!("src/vm/quiesce.rs:{} outside `impl Awake`", n + 1));
        }
    }
    assert!(
        bad.is_empty(),
        "the awake count is written only by `Awake::{{{}}}`:\n{}",
        WRITERS.join(", "),
        bad.join("\n")
    );
}

/// Plan 2026-11-18-every-wait-parks Task 6: a host (Rust) frame under running code is the one
/// thing that keeps a wait from parking, and it is counted in one place. `native_reentry` is
/// declared on `Vm` (`vm/mod.rs`), written by `Vm::reentered` (`vm/exec.rs`) and read by
/// `Vm::block_ctx` (`vm/block.rs`). `Vm::reentered`, `Vm::guarded` and `Vm::guarded_walk` (the
/// ways in) are called only where code must run on the Rust stack: an FFI callback, a map/set
/// probe hook, a structural walk with no frame to resume, the Rust-stack `defer` drain, and the
/// `Inline` native / builtin callees of a HOF or box closure. Every other wait runs as a frame.
#[test]
fn a_host_frame_is_counted_in_one_place() {
    const COUNTER: &[&str] = &["vm/mod.rs", "vm/exec.rs", "vm/block.rs"];
    const CALLERS: &[(&str, &str)] = &[
        ("vm/exec.rs", "defines the three"),
        ("vm/host.rs", "an FFI callback: a C frame is under it"),
        ("vm/hash.rs", "a map/set probe hook"),
        (
            "vm/walk.rs",
            "a nested `==` with no frame to resume (`then: None`)",
        ),
        (
            "vm/compare.rs",
            "a nested `<` with no frame to resume (`then: None`)",
        ),
        (
            "vm/display.rs",
            "a nested `str` with no frame to resume (`then: None`)",
        ),
        ("vm/ret_action.rs", "`hook_op`'s fallback"),
        (
            "vm/call.rs",
            "`run_one_deferred`, the Rust-stack `defer` drain",
        ),
        ("vm/list_hof.rs", "an `Inline` native or builtin HOF callee"),
        (
            "vm/shared_methods.rs",
            "an `Inline` native or builtin box closure",
        ),
    ];
    let src = Path::new("src");
    let mut bad = Vec::new();
    for path in rust_files(src) {
        let rel = path.strip_prefix(src).unwrap();
        if is_test_file(rel) {
            continue;
        }
        let file = rel.to_string_lossy().replace('\\', "/");
        let code = production_code(&fs::read_to_string(&path).unwrap(), false);
        for (n, line) in code.lines().enumerate() {
            let at = format!("src/{file}:{}", n + 1);
            if idents(line).any(|w| w == "native_reentry") && !COUNTER.contains(&file.as_str()) {
                bad.push(format!("{at}: names `native_reentry`"));
            }
            for name in ["reentered", "guarded", "guarded_walk"] {
                let call = format!(".{name}(");
                let calls = line.match_indices(&call).any(|(i, _)| {
                    // `BlockCtx::reentered()` takes no argument: it reads the context.
                    !line[i + call.len()..].starts_with(')')
                });
                if calls && !CALLERS.iter().any(|(f, _)| *f == file) {
                    bad.push(format!("{at}: calls `Vm::{name}`"));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "a host frame is counted by `Vm::reentered` alone, from the files in CALLERS:\n{}",
        bad.join("\n")
    );
}

/// Plan 2026-11-21-cancel-is-a-wake Task 2: every cancel (a child fault, an owner's abort,
/// `Executor.cancel()`, its join `--timeout`, `Task.cancel()`, `os.exit`, the `--timeout` gap
/// wake) goes through one entry, `cancel` in `vm/mnsched_verdict.rs`. It trips the flag, drains
/// the fibers the flag covers on its own sched and then on every live sched, and pokes the idle
/// workers. So the trip (`trip_cancel_flag`) and the drain halves are called only in that file,
/// and the registry-wide copies are gone. `vm/poller.rs` holds the netpoller half's own body.
#[test]
fn every_cancel_goes_through_one_entry() {
    const OWNER: &str = "vm/mnsched_verdict.rs";
    const HALVES: &[(&str, &[&str])] = &[
        ("trip_cancel_flag", &[OWNER]),
        ("cancel_all", &[OWNER]),
        ("drain_family", &[OWNER]),
        ("drain_job", &[OWNER]),
        ("drain_where", &[OWNER, "vm/poller.rs"]),
        ("cancel_drain_where", &[OWNER]),
        ("drain_parked", &[OWNER]),
    ];
    const GONE: &[&str] = &[
        "drain_live_scheds",
        "poke_live_scheds",
        "cancel_fiber_owned_family",
        "trip_scope_cancel",
        "cancel_drain",
    ];
    let src = Path::new("src");
    let mut bad = Vec::new();
    for path in rust_files(src) {
        let rel = path.strip_prefix(src).unwrap();
        let file = rel.to_string_lossy().replace('\\', "/");
        let code = production_code(&fs::read_to_string(&path).unwrap(), false);
        for (n, line) in code.lines().enumerate() {
            let at = format!("src/{file}:{}", n + 1);
            for w in idents(line).filter(|w| GONE.contains(w)) {
                bad.push(format!("{at}: names `{w}`"));
            }
            if is_test_file(rel) {
                continue;
            }
            for (name, owners) in HALVES {
                let call = format!("{name}(");
                let calls = line.match_indices(&call).any(|(i, _)| {
                    let before = line[..i].trim_end();
                    let ident_char = |c: char| c.is_ascii_alphanumeric() || c == '_';
                    !line[..i].ends_with(ident_char) && !before.ends_with("fn")
                });
                if calls && !owners.contains(&file.as_str()) {
                    bad.push(format!("{at}: calls `{name}`"));
                }
            }
        }
    }
    assert!(
        bad.is_empty(),
        "a cancel trips and wakes through `cancel` in src/{OWNER} alone:\n{}",
        bad.join("\n")
    );
}

/// Phase 4 Part B: `Executor` is plain Chezzi in `std/concurrency/executor.chz` (a job queue, its
/// workers and each job's token all live there). Every name below was one piece of the Rust job
/// machinery that owned it before -- the scheduler's job settle/seal events, the held-job cap, the
/// executor registry and its per-test/exit joins, the `Obj::Executor` heap layout, `Op::NewExecutor`,
/// and the runner's `FaultSource::ExecutorJob` row. Naming one in production code again means a
/// second Executor has grown in Rust: the std pool is the only one. `halt_over_backlog` is NOT here:
/// it also serves nursery scopes.
#[test]
fn no_production_file_revives_the_rust_executor() {
    const GONE: &[&str] = &[
        "JobEvent",
        "JobStep",
        "JobSettle",
        "JobSeal",
        "job_event",
        "job_settle",
        "settle_job",
        "drop_job",
        "cancel_one",
        "reserve_job_slot",
        "cancel_job",
        "publish_job_fault",
        "is_job_scope",
        "job_cancel",
        "job_tripped",
        "job_cancelled",
        "has_job_fault",
        "exec_limit",
        "exec_active",
        "exec_held",
        "exec_registry",
        "ExecRegistry",
        "ExecJoin",
        "ExecJoinPark",
        "exec_joiners",
        "exec_join_suspend",
        "park_exec_join",
        "executor_hard_halt",
        "ExecutorCore",
        "ExecutorJob",
        "ExecutorJoin",
        "reap_executors_since",
        "exec_registry_mark",
        "drain_live_executors",
        "JobFaultCell",
        "NewExecutor",
    ];
    let src = Path::new("src");
    let mut bad = Vec::new();
    for path in rust_files(src) {
        let rel = path.strip_prefix(src).unwrap();
        if is_test_file(rel) {
            continue;
        }
        let file = rel.to_string_lossy().replace('\\', "/");
        let code = production_code(&fs::read_to_string(&path).unwrap(), false);
        for (n, line) in code.lines().enumerate() {
            for w in idents(line).filter(|w| GONE.contains(w)) {
                bad.push(format!("src/{file}:{}: names `{w}`", n + 1));
            }
        }
    }
    assert!(
        bad.is_empty(),
        "Executor is plain Chezzi in std/concurrency/executor.chz; the Rust job machinery named \
         below was deleted in phase 4 Part B -- a new copy belongs in that std module, not src/:\n{}",
        bad.join("\n")
    );
}
