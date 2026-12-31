//! CLI-level module-root resolution tests. Drives the real `env!("CARGO_BIN_EXE_chezzi")` binary via
//! `std::process::Command` with a real multi-file project on disk, because the "root disagreement"
//! bug (bare `chezzi run` derived the module-graph root TWICE — once from the cwd manifest to locate
//! the entry, once by walking up from the entry FILE to resolve imports — and the two could disagree,
//! silently loading the wrong same-named module) is invisible to the library `build_graph` helpers,
//! which take the entry file directly and always walk up from it.
//!
//! Invariant under test: a single `chezzi` run computes its module-graph root exactly ONCE and uses
//! that SAME root for both (a) locating the entrypoint file and (b) resolving every `import`.

use crate::support::tmp_dir::TmpDir;
use std::process::Command;

/// Build the `proj_silent` tree: an OUTER project whose manifest entrypoint lives beneath a NESTED
/// `chezzi.toml`, with a same-named `shared` module at BOTH roots. The nested marker is the trap.
/// `import shared` is root-relative, so it resolves against whichever root the run picks; the entry
/// self-calls `main()` at the top level so both the bare (manifest) run and an explicit file run
/// produce observable output.
fn proj_silent() -> TmpDir {
    let t = TmpDir::new();
    t.write(
        "chezzi.toml",
        "[project]\nentrypoint = \"services.api.main\"\n",
    );
    t.write(
        "shared.chz",
        "fn util() {\n    print(\"OUTER shared\")\n}\n",
    );
    // A nested marker — the sub-package boundary the buggy resolver stopped at for imports.
    t.write("services/chezzi.toml", "[project]\n");
    t.write(
        "services/shared.chz",
        "fn util() {\n    print(\"INNER shared\")\n}\n",
    );
    t.write(
        "services/api/main.chz",
        "import shared\n\nfn main() {\n    shared.util()\n}\n\nmain()\n",
    );
    t
}

fn run(dir: &std::path::Path, args: &[&str]) -> (String, String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("failed to spawn chezzi");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

// 1. Bare `chezzi run` from the OUTER root must pin the run's root to the manifest that declared the
//    entrypoint (the outer manifest), NOT the nested marker the entry file happens to sit under, so
//    `import shared` resolves to the OUTER shared.chz — never silently the inner one.
#[test]
fn bare_run_uses_manifest_root_not_nested() {
    let t = proj_silent();
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(ok, "bare run should succeed; stderr:\n{stderr}");
    assert!(
        stdout.contains("OUTER shared"),
        "bare run must resolve imports against the manifest root; stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("INNER shared"),
        "bare run must NOT silently load the nested same-named module; stdout:\n{stdout}"
    );
}

// 1b. Same assertion, second call through the CLI — pins the manifest-root resolution at the process
//     boundary a second time (the library golden helpers cannot reproduce this bug).
#[test]
fn bare_run_reruns_manifest_root_resolution() {
    let t = proj_silent();
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(ok, "bare run should succeed; stderr:\n{stderr}");
    assert!(
        stdout.contains("OUTER shared"),
        "bare run must resolve imports against the manifest root; stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("INNER shared"),
        "bare run must NOT silently load the nested module; stdout:\n{stdout}"
    );
}

// 2. Explicit `chezzi run FILE` for a file beneath the nested marker uses the NEAREST marker
//    (services/chezzi.toml) as its root — the conventional Go/Cargo/npm sub-package behavior — so it
//    resolves `shared` to services/shared.chz. This is unchanged and correct; it confirms file-run
//    and manifest-run each stay internally self-consistent.
#[test]
fn file_run_uses_nearest_marker() {
    let t = proj_silent();
    let (stdout, stderr, ok) = run(&t.0, &["run", "services/api/main.chz"]);
    assert!(ok, "explicit file run should succeed; stderr:\n{stderr}");
    assert!(
        stdout.contains("INNER shared"),
        "explicit file run uses the nearest marker (sub-package root); stdout:\n{stdout}"
    );
    assert!(
        !stdout.contains("OUTER shared"),
        "explicit file run must NOT reach past the nearest marker; stdout:\n{stdout}"
    );
}

/// A normal single-root project (NO nested marker): entrypoint `src.main`, `src/main.chz` imports a
/// root-level `greet` module and self-calls `main()`. Includes a marker-free nested subdir for the
/// cwd-invariance check.
fn single_root() -> TmpDir {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main\"\n");
    t.write(
        "src/main.chz",
        "import greet\n\nfn main() {\n    greet.hello()\n}\n\nmain()\n",
    );
    // Root-relative import: `import greet` resolves to <root>/greet.chz.
    t.write("greet.chz", "fn hello() {\n    print(\"greetings\")\n}\n");
    // A marker-free subdir: walking up from here must find the SAME (only) manifest.
    std::fs::create_dir_all(t.0.join("sub/deeper")).unwrap();
    t
}

