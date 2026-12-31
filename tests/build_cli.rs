//! `chezzi build`: each program is built, its sources are deleted, and it runs in an empty directory.
#![cfg(target_os = "linux")]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;

use crate::support::child_end::end_within;
use crate::support::tmp_dir::TmpDir;

fn chezzi(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(args)
        .current_dir(dir)
        .env_remove("CHEZZI_STD")
        .output()
        .unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// The stderr of a command that must fail with exit code 1.
fn fails(dir: &Path, args: &[&str]) -> String {
    let out = chezzi(dir, args);
    assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
    text(&out.stderr)
}

/// Build in `dir`, move the result `name` to an empty directory of `t`, and delete `sources`.
fn built(t: &TmpDir, dir: &str, args: &[&str], name: &str, sources: &[&str]) -> PathBuf {
    let out = chezzi(&t.join(dir), args);
    assert!(out.status.success(), "{out:?}");
    let said = text(&out.stdout);
    assert!(
        said.starts_with(&format!("built {name} (")) && said.ends_with(" MB)\n"),
        "{said}"
    );
    let to = t.join("empty");
    std::fs::create_dir_all(&to).unwrap();
    std::fs::rename(t.join(dir).join(name), to.join("program")).unwrap();
    for source in sources {
        std::fs::remove_dir_all(t.join(source)).unwrap();
    }
    to.join("program")
}

fn run(program: &Path, args: &[&str]) -> Output {
    Command::new(program)
        .args(args)
        .current_dir(program.parent().unwrap())
        .output()
        .unwrap()
}

fn prints(program: &Path, args: &[&str]) -> String {
    let out = run(program, args);
    assert!(out.status.success() && out.stderr.is_empty(), "{out:?}");
    text(&out.stdout)
}

#[test]
fn a_project_runs_without_its_source() {
    let t = TmpDir::new();
    assert!(chezzi(&t.0, &["init", "hello"]).status.success());
    let before = text(&chezzi(&t.join("hello"), &["run"]).stdout);
    assert!(!before.is_empty());
    let program = built(&t, "hello", &["build"], "hello", &["hello"]);
    assert_eq!(prints(&program, &[]), before);
}

#[test]
fn a_single_file_needs_no_project_and_keeps_its_arguments() {
    let t = TmpDir::new();
    t.write("one/app.chz", "import std.os\nprint(os.args())\n");
    let program = built(
        &t,
        "one",
        &["build", "app.chz", "-o", "out"],
        "out",
        &["one"],
    );
    assert_eq!(
        prints(&program, &["--threads=4", "-x"]),
        "['--threads=4', '-x']\n"
    );
    assert_eq!(prints(&program, &["--", "run"]), "['--', 'run']\n");
    assert_eq!(prints(&program, &["version"]), "['version']\n");
    assert_eq!(prints(&program, &[]), "[]\n");
}

#[test]
fn modules_dependencies_and_macros_are_packed() {
    let t = TmpDir::new();
    // The alias `twin` is a dependency of the project and, with other files, of `near`.
    t.write("app/chezzi.toml", "[project]\nname = \"app\"\nentrypoint = \"src.main:main\"\n\n[dependencies]\nnear = { path = \"../near\" }\ntwin = { path = \"lib/twin\" }\n");
    t.write(
        "near/chezzi.toml",
        "[project]\nname = \"near\"\n\n[dependencies]\ntwin = { path = \"../far\" }\n",
    );
    t.write(
        "near/who.chz",
        "import twin.who as far\nfn name() -> str { return \"near+\" + far.name() }\n",
    );
    t.write("far/chezzi.toml", "[project]\nname = \"far\"\n");
    t.write("far/who.chz", "fn name() -> str { return \"far\" }\n");
    t.write("app/lib/twin/chezzi.toml", "[project]\nname = \"twin\"\n");
    t.write(
        "app/lib/twin/who.chz",
        "fn name() -> str { return \"twin\" }\n",
    );
    t.write(
        "app/src/shapes/mod.chz",
        "import .circle\nfn sides() -> int { return circle.SIDES }\n",
    );
    t.write("app/src/shapes/circle.chz", "SIDES: const int = 1\n");
    t.write("app/src/macros.chz", "import std.meta\n@macro\nfn twice(e: meta.Expr) -> meta.Expr {\n    return @quote: $(e) + $(e)\n}\n");
    t.write("app/src/main.chz", "import near.who as near\nimport twin.who as twin\nimport src.shapes\nimport twice from src.macros\n\nfn main() {\n    print(near.name(), twin.name(), shapes.sides(), shapes.circle.SIDES, @twice(21))\n}\n");
    let program = built(&t, "app", &["build"], "app", &["app", "near", "far"]);
    assert_eq!(prints(&program, &[]), "near+far twin 1 1 42\n");
}

#[test]
fn a_fault_and_an_exit_code_are_those_of_the_program() {
    let t = TmpDir::new();
    t.write(
        "p/chezzi.toml",
        "[project]\nname = \"p\"\nentrypoint = \"src.main:main\"\n",
    );
    t.write("p/src/main.chz", "import std.os\n\nfn main() {\n    if os.args().len() > 0 { os.exit(3) }\n    xs := [1]\n    print(xs[4])\n}\n");
    let program = built(&t, "p", &["build"], "p", &["p"]);
    assert_eq!(run(&program, &["x"]).status.code(), Some(3));
    let out = run(&program, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).contains("runtime error (src/main.chz:6:"),
        "{out:?}"
    );
}

