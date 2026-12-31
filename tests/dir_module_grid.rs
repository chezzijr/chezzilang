//! A directory is a module: `import shapes` loads `shapes.chz` or the directory's front file
//! `shapes/mod.chz`. Grid: where the import looks x which of the two files exist. Both files are an
//! error that names them; neither is the `cannot find module` error with the `shapes.chz` path.

use std::path::Path;
use std::process::Command;

use crate::support::tmp_dir::TmpDir;

const AREA: &str = "fn area(r: int) -> int {\n    return r * r\n}\n";

fn run_env(dir: &Path, args: &[&str], env: &[(&str, &Path)]) -> (String, String, bool) {
    let out = Command::new(env!("CARGO_BIN_EXE_chezzi"))
        .args(args)
        .current_dir(dir)
        .envs(env.iter().copied())
        .output()
        .expect("spawn chezzi");
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
        out.status.success(),
    )
}

fn run(dir: &Path, args: &[&str]) -> (String, String, bool) {
    run_env(dir, args, &[])
}

/// One place an import path is looked up in.
struct Place {
    name: &'static str,
    /// Every file but the module itself.
    files: &'static [(&'static str, &'static str)],
    /// The module as one file, and as a front file.
    file: &'static str,
    front: &'static str,
    module: &'static str,
    /// Where the program starts, and the arguments of `chezzi`.
    cwd: &'static str,
    args: &'static [&'static str],
    /// The error of the cell with neither file.
    missing: &'static str,
}

const PLACES: [Place; 4] = [
    Place {
        name: "project",
        files: &[("main.chz", "import shapes\nprint(shapes.area(3))\n")],
        file: "shapes.chz",
        front: "shapes/mod.chz",
        module: AREA,
        cwd: "",
        args: &["run", "main.chz"],
        missing: "cannot find module 'shapes'",
    },
    Place {
        name: "nested",
        files: &[(
            "main.chz",
            "import area from geo.shapes\nimport geo.shapes\nprint(area(3))\nprint(geo.shapes.area(1))\n",
        )],
        file: "geo/shapes.chz",
        front: "geo/shapes/mod.chz",
        module: AREA,
        cwd: "",
        args: &["run", "main.chz"],
        missing: "cannot find module 'geo.shapes'",
    },
    Place {
        name: "dependency root",
        files: &[
            (
                "app/chezzi.toml",
                "[dependencies]\nshapes = { path = \"../dep\" }\n",
            ),
            ("app/main.chz", "import shapes\nprint(shapes.area(3))\n"),
            ("dep/chezzi.toml", "[project]\nname = \"shapes\"\n"),
        ],
        file: "dep/shapes.chz",
        front: "dep/mod.chz",
        module: AREA,
        cwd: "app",
        args: &["run", "main.chz"],
        missing: "cannot find module 'shapes'",
    },
    Place {
        name: "entrypoint",
        files: &[("chezzi.toml", "[project]\nentrypoint = \"shapes:main\"\n")],
        file: "shapes.chz",
        front: "shapes/mod.chz",
        module: "fn main() {\n    print(9)\n}\n",
        cwd: "",
        args: &["run"],
        missing: "shapes.chz",
    },
];