// 3 + 6. A single-root project behaves identically for bare-run (from root and from a marker-free
//         nested subdir — cwd-invariance) and explicit file-run; all three print the same line.
#[test]
fn single_root_bare_and_file_agree() {
    let t = single_root();

    let (a, ea, oka) = run(&t.0, &["run"]);
    assert!(oka, "bare run from root; stderr:\n{ea}");
    assert!(a.contains("greetings"), "bare run stdout:\n{a}");

    let (b, eb, okb) = run(&t.0.join("sub/deeper"), &["run"]);
    assert!(okb, "bare run from nested subdir; stderr:\n{eb}");
    assert!(
        b.contains("greetings"),
        "cwd-invariance: bare run from a nested subdir must find the same manifest; stdout:\n{b}"
    );

    let (c, ec, okc) = run(&t.0, &["run", "src/main.chz"]);
    assert!(okc, "explicit file run; stderr:\n{ec}");
    assert!(c.contains("greetings"), "explicit file run stdout:\n{c}");

    assert_eq!(a, b, "bare run must be cwd-invariant");
    assert_eq!(
        a, c,
        "bare run and explicit file run must agree on a single-root project"
    );
}

// M24 — a manifest `module:function` entrypoint is invoked BY NAME with no arguments, so it cannot
// take a hidden static-protocol type witness: there is no call site to pin `T`. Before this it
// type-checked green and then died at startup with the HIDDEN arity leaked into the message
// ("function 'main' expects 1 argument(s), got 0"), naming a parameter the source does not declare.
// Driven through the real binary because the entrypoint's name is CLI state — the library check
// helpers never see it.
#[test]
fn witness_taking_manifest_entrypoint_is_refused_with_its_reason() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write(
        "src/main.chz",
        "protocol Default {\n    fn default() -> Self\n}\nstruct Counter {\n    n: int\n    fn default() -> Counter {\n        return Counter(5)\n    }\n}\nfn main[T: Default]() {\n    print(T.default())\n}\n",
    );

    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(!ok, "must be refused; stdout:\n{stdout}");
    assert!(
        stderr.contains("the manifest entrypoint 'main' is invoked with no arguments"),
        "the error must name the real cause, not the hidden arity; stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("expects 1 argument(s), got 0"),
        "the hidden witness arity must never leak into a user-facing message; stderr:\n{stderr}"
    );

    // The same shape WITHOUT a static-carrying bound still runs: only the witness is refused.
    t.write("src/main.chz", "fn main[T]() {\n    print(\"ran\")\n}\n");
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(
        ok,
        "a plain generic entrypoint still runs; stderr:\n{stderr}"
    );
    assert!(stdout.contains("ran"), "stdout:\n{stdout}");

    // …and an explicit FILE run of the same module is untouched — on the WITNESS variant, which is
    // what the previous version of this test failed to exercise: it kept the non-witness `fn
    // main[T]()` above, so it asserted less than its name said and a regression walked straight
    // through it. `chezzi run <file>` is script mode (top level only, never invokes `main`), so the
    // entrypoint gate — which is about a call that does not happen here — must not fire.
    t.write(
        "src/main.chz",
        "protocol Default {\n    fn default() -> Self\n}\nstruct Counter {\n    n: int\n    fn default() -> Counter {\n        return Counter(5)\n    }\n}\nfn main[T: Default]() {\n    print(T.default())\n}\nprint(\"top\")\n",
    );
    let (stdout, stderr, ok) = run(&t.0, &["run", "src/main.chz"]);
    assert!(ok, "explicit file run; stderr:\n{stderr}");
    assert!(
        stdout.contains("top"),
        "a file run executes the top level; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
    // …while the bare manifest run of that same file is still refused.
    let (_stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(!ok, "the manifest run is still gated; stderr:\n{stderr}");
}

/// The gate is about the manifest INVOKING the entrypoint, so it must cover every shape that call
/// cannot supply — not only the hidden witness parameter. `fn main(a: int)` type-checked green and
/// then died at startup with *"function 'main' expects 1 argument(s), got 0"*.
#[test]
fn a_manifest_entrypoint_taking_arguments_is_refused_at_check_time() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write("src/main.chz", "fn main(a: int) {\n    print(a)\n}\n");

    let (stdout, stderr, ok) = run(&t.0, &["check", "src/main.chz"]);
    assert!(!ok, "check must refuse it; stdout:\n{stdout}");
    let out = format!("{stdout}{stderr}");
    assert!(
        out.contains("the manifest entrypoint 'main' is invoked with no arguments"),
        "check must name the real cause; output:\n{out}"
    );
    let (_stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(!ok, "and the run agrees; stderr:\n{stderr}");
    assert!(
        !stderr.contains("expects 1 argument(s), got 0"),
        "the startup arity error must be pre-empted; stderr:\n{stderr}"
    );
    // A nullary entrypoint is untouched.
    t.write("src/main.chz", "fn main() {\n    print(\"ran\")\n}\n");
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(ok, "stderr:\n{stderr}");
    assert!(stdout.contains("ran"), "stdout:\n{stdout}");
}

// M24 — the SAME entrypoint gate must be reachable from every consumer that statically checks the
// file, not just from bare `chezzi run`. The entrypoint is a property of the PROJECT (the manifest
// declares `main`'s required shape, exactly as Go requires `func main()` to be nullary), so
// `chezzi check` — and through the same derivation the editor/LSP — must report it too. It used to
// be CLI state threaded only through the bare-run path, so `chezzi check src/main.chz` said "ok: no
// type errors" about a project that cannot start.
#[test]
fn a_witness_taking_manifest_entrypoint_is_refused_by_check_too() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write(
        "src/main.chz",
        "protocol Default {\n    fn default() -> Self\n}\nstruct Counter {\n    n: int\n    fn default() -> Counter {\n        return Counter(5)\n    }\n}\nfn main[T: Default]() {\n    print(T.default())\n}\n",
    );

    let (stdout, stderr, ok) = run(&t.0, &["check", "src/main.chz"]);
    assert!(!ok, "check must refuse it too; stdout:\n{stdout}");
    let out = format!("{stdout}{stderr}");
    assert!(
        out.contains("the manifest entrypoint 'main' is invoked with no arguments"),
        "check must give the same reason as run; output:\n{out}"
    );

    // A file that is NOT the manifest entrypoint keeps every generic position it had.
    t.write(
        "src/other.chz",
        "protocol Default {\n    fn default() -> Self\n}\nstruct Counter {\n    n: int\n    fn default() -> Counter {\n        return Counter(5)\n    }\n}\nfn main[T: Default]() {\n    print(T.default())\n}\n",
    );
    let (stdout, stderr, ok) = run(&t.0, &["check", "src/other.chz"]);
    assert!(
        ok,
        "only the declared entrypoint module is gated; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

// F4 — `chezzi test` checks each `*_test.chz` as its OWN entry graph, so a warning declared in a
// SHARED imported module was re-printed once per importer (measured: one warning in `lib.chz`, two
// importing test files → the same line twice). Each distinct diagnostic must be printed once per
// invocation. CLI-level because the warnings go straight to the process's stderr.
#[test]
fn a_shared_modules_warning_prints_once_per_test_run() {
    let t = TmpDir::new();
    // The W8-2 discarded-carrier warning: a `Result` dropped inside a fn body.
    t.write(
        "lib.chz",
        "fn g() -> int!Error {\n    return ?1\n}\nfn helper() {\n    g()\n}\n",
    );
    t.write(
        "a_test.chz",
        "import lib\n\ntest \"a\" {\n    assert true\n}\n",
    );
    t.write(
        "b_test.chz",
        "import lib\n\ntest \"b\" {\n    assert true\n}\n",
    );

    let (stdout, stderr, ok) = run(&t.0, &["test", "."]);
    assert!(ok, "the suite must still pass; stdout:\n{stdout}\n{stderr}");
    let hits = stderr.matches("is discarded").count();
    assert_eq!(hits, 1, "one warning, printed once; stderr:\n{stderr}");
}

// TICKET-003 — manifest-mode `chezzi run` has no file path to put program args after, so a `--`
// terminator must exist to forward everything after it unchanged, `--` itself consumed.
#[test]
fn bare_run_forwards_args_after_double_dash() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main\"\n");
    t.write("src/main.chz", "import std.os\nprint(os.args())\n");
    let (stdout, stderr, ok) = run(&t.0, &["run", "--", "--dir", "logs"]);
    assert!(ok, "run should succeed; stderr:\n{stderr}");
    assert!(
        stdout.contains("['--dir', 'logs']"),
        "-- must forward both args unchanged, and be itself consumed; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

// TICKET-003 boundary — file-mode already forwarded args after the path, but did NOT strip a
// literal `--` terminator before this fix; confirm the same new arm covers file-mode too.
#[test]
fn file_run_strips_double_dash_terminator() {
    let t = TmpDir::new();
    let file = t.write("prog.chz", "import std.os\nprint(os.args())\n");
    let (stdout, stderr, ok) = run(
        &t.0,
        &["run", file.to_str().unwrap(), "--", "--dir", "logs"],
    );
    assert!(ok, "run should succeed; stderr:\n{stderr}");
    assert!(
        stdout.contains("['--dir', 'logs']"),
        "-- must be consumed in file-mode too, not forwarded literally; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

// TICKET-143 (W14-20) — only a `--` in TERMINATOR position (right after the path) is consumed. A `--`
// after a program arg is the program's own and is forwarded (Go `go run main.go a -- b` -> [a -- b],
// Python and `cargo run -- a -- b` too), so `std.flag` never parses a flag the user put after it.
#[test]
fn file_run_forwards_a_mid_args_double_dash() {
    let t = TmpDir::new();
    let file = t.write("prog.chz", "import std.os\nprint(os.args())\n");
    let (stdout, stderr, ok) = run(&t.0, &["run", file.to_str().unwrap(), "a", "--", "b"]);
    assert!(ok, "run should succeed; stderr:\n{stderr}");
    assert!(
        stdout.contains("['a', '--', 'b']"),
        "a `--` after a program arg must be forwarded; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

// TICKET-143 pin — in manifest mode the first `--` is the terminator and a second one is forwarded.
// (Green on base too: once `forwarding` is set every later arg is forwarded.)
#[test]
fn bare_run_forwards_a_second_double_dash() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main\"\n");
    t.write("src/main.chz", "import std.os\nprint(os.args())\n");
    let (stdout, stderr, ok) = run(&t.0, &["run", "--", "a", "--", "b"]);
    assert!(ok, "run should succeed; stderr:\n{stderr}");
    assert!(
        stdout.contains("['a', '--', 'b']"),
        "only the first `--` is the terminator; stdout:\n{stdout}\nstderr:\n{stderr}"
    );
}

// W13-21 — a manifest entrypoint that returns `Err(...)` faults with NO file coordinate: the
// synthetic entry-call site (the point that invokes `main` by name from the manifest, before any
// user frame exists) renders `line 1, col 1` with no path, unlike a real in-body fault which names
// `src/main.chz`. Expected: the coordinate names the entrypoint file.
#[test]
fn manifest_entrypoint_err_reports_the_entry_file() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write(
        "src/main.chz",
        "fn main() -> int!str {\n    return !\"main failed\"\n}\n",
    );
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(!ok, "an Err entrypoint must fault; stdout:\n{stdout}");
    assert!(
        stderr.contains("unhandled error: main failed"),
        "stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("src/main.chz") || stderr.contains("src\\main.chz"),
        "the fault must name the entrypoint file, not render bare 'line 1, col 1'; stderr:\n{stderr}"
    );
}

// W13-21 — the `None` arm goes through the same `Vm::top_level_error` call as `Err`; both must name
// the entrypoint file.
#[test]
fn manifest_entrypoint_none_reports_the_entry_file() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write("src/main.chz", "fn main() -> int? {\n    return None\n}\n");
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(!ok, "a None entrypoint must fault; stdout:\n{stdout}");
    assert!(
        stderr.contains("unhandled error: None"),
        "stderr:\n{stderr}"
    );
    assert!(
        stderr.contains("src/main.chz") || stderr.contains("src\\main.chz"),
        "the fault must name the entrypoint file, not render bare 'line 1, col 1'; stderr:\n{stderr}"
    );
}

// W13-21 — a real in-body fault's headline already names the file; the CALL-SITE `at main (called
// at …)` frame line must too.
#[test]
fn manifest_entrypoint_frame_line_names_the_entry_file() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write(
        "src/main.chz",
        "fn main() -> int {\n    xs := [1]\n    return xs[3]\n}\n",
    );
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(
        !ok,
        "an out-of-bounds entrypoint must fault; stdout:\n{stdout}"
    );
    assert!(
        stderr.contains("at main (called at ") && stderr.contains("src/main.chz"),
        "the call-site frame must name the entrypoint file; stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("called at line 1, col 1"),
        "the call-site frame must not render a bare coordinate; stderr:\n{stderr}"
    );
}

// W13-21 — a missing manifest entrypoint function has no proto at all; the two pre-callee guards in
// `Vm::invoke_entrypoint` must keep `Span::RUNTIME` rather than borrow a coordinate from elsewhere.
#[test]
fn a_missing_manifest_entrypoint_function_keeps_its_bare_coordinate() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:nope\"\n");
    t.write("src/main.chz", "fn main() -> int {\n    return 1\n}\n");
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(
        !ok,
        "a missing entrypoint function must fault; stdout:\n{stdout}"
    );
    assert!(
        stderr.contains("entrypoint function") && stderr.contains("not found"),
        "stderr:\n{stderr}"
    );
}

