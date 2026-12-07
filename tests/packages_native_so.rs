//! A dependency ships a `.so`; its own `extern` block binds to that file, not to the process cwd.

use std::path::{Path, PathBuf};
use std::process::Command;

struct TmpDir(PathBuf);

impl TmpDir {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static N: AtomicUsize = AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "chezzi_so_{}_{}",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        TmpDir(dir)
    }

    fn write(&self, rel: &str, contents: &str) -> PathBuf {
        let p = self.0.join(rel);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&p, contents).unwrap();
        p
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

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

fn build_so(dir: &Path, name: &str) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let c = dir.join(format!("{name}.c"));
    std::fs::write(&c, "long greet(long n) { return n + 41; }\n").unwrap();
    let so = dir.join(format!("lib{name}.so"));
    let out = Command::new("cc")
        .args(["-shared", "-fPIC", "-o"])
        .arg(&so)
        .arg(&c)
        .output()
        .expect("run cc");
    assert!(
        out.status.success(),
        "cc failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    so
}

fn init_app(t: &TmpDir) -> PathBuf {
    let (_, err, ok) = run(t.0.as_path(), &["init", "app"]);
    assert!(ok, "init failed:\n{err}");
    std::fs::canonicalize(t.path("app")).unwrap()
}

#[test]
fn dependency_library_resolves_relative_to_its_package() {
    let t = TmpDir::new();
    build_so(&t.path("greeter/native"), "greet");
    t.write(
        "greeter/chezzi.toml",
        "[project]\nname = \"greeter\"\n\n[libraries]\ngreet = \"native/libgreet.so\"\n",
    );
    t.write(
        "greeter/hello.chz",
        "extern \"greet\":\n    fn greet(n: int) -> int\n\nextern \"libm\":\n    fn sqrt(x: float) -> float\n\nfn hi() -> int:\n    return greet(1)\n\nfn root() -> float:\n    return sqrt(4.0)\n",
    );
    let app = init_app(&t);
    let (_, err, ok) = run(&app, &["add", "../greeter"]);
    assert!(ok, "add failed:\n{err}");
    t.write(
        "app/src/main.chz",
        "import greeter.hello\n\nfn main():\n    print(greeter.hello.hi())\n    print(greeter.hello.root())\n",
    );

    // A nested cwd: the library path comes from the package root, never from where the CLI runs.
    std::fs::create_dir_all(app.join("sub/deeper")).unwrap();
    let (out, err, ok) = run(&app.join("sub/deeper"), &["run"]);
    assert!(ok, "run failed:\n{err}");
    assert!(out.contains("42"), "greet(1) + 41; stdout:\n{out}");
    assert!(
        out.contains("2.0"),
        "libm still resolves by its literal name; stdout:\n{out}"
    );
}

#[test]
fn a_missing_library_file_is_named() {
    let t = TmpDir::new();
    t.write(
        "greeter/chezzi.toml",
        "[project]\nname = \"greeter\"\n\n[libraries]\ngreet = \"native/missing.so\"\n",
    );
    t.write(
        "greeter/hello.chz",
        "extern \"greet\":\n    fn greet(n: int) -> int\n\nfn hi() -> int:\n    return greet(1)\n",
    );
    let app = init_app(&t);
    assert!(run(&app, &["add", "../greeter"]).2);

    t.write(
        "app/src/main.chz",
        "import greeter.hello\n\nfn main():\n    print(greeter.hello.hi())\n",
    );
    let (_, err, ok) = run(&app, &["run"]);
    assert!(!ok, "a missing .so must fail");
    assert!(err.contains("missing.so"), "stderr:\n{err}");
}

#[test]
fn library_path_escape_is_rejected_at_parse_time() {
    let t = TmpDir::new();
    t.write(
        "app/chezzi.toml",
        "[project]\nname = \"app\"\n\n[libraries]\ng = \"../evil.so\"\n",
    );
    t.write("app/main.chz", "fn main():\n    pass\n");
    let (_, err, ok) = run(&t.path("app"), &["check", "main.chz"]);
    assert!(!ok, "an escaping library path must fail");
    assert!(err.contains("'..'"), "stderr:\n{err}");
}