#[test]
fn every_place_loads_a_file_or_a_front_file() {
    let mut bad = Vec::new();
    for p in &PLACES {
        for (exists, written) in [
            ("x.chz", vec![p.file]),
            ("x/mod.chz", vec![p.front]),
            ("both", vec![p.file, p.front]),
            ("none", vec![]),
        ] {
            let t = TmpDir::new();
            for (rel, text) in p.files {
                t.write(rel, text);
            }
            for rel in &written {
                t.write(rel, p.module);
            }
            let (out, err, ok) = run(&t.join(p.cwd), p.args);
            let pass = match written.len() {
                1 => ok && out.starts_with("9\n") && err.is_empty(),
                // The error names both files.
                2 => !ok && err.contains(p.file) && err.contains(p.front),
                _ => !ok && err.contains(p.missing) && err.contains(p.file),
            };
            if !pass {
                bad.push(format!("{} x {exists}: ok={ok} {out:?} {err:?}", p.name));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// `shapes.chz` beside a directory `shapes/` with no front file stays an ordinary module.
#[test]
fn a_directory_without_a_front_file_does_not_clash() {
    let t = TmpDir::new();
    t.write(
        "shapes.chz",
        "import sq from shapes.circle\nfn area(r: int) -> int {\n    return sq(r)\n}\n",
    );
    t.write(
        "shapes/circle.chz",
        "fn sq(r: int) -> int {\n    return r * r\n}\n",
    );
    t.write("main.chz", "import shapes\nprint(shapes.area(3))\n");
    assert_eq!(
        run(&t.0, &["run", "main.chz"]),
        ("9\n".into(), String::new(), true)
    );
}

/// A front file has no import path of its own: the directory's path is the one name of the module.
#[test]
fn a_front_file_is_imported_by_its_directory() {
    let t = TmpDir::new();
    t.write("mod.chz", AREA);
    t.write("shapes/mod.chz", AREA);
    for (import, want) in [
        ("import shapes.mod", "write `import shapes`"),
        ("import area from shapes.mod", "write `import shapes`"),
        ("import std.http.mod", "write `import std.http`"),
        ("import mod", "rename"),
        ("import area from mod", "rename"),
    ] {
        t.write("main.chz", &format!("{import}\nprint(1)\n"));
        let (out, err, ok) = run(&t.0, &["run", "main.chz"]);
        assert!(
            !ok && out.is_empty() && err.contains("mod.chz") && err.contains(want),
            "{import}: {err}"
        );
    }
    t.write("main.chz", "import mod from std\n");
    let (_, err, ok) = run(&t.0, &["run", "main.chz"]);
    assert!(!ok && err.contains("cannot find module 'std.mod'"), "{err}");
}

/// A directory module is a module wherever the resolver asks "is this name a module": it wins over
/// an enum in `import V from X`, and it clashes with a dependency of its name.
#[test]
fn a_directory_module_takes_its_name() {
    let t = TmpDir::new();
    t.write("Color/mod.chz", "fn Red() -> int {\n    return 9\n}\n");
    t.write(
        "main.chz",
        "enum Color {\n    Red\n}\nimport Red from Color\nprint(Red())\n",
    );
    assert_eq!(
        run(&t.0, &["run", "main.chz"]),
        ("9\n".into(), String::new(), true)
    );
    t.write(
        "app/chezzi.toml",
        "[dependencies]\ntool = { path = \"../dep\" }\n",
    );
    t.write("dep/chezzi.toml", "");
    t.write("dep/mod.chz", AREA);
    t.write("app/tool/mod.chz", AREA);
    t.write("app/main.chz", "import tool\nprint(tool.area(3))\n");
    let (_, err, ok) = run(&t.join("app"), &["run", "main.chz"]);
    assert!(!ok && err.contains("import 'tool' is ambiguous"), "{err}");
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let dest = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &dest);
        } else {
            std::fs::copy(entry.path(), dest).unwrap();
        }
    }
}

/// `$CHEZZI_STD` follows the same rule, for a Chezzi module and for a native one.
#[test]
fn a_std_override_follows_the_rule() {
    let t = TmpDir::new();
    let std = t.join("std");
    copy_dir(&Path::new(env!("CARGO_MANIFEST_DIR")).join("std"), &std);
    let env = [("CHEZZI_STD", std.as_path())];
    for (name, body) in [
        ("http", "print(http.text(200, \"x\").status)\n"),
        ("concurrency", "print(concurrency.Atomic(200).load())\n"),
    ] {
        t.write("main.chz", &format!("import std.{name}\n{body}"));
        let front = std.join(format!("{name}/mod.chz"));
        let file = std.join(format!("{name}.chz"));
        let go = || run_env(&t.0, &["run", "main.chz"], &env);
        assert_eq!(
            go(),
            ("200\n".into(), String::new(), true),
            "{name}/mod.chz"
        );
        std::fs::copy(&front, &file).unwrap();
        let (_, err, ok) = go();
        assert!(
            !ok && err.contains(&*file.to_string_lossy())
                && err.contains(&*front.to_string_lossy()),
            "{name}, both: {err}"
        );
        std::fs::remove_file(&front).unwrap();
        assert_eq!(go(), ("200\n".into(), String::new(), true), "{name}.chz");
    }
}