#[test]
fn an_error_of_the_program_builds_nothing() {
    let t = TmpDir::new();
    t.write("bad.chz", "x: int = \"a\"\n");
    let check = fails(&t.0, &["check", "bad.chz"]);
    assert!(check.contains("type error"), "{check}");
    assert_eq!(fails(&t.0, &["build", "bad.chz"]), check);
    assert!(!t.join("bad").exists());
    t.write("empty.chz", "");
    assert_eq!(
        fails(&t.0, &["build", "empty.chz"]),
        "chezzi build: 'empty.chz' is empty - there is no program to run\n"
    );
    assert!(fails(&t.0, &["build"]).starts_with("chezzi build: no file given"));
    let left = std::fs::read_dir(&t.0).unwrap().count();
    assert_eq!(left, 2, "only the two source files");
}

#[test]
fn a_shared_library_is_refused() {
    let t = TmpDir::new();
    t.write(
        "greet/chezzi.toml",
        "[project]\nname = \"greet\"\n\n[libraries]\ng = \"libg.so\"\n",
    );
    t.write("greet/libg.so", "");
    t.write("greet/hi.chz", "fn hi() {}\n");
    t.write("app/chezzi.toml", "[project]\nname = \"app\"\nentrypoint = \"main\"\n\n[dependencies]\ngreet = { path = \"../greet\" }\n");
    t.write("app/main.chz", "import greet.hi\nhi.hi()\n");
    let err = fails(&t.join("app"), &["build"]);
    assert!(
        err.starts_with("chezzi build: the dependency 'greet' ships the shared library 'g' ("),
        "{err}"
    );
    assert!(!t.join("app/app").exists());
}

#[test]
fn only_an_older_build_is_replaced() {
    let t = TmpDir::new();
    t.write("a.chz", "print(1)\n");
    t.write("notes", "mine");
    std::fs::create_dir(t.join("a")).unwrap();
    assert_eq!(
        fails(&t.0, &["build", "a.chz"]),
        "chezzi build: a is a directory; name the program with -o\n"
    );
    for kept in ["notes", "a.chz"] {
        let before = std::fs::read(t.join(kept)).unwrap();
        assert_eq!(
            fails(&t.0, &["build", "a.chz", "-o", kept]),
            format!(
                "chezzi build: {kept} exists and is no built program; remove it, or name the program with -o\n"
            )
        );
        assert_eq!(std::fs::read(t.join(kept)).unwrap(), before);
    }
    for n in ["1", "2"] {
        t.write("a.chz", &format!("print({n})\n"));
        assert!(
            chezzi(&t.0, &["build", "a.chz", "-o", "out"])
                .status
                .success()
        );
        assert_eq!(prints(&t.join("out"), &[]), format!("{n}\n"));
    }
    assert!(
        fails(&t.0, &["build", "a.chz", "-o", "no/such/dir"])
            .contains("cannot write no/such/dir: ")
    );
}

#[test]
fn a_damaged_program_says_so() {
    let t = TmpDir::new();
    t.write("a.chz", "print(1)\n");
    assert!(chezzi(&t.0, &["build", "a.chz"]).status.success());
    let mut bytes = std::fs::read(t.join("a")).unwrap();
    // The last 24 bytes are the length of the program and the mark.
    let at = bytes.len() - 24;
    for byte in at..at + 8 {
        bytes[byte] ^= 0x55;
        std::fs::write(t.join("a"), &bytes).unwrap();
        let out = run(&t.join("a"), &[]);
        assert_eq!(out.status.code(), Some(1), "{out:?}");
        assert_eq!(
            text(&out.stderr),
            "a: this program is damaged; build it again\n"
        );
        bytes[byte] ^= 0x55;
    }
}

/// A built program that lost its program must not read its arguments as commands of `chezzi`.
#[test]
fn a_built_program_never_acts_as_chezzi() {
    let t = TmpDir::new();
    t.write("a.chz", "print(1)\n");
    t.write("other.chz", "print(\"other\")\n");
    assert!(chezzi(&t.0, &["build", "a.chz"]).status.success());
    let program = t.join("a");
    let whole = std::fs::read(&program).unwrap();
    let says = |want: &str| {
        for args in [&[][..], &["run", "other.chz"], &["version"]] {
            let out = run(&program, args);
            assert_eq!(out.status.code(), Some(1), "{args:?}: {out:?}");
            assert_eq!(
                (text(&out.stdout), text(&out.stderr)),
                (String::new(), want.to_string())
            );
        }
    };
    let damaged = "a: this program is damaged; build it again\n";
    // The mark is gone; the end is cut off; all of the program is cut off, as `strip` does.
    for keep in [whole.len() - 1, whole.len() - 30, whole.len() - 1000] {
        std::fs::write(&program, &whole[..keep]).unwrap();
        says(damaged);
    }
    std::fs::write(&program, &whole).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o111)).unwrap();
    // Root may read each file.
    if std::fs::File::open(&program).is_err() {
        says("a: cannot read its own file: Permission denied (os error 13)\n");
    }
}

