//! Package-source tests: a local git fixture, no network.

use super::*;
use crate::test_support::TmpDir;
use std::process::Command;

fn git(dir: &std::path::Path, args: &[&str]) {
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

/// A local repo with a tag and one module. `file://` makes it a normal git source.
fn make_repo(base: &std::path::Path, name: &str, manifest: &str) -> std::path::PathBuf {
    let dir = base.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("chezzi.toml"), manifest).unwrap();
    std::fs::write(dir.join("hello.chz"), "fn hi() -> int {\n    return 1\n}\n").unwrap();
    git(&dir, &["init", "--quiet"]);
    git(&dir, &["add", "-A"]);
    git(&dir, &["commit", "--quiet", "-m", "init"]);
    git(&dir, &["tag", "v0.1.0"]);
    std::fs::canonicalize(dir).unwrap()
}

fn url(dir: &std::path::Path) -> String {
    format!("file://{}", dir.display())
}

fn project(t: &TmpDir, deps: &str) -> std::path::PathBuf {
    t.write(
        "app/chezzi.toml",
        &format!("[project]\nname = \"app\"\n\n[dependencies]\n{deps}\n"),
    );
    t.write("app/main.chz", "fn main() {}\n");
    std::fs::canonicalize(t.join("app")).unwrap()
}

#[test]
fn fetch_writes_lock_and_checkout() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );

    let lock = fetch(&root, false, false).expect("fetch");
    let key = source_key(&url(&repo));
    let rev = lock.get(&key).expect("locked");
    assert_eq!(rev.len(), 40, "a full commit in the lock");
    assert!(root.join("chezzi.lock").is_file());
    assert!(
        root.join(".chezzi/packages")
            .join(format!("{}-{}", slug(&url(&repo)), &rev[..12]))
            .join("hello.chz")
            .is_file(),
        "the checkout holds the dependency's module"
    );
}

#[test]
fn load_returns_the_dependency_root() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );
    fetch(&root, false, false).expect("fetch");

    let set = load(&root).expect("load");
    assert_eq!(set.packages.len(), 2);
    assert_eq!(set.packages[0].root, root);
    let dep_root = set.packages[0].dep("greeter").expect("alias");
    assert!(
        dep_root.starts_with(root.join(".chezzi/packages")),
        "got: {}",
        dep_root.display()
    );
    assert!(dep_root.join("hello.chz").is_file());
    assert_eq!(set.of(&dep_root.join("hello.chz")).root.as_path(), dep_root);
}

#[test]
fn load_without_fetch_asks_for_fetch() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );

    let err = load(&root).unwrap_err();
    assert!(err.contains("chezzi fetch"), "got: {err}");
}

#[test]
fn locked_rejects_a_dirty_checkout() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );
    let lock = fetch(&root, false, false).expect("fetch");
    let rev = lock.get(&source_key(&url(&repo))).unwrap();
    let dir = root
        .join(".chezzi/packages")
        .join(format!("{}-{}", slug(&url(&repo)), &rev[..12]));
    std::fs::write(
        dir.join("hello.chz"),
        "fn hi() -> int {\n    return 99\n}\n",
    )
    .unwrap();

    let err = fetch(&root, true, false).unwrap_err();
    assert!(err.contains("modified"), "got: {err}");
}

#[test]
fn vendor_copies_and_load_prefers_it() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );
    fetch(&root, false, false).expect("fetch");
    vendor(&root, false).expect("vendor");

    std::fs::remove_dir_all(root.join(".chezzi")).unwrap();
    let set = load(&root).expect("load from vendor");
    let dep_root = set.packages[0].dep("greeter").expect("alias");
    assert!(
        dep_root.starts_with(root.join("vendor")),
        "got: {}",
        dep_root.display()
    );
    assert!(dep_root.join("hello.chz").is_file());
}

