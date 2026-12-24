//! CLI-level package tests: add / fetch / vendor through the real binary, with local git fixtures.

use std::path::{Path, PathBuf};
use std::process::Command;

#[path = "support/tmp_dir.rs"]
mod tmp_dir;

use tmp_dir::TmpDir;

fn run(dir: &Path, args: &[&str]) -> (String, String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(args)
        .current_dir(dir)
        .output()
        .expect("spawn chezzi");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

fn git(dir: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_AUTHOR_NAME", "t")
        .env("GIT_AUTHOR_EMAIL", "t@t")
        .env("GIT_COMMITTER_NAME", "t")
        .env("GIT_COMMITTER_EMAIL", "t@t")
        .output()
        .expect("run git");
    assert!(
        out.status.success(),
        "git {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn make_repo(t: &TmpDir, rel: &str, manifest: &str, module: &str) -> PathBuf {
    let dir = t.join(rel);
    std::fs::create_dir_all(&dir).unwrap();
    t.write(&format!("{rel}/chezzi.toml"), manifest);
    t.write(&format!("{rel}/hello.chz"), module);
    git(&dir, &["init", "--quiet"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "init"]);
    git(&dir, &["tag", "v0.1.0"]);
    std::fs::canonicalize(dir).unwrap()
}

fn file_url(dir: &Path) -> String {
    format!("file://{}", dir.display())
}

fn init_app(t: &TmpDir) -> PathBuf {
    let (_, err, ok) = run(t.0.as_path(), &["init", "app"]);
    assert!(ok, "init failed:\n{err}");
    std::fs::canonicalize(t.join("app")).unwrap()
}

#[test]
fn path_dep_add_and_run_binds_both_names() {
    let t = TmpDir::new();
    t.write("greeter/chezzi.toml", "[project]\nname = \"greeter\"\n");
    t.write(
        "greeter/hello.chz",
        "fn hi() {\n    print(\"hello from greeter\")\n}\n",
    );
    let app = init_app(&t);

    let (out, err, ok) = run(&app, &["add", "../greeter"]);
    assert!(ok, "add failed:\n{err}");
    assert!(out.contains("added greeter"), "stdout: {out}");

    t.write(
        "app/src/main.chz",
        "import greeter.hello\n\nfn main() {\n    hello.hi()\n    greeter.hello.hi()\n}\n",
    );
    let (out, err, ok) = run(&app, &["run"]);
    assert!(ok, "run failed:\n{err}");
    assert_eq!(
        out.matches("hello from greeter").count(),
        2,
        "both `hello.hi()` and `greeter.hello.hi()` must resolve; stdout:\n{out}"
    );
}

#[test]
fn git_dep_from_a_local_repository() {
    let t = TmpDir::new();
    let repo = make_repo(
        &t,
        "greeter",
        "[project]\nname = \"greeter\"\n",
        "fn hi() {\n    print(\"hello from git\")\n}\n",
    );
    let app = init_app(&t);

    let spec = format!("{}@v0.1.0", file_url(&repo));
    let (_, err, ok) = run(&app, &["add", &spec]);
    assert!(ok, "add failed:\n{err}");
    assert!(app.join("chezzi.lock").is_file(), "lock written");
    let lock = std::fs::read_to_string(app.join("chezzi.lock")).unwrap();
    assert!(lock.contains(&file_url(&repo)), "lock:\n{lock}");

    t.write(
        "app/src/main.chz",
        "import greeter.hello\n\nfn main() {\n    hello.hi()\n}\n",
    );
    let (out, err, ok) = run(&app, &["run"]);
    assert!(ok, "run failed:\n{err}");
    assert!(out.contains("hello from git"), "stdout:\n{out}");
}

#[test]
fn missing_checkout_asks_for_fetch_then_fetch_restores() {
    let t = TmpDir::new();
    let repo = make_repo(
        &t,
        "greeter",
        "[project]\nname = \"greeter\"\n",
        "fn hi() {\n    print(\"again\")\n}\n",
    );
    let app = init_app(&t);
    let spec = format!("{}@v0.1.0", file_url(&repo));
    assert!(run(&app, &["add", &spec]).2);
    t.write(
        "app/src/main.chz",
        "import greeter.hello\n\nfn main() {\n    hello.hi()\n}\n",
    );
    std::fs::remove_dir_all(app.join(".chezzi")).unwrap();

    let (_, err, ok) = run(&app, &["run"]);
    assert!(!ok, "run without a checkout must fail");
    assert!(err.contains("chezzi fetch"), "stderr:\n{err}");

    let (_, err, ok) = run(&app, &["fetch"]);
    assert!(ok, "fetch failed:\n{err}");
    let (out, err, ok) = run(&app, &["run"]);
    assert!(ok, "run after fetch failed:\n{err}");
    assert!(out.contains("again"), "stdout:\n{out}");
}

#[test]
fn add_from_a_subdirectory_writes_a_root_relative_path() {
    let t = TmpDir::new();
    t.write("greeter/chezzi.toml", "[project]\nname = \"greeter\"\n");
    t.write(
        "greeter/hello.chz",
        "fn hi() {\n    print(\"from src\")\n}\n",
    );
    let app = init_app(&t);
    t.write("app/src/main.chz", "fn main() {}\n");

    // From app/src, the sibling greeter is `../../greeter`; the manifest needs `../greeter`.
    let (_, err, ok) = run(&app.join("src"), &["add", "../../greeter"]);
    assert!(ok, "add from src failed:\n{err}");
    let manifest = std::fs::read_to_string(app.join("chezzi.toml")).unwrap();
    assert!(
        manifest.contains("path = \"../greeter\""),
        "the path is stored relative to the project root:\n{manifest}"
    );

    t.write(
        "app/src/main.chz",
        "import greeter.hello\n\nfn main() {\n    hello.hi()\n}\n",
    );
    let (out, err, ok) = run(&app, &["run"]);
    assert!(ok, "run failed:\n{err}");
    assert!(out.contains("from src"), "stdout:\n{out}");
}

#[test]
fn a_failed_add_restores_the_manifest() {
    let t = TmpDir::new();
    let repo = make_repo(
        &t,
        "greeter",
        "[project]\nname = \"greeter\"\n",
        "fn hi() {\n    print(\"x\")\n}\n",
    );
    let app = init_app(&t);
    let before = std::fs::read_to_string(app.join("chezzi.toml")).unwrap();

    let spec = format!("{}@v9.9.9", file_url(&repo));
    let (_, err, ok) = run(&app, &["add", &spec]);
    assert!(!ok, "a missing tag must fail:\n{err}");
    assert_eq!(
        before,
        std::fs::read_to_string(app.join("chezzi.toml")).unwrap(),
        "a failed add must not leave the manifest edited"
    );
}

#[test]
fn vendor_runs_without_the_cache() {
    let t = TmpDir::new();
    let repo = make_repo(
        &t,
        "greeter",
        "[project]\nname = \"greeter\"\n",
        "fn hi() {\n    print(\"vendored\")\n}\n",
    );
    let app = init_app(&t);
    let spec = format!("{}@v0.1.0", file_url(&repo));
    assert!(run(&app, &["add", &spec]).2);
    t.write(
        "app/src/main.chz",
        "import greeter.hello\n\nfn main() {\n    hello.hi()\n}\n",
    );
    assert!(app.join("vendor/.chezzi-vendor").exists() || run(&app, &["vendor"]).2);
    std::fs::remove_dir_all(app.join(".chezzi")).unwrap();

    let (out, err, ok) = run(&app, &["run"]);
    assert!(ok, "run from vendor failed:\n{err}");
    assert!(out.contains("vendored"), "stdout:\n{out}");
}

#[test]
fn locked_fetch_rejects_a_modified_checkout() {
    let t = TmpDir::new();
    let repo = make_repo(
        &t,
        "greeter",
        "[project]\nname = \"greeter\"\n",
        "fn hi() {\n    print(\"x\")\n}\n",
    );
    let app = init_app(&t);
    let spec = format!("{}@v0.1.0", file_url(&repo));
    assert!(run(&app, &["add", &spec]).2);

    let cache = app.join(".chezzi/packages");
    let dir = std::fs::read_dir(&cache)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::write(
        dir.join("hello.chz"),
        "fn hi() {\n    print(\"tampered\")\n}\n",
    )
    .unwrap();

    let (_, err, ok) = run(&app, &["fetch", "--locked"]);
    assert!(!ok, "locked fetch must fail on a dirty checkout");
    assert!(err.contains("modified"), "stderr:\n{err}");
}

#[test]
fn transitive_dependency_is_not_importable_from_the_app() {
    let t = TmpDir::new();
    let util = make_repo(
        &t,
        "util",
        "[project]\nname = \"util\"\n",
        "fn u() {\n    print(\"util\")\n}\n",
    );
    let core_manifest = format!(
        "[project]\nname = \"core\"\n\n[dependencies]\nb = {{ git = \"{}\", tag = \"v0.1.0\" }}\n",
        file_url(&util)
    );
    let core = make_repo(
        &t,
        "core",
        &core_manifest,
        "import b.hello\n\nfn c() {\n    b.hello.u()\n}\n",
    );
    let app = init_app(&t);
    let spec = format!("{}@v0.1.0", file_url(&core));
    assert!(run(&app, &["add", &spec]).2);

    t.write(
        "app/src/main.chz",
        "import core.hello\n\nfn main() {\n    core.hello.c()\n}\n",
    );
    let (out, err, ok) = run(&app, &["run"]);
    assert!(
        ok,
        "transitive dep must work inside its own package:\n{err}"
    );
    assert!(out.contains("util"), "stdout:\n{out}");

    t.write(
        "app/src/main.chz",
        "import b.hello\n\nfn main() {\n    b.hello.u()\n}\n",
    );
    let (_, err, ok) = run(&app, &["run"]);
    assert!(!ok, "a transitive dep is not mounted in the app");
    assert!(
        err.contains("cannot find module 'b.hello'"),
        "stderr:\n{err}"
    );
    assert!(
        err.contains("'b' is not a direct dependency of this package (it is declared by 'core')"),
        "the error explains why; stderr:\n{err}"
    );
}