// W13-21 DEC-048 honesty guard — a closure entrypoint has no `FnDecl`, so it must keep the bare
// `line 1, col 1` coordinate rather than borrow one from somewhere it does not belong.
#[test]
fn a_closure_entrypoint_keeps_its_bare_coordinate() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write(
        "src/main.chz",
        "main := fn() -> int!str: !\"closure failed\"\n",
    );
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(
        !ok,
        "an Err closure entrypoint must fault; stdout:\n{stdout}"
    );
    assert!(
        stderr.contains("runtime error (line 1, col 1): unhandled error: closure failed"),
        "stderr:\n{stderr}"
    );
    assert!(
        !stderr.contains("main.chz:"),
        "a closure entrypoint has no declaration to borrow a coordinate from; stderr:\n{stderr}"
    );
}

// TICKET-150 (W14-35c) — a manifest entrypoint naming a function the entry module never binds is
// refused BEFORE any user code runs, by `check` and by bare `run`, and the error names `chezzi.toml`
// (Go and cargo reject a bad entry up front). Before, `run` executed the module's top level first.
#[test]
fn a_missing_manifest_entrypoint_is_refused_by_check_and_run() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:nope\"\n");
    t.write(
        "src/main.chz",
        "print(\"TOP RAN\")\nfn main() {\n    print(\"main ran\")\n}\n",
    );
    let (stdout, stderr, ok) = run(&t.0, &["check", "src/main.chz"]);
    let all = format!("{stdout}{stderr}");
    assert!(!ok, "check must reject the missing entrypoint:\n{all}");
    assert!(
        all.contains("chezzi.toml") && all.contains("'nope'"),
        "check output:\n{all}"
    );
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(!ok, "run must reject the missing entrypoint:\n{stdout}");
    assert!(
        !stdout.contains("TOP RAN"),
        "the module top level ran before the entrypoint was validated:\n{stdout}"
    );
    assert!(stderr.contains("chezzi.toml"), "stderr:\n{stderr}");
}