#[test]
fn stale_vendor_marker_is_an_error() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );
    fetch(&root, false, false).expect("fetch");
    vendor(&root, false).expect("vendor");

    let mut lock = Lock::read(&root.join("chezzi.lock")).unwrap().unwrap();
    lock.set(&source_key(&url(&repo)), &"0".repeat(40));
    lock.write(&root.join("chezzi.lock")).unwrap();

    let err = load(&root).unwrap_err();
    assert!(err.contains("out of date"), "got: {err}");
}

#[test]
fn path_dep_cycle_is_an_error() {
    let t = TmpDir::new();
    t.write("a/chezzi.toml", "[dependencies]\nb = { path = \"../b\" }\n");
    t.write("b/chezzi.toml", "[dependencies]\na = { path = \"../a\" }\n");
    let a = std::fs::canonicalize(t.join("a")).unwrap();

    let err = fetch(&a, false, false).unwrap_err();
    assert!(err.contains("dependency cycle"), "got: {err}");
}

#[test]
fn git_package_rejects_a_path_dep() {
    let t = TmpDir::new();
    let repo = make_repo(
        t.0.as_path(),
        "greeter",
        "[dependencies]\nsub = { path = \"../sub\" }\n",
    );
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );

    let err = fetch(&root, false, false).unwrap_err();
    assert!(
        err.contains("may not declare a path dependency"),
        "got: {err}"
    );
}

#[test]
fn path_dep_is_not_written_to_the_lock() {
    let t = TmpDir::new();
    t.write("greeter/chezzi.toml", "[project]\nname = \"greeter\"\n");
    t.write("greeter/hello.chz", "fn hi() {}\n");
    let root = project(&t, "greeter = { path = \"../greeter\" }");

    let lock = fetch(&root, false, false).expect("fetch");
    assert!(lock.is_empty(), "a path dependency is not locked: {lock:?}");
    assert!(
        !root.join("chezzi.lock").exists(),
        "a path-only project gets no lock file at all"
    );
    let set = load(&root).expect("load");
    assert_eq!(set.packages.len(), 2);
}

#[test]
fn vendor_twice_keeps_the_vendored_tree() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );
    fetch(&root, false, false).expect("fetch");
    vendor(&root, false).expect("first vendor");
    let marker = std::fs::read_to_string(root.join("vendor/.chezzi-vendor")).expect("marker");

    vendor(&root, false).expect("second vendor must keep the tree");
    let set = load(&root).expect("load from vendor");
    let dep_root = set.packages[0].dep("greeter").expect("alias");
    assert!(
        dep_root.starts_with(root.join("vendor")),
        "got: {}",
        dep_root.display()
    );
    assert!(dep_root.join("hello.chz").is_file());
    assert_eq!(
        marker,
        std::fs::read_to_string(root.join("vendor/.chezzi-vendor")).expect("marker"),
        "a second vendor must write the same marker"
    );
}