#[test]
fn the_environment_cannot_change_the_std_of_a_built_program() {
    let t = TmpDir::new();
    t.write("a.chz", "import std.math\nprint(math.floor(1.5))\n");
    let build = |std: &str| {
        Command::new(env!("CARGO_BIN_EXE_chezzi"))
            .args(["build", "a.chz"])
            .current_dir(&t.0)
            .env("CHEZZI_STD", std)
            .output()
            .unwrap()
    };
    let out = build("/x");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        text(&out.stderr).starts_with("chezzi build: CHEZZI_STD is set"),
        "{out:?}"
    );
    assert!(build("").status.success(), "an empty value counts as unset");
    let out = Command::new(t.join("a"))
        .env("CHEZZI_STD", "/x")
        .output()
        .unwrap();
    assert_eq!(text(&out.stdout), "1.0\n", "{out:?}");
}

#[test]
fn a_wrong_command_line_is_an_error() {
    let t = TmpDir::new();
    t.write("a.chz", "print(1)\n");
    for (args, want) in [
        (
            &["build", "--fast", "a.chz"][..],
            "chezzi build: unknown flag '--fast'\n",
        ),
        (
            &["build", "a.chz", "b.chz"],
            "chezzi build: unexpected extra argument 'b.chz'\n",
        ),
        (
            &["build", "a.chz", "-o"],
            "chezzi build: -o expects a file name\n",
        ),
    ] {
        assert_eq!(fails(&t.0, args), want);
    }
}

/// One request on a connection of its own, and the whole answer.
fn ask(addr: &str, head: &str, body: &str) -> String {
    let mut c = TcpStream::connect(addr).unwrap();
    write!(
        c,
        "{head} HTTP/1.1\r\nHost: test\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
    .unwrap();
    let mut answer = String::new();
    c.read_to_string(&mut answer).unwrap();
    answer
}

/// Start the shortener on `listen`, give its address to `f`, end it with SIGTERM.
fn serving<T>(program: &Path, listen: &str, f: impl FnOnce(&str) -> T) -> T {
    let mut child = Command::new(program)
        .args(["--addr", listen])
        .current_dir(program.parent().unwrap())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut line = String::new();
    BufReader::new(child.stdout.take().unwrap())
        .read_line(&mut line)
        .unwrap();
    let got = catch_unwind(AssertUnwindSafe(|| {
        f(line
            .trim()
            .strip_prefix("listening on http://")
            .expect(&line))
    }));
    // SAFETY: `kill` takes no pointer, and the child is not waited for yet.
    unsafe { libc::kill(child.id() as i32, libc::SIGTERM) };
    let (status, _, err) = end_within(child, Duration::from_secs(60));
    let got = got.unwrap_or_else(|panic| {
        eprintln!("the server said: {err}");
        resume_unwind(panic)
    });
    assert_eq!(status.and_then(|s| s.code()), Some(0), "{err}");
    got
}

#[test]
fn the_shortener_keeps_its_links() {
    let project = Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/apps/shortener");
    let tests = chezzi(&project, &["test"]);
    assert!(tests.status.success(), "{}", text(&tests.stdout));

    let t = TmpDir::new();
    for file in ["chezzi.toml", "src/main.chz", "src/store.chz"] {
        t.write(
            &format!("app/{file}"),
            &std::fs::read_to_string(project.join(file)).unwrap(),
        );
    }
    let program = built(&t, "app", &["build"], "shortener", &["app"]);
    let (addr, link) = serving(&program, "127.0.0.1:0", |addr| {
        let made = ask(addr, "POST /", "https://example.com/a?b=1");
        assert!(made.starts_with("HTTP/1.1 201 "), "{made}");
        let link = made.rsplit("\r\n\r\n").next().unwrap().trim().to_string();
        (addr.to_string(), link)
    });
    let path = link
        .strip_prefix(&format!("http://{addr}"))
        .expect(&link)
        .to_string();
    // The same port again, at once: the listener must allow it.
    serving(&program, &addr, |addr| {
        let answer = ask(addr, &format!("GET {path}"), "");
        assert!(answer.starts_with("HTTP/1.1 302 "), "{answer}");
        assert!(
            answer.contains("\r\nlocation: https://example.com/a?b=1\r\n"),
            "{answer}"
        );
        assert!(ask(addr, "GET /nothing", "").starts_with("HTTP/1.1 404 "));
    });
}