// The rejection must not refuse a project that runs today: an entrypoint bound by a top-level `let`
// or by an `import … from` is a valid runtime binding (`Compiler::collect_globals`).
#[test]
fn a_manifest_entrypoint_bound_by_a_let_or_an_import_still_runs() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write(
        "src/main.chz",
        "fn helper() {\n    print(\"helper ran\")\n}\nmain := helper\n",
    );
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(ok, "a let-bound entrypoint must run; stderr:\n{stderr}");
    assert!(stdout.contains("helper ran"), "stdout:\n{stdout}");

    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\nentrypoint = \"src.main:main\"\n");
    t.write("src/lib.chz", "fn main() {\n    print(\"lib main\")\n}\n");
    t.write("src/main.chz", "import main from src.lib\n");
    let (stdout, stderr, ok) = run(&t.0, &["run"]);
    assert!(ok, "an import-bound entrypoint must run; stderr:\n{stderr}");
    assert!(stdout.contains("lib main"), "stdout:\n{stdout}");
}

// The marker is found from every spelling of the file. A relative path has no parents above the
// current directory, so walking the path as typed stopped too early: at `""` (`cannot resolve :`) or
// inside `src/` (the wrong root).
#[test]
fn test_command_finds_the_root_from_every_path_spelling() {
    let t = TmpDir::new();
    t.write("chezzi.toml", "[project]\n");
    t.write(
        "src/x.chz",
        "fn add(a: int, b: int) -> int {\n    return a + b\n}\n",
    );
    t.write(
        "src/x_test.chz",
        "import add from src.x\n\ntest \"adds\" {\n    assert add(1, 2) == 3\n}\n",
    );
    std::fs::create_dir(t.join("src/sub")).unwrap();
    let absolute = t.join("src/x_test.chz").to_string_lossy().into_owned();
    for (dir, arg) in [
        ("", "src/x_test.chz"),
        ("", "./src/x_test.chz"),
        ("", "src"),
        ("", "."),
        ("", absolute.as_str()),
        ("src", "x_test.chz"),
        ("src", "."),
        ("src/sub", "../x_test.chz"),
        ("src/sub", ".."),
    ] {
        let (stdout, stderr, ok) = run(&t.join(dir), &["test", arg]);
        assert!(
            ok && stdout.contains("1 passed"),
            "`chezzi test {arg}` in {dir:?}:\n{stdout}{stderr}"
        );
    }
    let (stdout, stderr, ok) = run(&t.join("src"), &["check", "x_test.chz"]);
    assert!(ok, "`chezzi check x_test.chz` in src:\n{stdout}{stderr}");
}