#[test]
fn vendor_after_a_new_dependency_ignores_its_own_marker() {
    let t = TmpDir::new();
    let one = make_repo(t.0.as_path(), "one", "[project]\nname = \"one\"\n");
    let two = make_repo(t.0.as_path(), "two", "[project]\nname = \"two\"\n");
    let root = project(
        &t,
        &format!("one = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&one)),
    );
    fetch(&root, false, false).expect("fetch");
    vendor(&root, false).expect("vendor");

    t.write(
        "app/chezzi.toml",
        &format!(
            "[project]\nname = \"app\"\n\n[dependencies]\none = {{ git = \"{}\", tag = \"v0.1.0\" }}\ntwo = {{ git = \"{}\", tag = \"v0.1.0\" }}\n",
            url(&one),
            url(&two)
        ),
    );
    fetch(&root, false, false).expect("fetch new dep");
    vendor(&root, false).expect("vendor must not fail on its own stale marker");
    let set = load(&root).expect("load");
    assert!(
        set.packages[0].dep("two").is_some(),
        "the new dependency is vendored"
    );
}

#[test]
fn a_changed_or_moved_tag_is_resolved_again() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let key = source_key(&url(&repo));
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );
    let rev1 = fetch(&root, false, false)
        .expect("fetch")
        .get(&key)
        .unwrap()
        .to_string();

    std::fs::write(
        repo.join("hello.chz"),
        "fn hi() -> int {\n    return 2\n}\n",
    )
    .unwrap();
    git(&repo, &["commit", "-aqm", "v2"]);
    git(&repo, &["tag", "v0.2.0"]);
    t.write(
        "app/chezzi.toml",
        &format!(
            "[project]\nname = \"app\"\n\n[dependencies]\ngreeter = {{ git = \"{}\", tag = \"v0.2.0\" }}\n",
            url(&repo)
        ),
    );
    let rev2 = fetch(&root, false, false)
        .expect("fetch v0.2.0")
        .get(&key)
        .unwrap()
        .to_string();
    assert_ne!(rev1, rev2, "a changed tag must update the lock");

    // The same tag moved upstream is followed too: the manifest, not the old pin, is authoritative.
    std::fs::write(
        repo.join("hello.chz"),
        "fn hi() -> int {\n    return 3\n}\n",
    )
    .unwrap();
    git(&repo, &["commit", "-aqm", "v3"]);
    git(&repo, &["tag", "-f", "v0.2.0"]);
    let rev3 = fetch(&root, false, false)
        .expect("fetch moved tag")
        .get(&key)
        .unwrap()
        .to_string();
    assert_ne!(rev2, rev3, "a moved tag must update the lock");

    let set = load(&root).expect("load");
    let dep_root = set.packages[0].dep("greeter").expect("alias");
    let text = std::fs::read_to_string(dep_root.join("hello.chz")).unwrap();
    assert!(
        text.contains("return 3"),
        "the newest tag commit is checked out: {text}"
    );
}

#[test]
fn a_dirty_checkout_needs_force_to_be_repaired() {
    let t = TmpDir::new();
    let repo = make_repo(t.0.as_path(), "greeter", "[project]\nname = \"greeter\"\n");
    let root = project(
        &t,
        &format!("greeter = {{ git = \"{}\", tag = \"v0.1.0\" }}", url(&repo)),
    );
    let lock = fetch(&root, false, false).expect("fetch");
    let rev = lock.get(&source_key(&url(&repo))).unwrap();
    let dir = root
        .join(".chezzi/packages")
        .join(format!("{}-{}", slug(&url(&repo)), &rev[..12]));
    std::fs::write(
        dir.join("hello.chz"),
        "fn hi() -> int {\n    return 99\n}\n",
    )
    .unwrap();

    let err = fetch(&root, false, false).unwrap_err();
    assert!(
        err.contains("--force"),
        "a plain fetch must name --force: {err}"
    );
    fetch(&root, false, true).expect("--force repairs the checkout");
    let text = std::fs::read_to_string(dir.join("hello.chz")).unwrap();
    assert!(!text.contains("99"), "the checkout is clean again: {text}");
}

#[test]
fn a_lock_rev_must_be_a_full_sha() {
    let t = TmpDir::new();
    t.write("app/chezzi.toml", "[project]\nname = \"app\"\n");
    let root = std::fs::canonicalize(t.join("app")).unwrap();
    t.write(
        "app/chezzi.lock",
        "version = 1\n\n[[package]]\nsource = \"git+file:///x\"\nrev = \"ünïcode\"\n",
    );

    let err = load(&root).unwrap_err();
    assert!(
        err.contains("40-character"),
        "a hand-edited rev is rejected, not sliced: {err}"
    );
}

#[test]
fn insert_dependency_line_keeps_the_rest_of_the_file() {
    let src = "[project]\nname = \"app\"\n\n[dependencies]\nfoo = { path = \"../foo\" }\n\n[other]\nx = \"y\"\n";
    let out = insert_dependency_line(src, "bar = { path = \"../bar\" }").unwrap();
    assert!(out.contains("foo = { path = \"../foo\" }"));
    assert!(out.contains("bar = { path = \"../bar\" }"));
    assert!(out.contains("[other]\nx = \"y\""));
    assert_eq!(out.matches("[dependencies]").count(), 1);
}