// `..` after a symlinked directory goes to the parent of the link's TARGET, as the OS opens it. The
// root comes from there too, not from the directory that holds the link.
#[cfg(unix)]
#[test]
fn the_root_follows_a_symlink_before_a_dotdot() {
    let t = TmpDir::new();
    t.write("other/chezzi.toml", "[project]\n");
    t.write("other/dep.chz", "fn f() -> int {\n    return 1\n}\n");
    t.write("other/main.chz", "import f from dep\nprint(f())\n");
    t.write("other/b/chezzi.toml", "[project]\n");
    t.write("proj/chezzi.toml", "[project]\n");
    std::os::unix::fs::symlink("../other/b", t.join("proj/link")).unwrap();
    let absolute = t.join("proj/link/../main.chz");
    for arg in ["link/../main.chz", absolute.to_str().unwrap()] {
        let (stdout, stderr, ok) = run(&t.join("proj"), &["run", arg]);
        assert!(
            ok && stdout == "1\n",
            "`chezzi run {arg}`:\n{stdout}{stderr}"
        );
    }
}

/// Without a `chezzi.toml` the root is the directory of the entry file, so the same file works from one
/// start and not from another. The error says so, and names the directory that would be the right root.
#[test]
fn a_missing_module_names_a_root_without_a_manifest() {
    const WHY: &str =
        "no chezzi.toml was found, so imports start in the directory of the entry file";
    const UTIL: &str = "fn sq(x: int) -> int {\n    return x * x\n}\n";
    // (the import, is there a chezzi.toml, the module that exists, says why, names the directory)
    let entry = "app/shapes/circle.chz";
    let util = "app/shapes/util.chz";
    for (import, toml, file, why, found) in [
        ("import shapes.util", false, util, true, true),
        (
            "import shapes.util",
            false,
            "app/shapes/util/mod.chz",
            true,
            true,
        ),
        ("import shapes.nope", false, util, true, false),
        ("import shapes.nope", true, util, false, false),
        ("import .nope", false, util, false, false),
        ("import std.nope", false, util, false, false),
    ] {
        let t = TmpDir::new();
        t.write(entry, &format!("{import}\n"));
        t.write(file, UTIL);
        if toml {
            t.write("app/chezzi.toml", "[project]\n");
        }
        let (_, stderr, ok) = run(&t.0, &["run", entry]);
        let app = std::fs::canonicalize(t.join("app")).unwrap();
        let add = format!("add a chezzi.toml in {}", app.display());
        assert!(
            !ok && stderr.contains("cannot find module")
                && stderr.contains(WHY) == why
                && stderr.contains(&add) == found,
            "{import}, toml={toml}, {file}:\n{stderr}"
        );
        // The advice works.
        if found {
            t.write("app/chezzi.toml", "");
            let (_, stderr, ok) = run(&t.0, &["run", entry]);
            assert!(ok, "{import}, {file}, after the advice:\n{stderr}");
        }
    }
}
